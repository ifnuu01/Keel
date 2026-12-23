use super::{
    classify_docker_event, extract_forwardable_tcp_ports, PortForwardAction, PortForwardRegistry,
    PublishedTcpPort, SystemPortReachabilityProbe, WslPortRelayFactory,
};
use crate::contracts::{DockerDeltaEvent, PortBinding};
use crate::docker::client::DockerClient;
use crate::docker::containers::list_containers;
use crate::docker::named_pipe_bridge::is_named_pipe_sleeping;
use bollard::models::{ContainerInspectResponse, PortBinding as BollardPortBinding};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

struct WatcherSlot {
    distro: String,
    cancel: CancellationToken,
}

/// High-level event-driven container port forwarder owned by `AppState`.
pub struct ContainerPortForwarder {
    registry: Arc<PortForwardRegistry<SystemPortReachabilityProbe, WslPortRelayFactory>>,
    watcher: StdMutex<Option<WatcherSlot>>,
}

impl Default for ContainerPortForwarder {
    fn default() -> Self {
        Self::new()
    }
}

impl ContainerPortForwarder {
    pub fn new() -> Self {
        Self {
            registry: Arc::new(PortForwardRegistry::new(
                SystemPortReachabilityProbe,
                WslPortRelayFactory::new(),
            )),
            watcher: StdMutex::new(None),
        }
    }

    /// Returns `true` when the event-driven watcher task is active.
    pub fn is_active(&self) -> bool {
        self.watcher
            .lock()
            .is_ok_and(|g| g.as_ref().is_some_and(|w| !w.cancel.is_cancelled()))
    }

    /// Starts (or keeps running) the port forwarder watcher for `distro`.
    /// Idempotent when already active for the same `distro`.
    pub fn start(
        &self,
        client: DockerClient,
        distro: String,
        mut events: broadcast::Receiver<DockerDeltaEvent>,
    ) {
        let token = {
            let Ok(mut guard) = self.watcher.lock() else {
                warn!("ContainerPortForwarder watcher mutex poisoned");
                return;
            };
            if guard
                .as_ref()
                .is_some_and(|w| w.distro.eq_ignore_ascii_case(&distro) && !w.cancel.is_cancelled())
            {
                return;
            }
            if let Some(prev) = guard.take() {
                prev.cancel.cancel();
            }
            let next = CancellationToken::new();
            *guard = Some(WatcherSlot {
                distro: distro.clone(),
                cancel: next.clone(),
            });
            next
        };

        let registry = Arc::clone(&self.registry);
        tauri::async_runtime::spawn(async move {
            if !is_named_pipe_sleeping() {
                reconcile_all_running(&client, &distro, &registry).await;
            }

            loop {
                tokio::select! {
                    () = token.cancelled() => {
                        debug!(distro = %distro, "Container port forwarder watcher stopped");
                        break;
                    }
                    msg = events.recv() => {
                        if is_named_pipe_sleeping() {
                            registry.teardown_all().await;
                            break;
                        }
                        match msg {
                            Ok(delta) => match classify_docker_event(&delta) {
                                PortForwardAction::ReconcileContainer(id) => {
                                    reconcile_single_container(&client, &distro, &id, &registry)
                                        .await;
                                }
                                PortForwardAction::TeardownContainer(id) => {
                                    registry.teardown_container(&id).await;
                                }
                                PortForwardAction::ReconcileAll => {
                                    reconcile_all_running(&client, &distro, &registry).await;
                                }
                                PortForwardAction::Ignore => {}
                            },
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                debug!(skipped, "Port forwarder event receiver lagged; reconciling all");
                                reconcile_all_running(&client, &distro, &registry).await;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }

            registry.teardown_all().await;
            // Mark this slot as finished so the next `start()` does not mistake it for a live one.
            token.cancel();
        });
    }

    /// Cancels the watcher and tears down all active forwarders, awaiting socket release.
    pub async fn stop_all(&self) {
        if let Ok(mut guard) = self.watcher.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel.cancel();
            }
        }
        self.registry.teardown_all().await;
    }

    /// Non-blocking stop for synchronous shutdown hooks.
    pub fn stop_all_sync(&self) {
        if let Ok(mut guard) = self.watcher.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel.cancel();
            }
        }
        self.registry.signal_stop_all();
    }
}

fn collect_port_map(
    port_map: &HashMap<String, Option<Vec<BollardPortBinding>>>,
) -> Vec<PortBinding> {
    let mut bindings = Vec::new();
    for (container_spec, host_entries) in port_map {
        let (port_str, proto) = match container_spec.split_once('/') {
            Some((p, pr)) => (p, pr.to_ascii_lowercase()),
            None => (container_spec.as_str(), String::from("tcp")),
        };
        let Ok(container_port) = port_str.parse::<u16>() else {
            continue;
        };
        if let Some(entries) = host_entries {
            for entry in entries {
                let host_ip = entry
                    .host_ip
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| String::from("0.0.0.0"));
                let host_port = entry
                    .host_port
                    .as_deref()
                    .and_then(|p| p.parse::<u16>().ok());
                bindings.push(PortBinding {
                    host_ip,
                    host_port,
                    container_port,
                    protocol: proto.clone(),
                });
            }
        }
    }
    bindings
}

/// Extracts published ports from a container inspect payload.
///
/// Prefers `network_settings.ports` (which reflects runtime-assigned host ports for
/// `docker run -P` / `-p 80`), falling back to `host_config.port_bindings` when absent.
pub(super) fn extract_ports_from_inspect(inspect: &ContainerInspectResponse) -> Vec<PortBinding> {
    if let Some(port_map) = inspect
        .network_settings
        .as_ref()
        .and_then(|ns| ns.ports.as_ref())
    {
        return collect_port_map(port_map);
    }
    if let Some(port_map) = inspect
        .host_config
        .as_ref()
        .and_then(|hc| hc.port_bindings.as_ref())
    {
        return collect_port_map(port_map);
    }
    Vec::new()
}

async fn inspect_container_ports_and_pid(
    client: &DockerClient,
    container_id: &str,
) -> Option<(String, Vec<PublishedTcpPort>)> {
    let inspect = client
        .docker()
        .inspect_container(container_id, None)
        .await
        .ok()?;
    let full_id = inspect.id.as_deref().unwrap_or(container_id).to_string();
    let pid = inspect
        .state
        .as_ref()
        .and_then(|s| s.pid)
        .and_then(|raw| u32::try_from(raw).ok())
        .filter(|&p| p > 0);
    let ports = extract_ports_from_inspect(&inspect);
    let forwardable = extract_forwardable_tcp_ports(&full_id, &ports, pid);
    Some((full_id, forwardable))
}

async fn reconcile_single_container(
    client: &DockerClient,
    distro: &str,
    container_id: &str,
    registry: &PortForwardRegistry<SystemPortReachabilityProbe, WslPortRelayFactory>,
) {
    if let Some((full_id, desired)) = inspect_container_ports_and_pid(client, container_id).await {
        registry
            .reconcile_container_ports(distro, &full_id, &desired)
            .await;
    }
}

async fn reconcile_all_running(
    client: &DockerClient,
    distro: &str,
    registry: &PortForwardRegistry<SystemPortReachabilityProbe, WslPortRelayFactory>,
) {
    let Ok(running) = list_containers(client, false).await else {
        return;
    };
    let mut running_ids = HashSet::with_capacity(running.len());
    for summary in running {
        running_ids.insert(summary.id.clone());
        let quick = extract_forwardable_tcp_ports(&summary.id, &summary.ports, None);
        if quick.is_empty() {
            registry.teardown_container(&summary.id).await;
            continue;
        }
        reconcile_single_container(client, distro, &summary.id, registry).await;
    }
    registry.teardown_missing_containers(&running_ids).await;
}
