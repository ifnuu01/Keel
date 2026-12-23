mod relay;
#[cfg(test)]
mod tests;
mod watcher;

use crate::contracts::{DockerDeltaEvent, PortBinding};
use crate::docker::events::is_resync_event;
use crate::docker::mtls_relay::PersistentMtlsRelayHandle;
pub use relay::{
    build_wsl_port_relay_exec_args, SystemPortReachabilityProbe, WslPortRelayFactory,
    MAX_CONCURRENT_PORT_FORWARD_CONNECTIONS,
};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
pub use watcher::ContainerPortForwarder;

const ACCEPT_STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// Published TCP container port eligible for host-side loopback forwarding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedTcpPort {
    pub container_id: String,
    pub host_port: u16,
    pub container_port: u16,
    pub container_pid: Option<u32>,
}

/// Outcome of probing whether `127.0.0.1:<host_port>` is already reachable directly from Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectProbeOutcome {
    DirectlyReachable,
    Unreachable,
}

/// Outcome of binding a host-side loopback forwarder for a published container port.
pub enum BindForwardOutcome {
    Bound(ActivePortForwardHandle),
    SkippedPortInUse,
    Failed(String),
}

/// Target endpoint inside `keel-wsl` for a port forwarder relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardTarget {
    WslHostLoopback { host_port: u16 },
    ContainerNetns { pid: u32, container_port: u16 },
}

/// Action derived from a normalized [`DockerDeltaEvent`] for port forwarder reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortForwardAction {
    ReconcileContainer(String),
    TeardownContainer(String),
    ReconcileAll,
    Ignore,
}

/// Owned handle for one active loopback port forwarder listener.
pub struct ActivePortForwardHandle {
    pub container_id: String,
    pub host_port: u16,
    pub container_port: u16,
    pub container_pid: Option<u32>,
    pub cancel: CancellationToken,
    pub accept_task: tokio::task::JoinHandle<()>,
    pub mtls_relay: Option<PersistentMtlsRelayHandle>,
}

impl ActivePortForwardHandle {
    /// Signals non-blocking shutdown (used during synchronous application exit).
    pub fn signal_stop(&self) {
        if let Some(ref relay) = self.mtls_relay {
            relay.stop();
        }
        self.cancel.cancel();
    }

    /// Cancels the listener and waits (bounded) until the accept task exits and frees the socket.
    pub async fn stop_and_wait(self) {
        if let Some(relay) = self.mtls_relay {
            relay.stop();
        }
        self.cancel.cancel();
        let mut task = self.accept_task;
        if tokio::time::timeout(ACCEPT_STOP_TIMEOUT, &mut task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

/// Mockable probe determining whether Windows can already reach `127.0.0.1:<port>` directly.
pub trait PortReachabilityProbe: Send + Sync {
    fn probe_loopback_tcp<'a>(
        &'a self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = DirectProbeOutcome> + Send + 'a>>;
}

/// Mockable factory binding a host-side loopback forwarder into `distro`.
pub trait PortRelayFactory: Send + Sync {
    fn bind_forwarder<'a>(
        &'a self,
        distro: &'a str,
        binding: &'a PublishedTcpPort,
    ) -> Pin<Box<dyn Future<Output = BindForwardOutcome> + Send + 'a>>;
}

fn is_loopback_or_wildcard_host_ip(host_ip: &str) -> bool {
    let trimmed = host_ip.trim();
    trimmed.is_empty()
        || trimmed == "0.0.0.0"
        || trimmed == "::"
        || trimmed == "127.0.0.1"
        || trimmed.eq_ignore_ascii_case("localhost")
}

/// Extracts deduplicated published TCP bindings suitable for `127.0.0.1` host forwarding.
pub fn extract_forwardable_tcp_ports(
    container_id: &str,
    ports: &[PortBinding],
    container_pid: Option<u32>,
) -> Vec<PublishedTcpPort> {
    let mut seen_host_ports = HashSet::new();
    let mut out = Vec::new();
    for port in ports {
        if !port.protocol.eq_ignore_ascii_case("tcp") {
            continue;
        }
        let Some(host_port) = port.host_port.filter(|&p| p > 0) else {
            continue;
        };
        if port.container_port == 0 {
            continue;
        }
        if !is_loopback_or_wildcard_host_ip(&port.host_ip) {
            continue;
        }
        if seen_host_ports.insert(host_port) {
            out.push(PublishedTcpPort {
                container_id: container_id.to_string(),
                host_port,
                container_port: port.container_port,
                container_pid,
            });
        }
    }
    out
}

/// Maps normalized Docker lifecycle events into port forwarder reconciliation actions.
pub fn classify_docker_event(event: &DockerDeltaEvent) -> PortForwardAction {
    if is_resync_event(event) {
        return PortForwardAction::ReconcileAll;
    }
    if event.entity_type != "container" {
        return PortForwardAction::Ignore;
    }
    match event.action.as_str() {
        "start" | "unpause" => PortForwardAction::ReconcileContainer(event.entity_id.clone()),
        "stop" | "die" | "destroy" | "kill" | "pause" => {
            PortForwardAction::TeardownContainer(event.entity_id.clone())
        }
        _ => PortForwardAction::Ignore,
    }
}

/// Core testable registry coordinating active host-side loopback port forwarders.
pub struct PortForwardRegistry<P, F> {
    probe: P,
    factory: F,
    active: StdMutex<HashMap<u16, ActivePortForwardHandle>>,
}

impl<P, F> PortForwardRegistry<P, F>
where
    P: PortReachabilityProbe,
    F: PortRelayFactory,
{
    pub fn new(probe: P, factory: F) -> Self {
        Self {
            probe,
            factory,
            active: StdMutex::new(HashMap::new()),
        }
    }

    /// Reconciles active forwarders for `container_id` against its `desired` published TCP ports.
    ///
    /// Guarantees existing listeners owned by a previous container ID or PID are stopped and
    /// awaited before probing or rebinding the same host port.
    pub async fn reconcile_container_ports(
        &self,
        distro: &str,
        container_id: &str,
        desired: &[PublishedTcpPort],
    ) {
        let desired_ports: HashSet<u16> = desired.iter().map(|b| b.host_port).collect();

        // Remove stale ports belonging to this container that are no longer desired.
        let stale: Vec<ActivePortForwardHandle> = {
            let Ok(mut guard) = self.active.lock() else {
                warn!("Port forwarder registry mutex poisoned during stale cleanup");
                return;
            };
            let stale_keys: Vec<u16> = guard
                .iter()
                .filter(|(port, handle)| {
                    handle.container_id == container_id && !desired_ports.contains(port)
                })
                .map(|(port, _)| *port)
                .collect();
            stale_keys
                .into_iter()
                .filter_map(|port| guard.remove(&port))
                .collect()
        };
        for handle in stale {
            handle.stop_and_wait().await;
        }

        for binding in desired {
            let (already_current, previous_owner) = {
                let Ok(mut guard) = self.active.lock() else {
                    warn!("Port forwarder registry mutex poisoned during reconcile");
                    return;
                };
                match guard.get(&binding.host_port) {
                    Some(existing)
                        if existing.container_id == binding.container_id
                            && existing.container_port == binding.container_port
                            && existing.container_pid == binding.container_pid
                            && !existing.cancel.is_cancelled() =>
                    {
                        (true, None)
                    }
                    Some(_) => (false, guard.remove(&binding.host_port)),
                    None => (false, None),
                }
            };

            if already_current {
                continue;
            }

            if let Some(old) = previous_owner {
                debug!(
                    host_port = binding.host_port,
                    old_container = %old.container_id,
                    new_container = %binding.container_id,
                    "Stopping previous container port forwarder before rebinding"
                );
                old.stop_and_wait().await;
            }

            match self.probe.probe_loopback_tcp(binding.host_port).await {
                DirectProbeOutcome::DirectlyReachable => {
                    debug!(
                        container_id = %binding.container_id,
                        host_port = binding.host_port,
                        "Container port directly reachable on 127.0.0.1; skipping forwarder"
                    );
                }
                DirectProbeOutcome::Unreachable => {
                    match self.factory.bind_forwarder(distro, binding).await {
                        BindForwardOutcome::Bound(handle) => {
                            let duplicate = {
                                let Ok(mut guard) = self.active.lock() else {
                                    warn!("Port forwarder registry mutex poisoned on insert");
                                    handle.stop_and_wait().await;
                                    return;
                                };
                                if let std::collections::hash_map::Entry::Vacant(entry) =
                                    guard.entry(handle.host_port)
                                {
                                    info!(
                                        container_id = %handle.container_id,
                                        host_port = handle.host_port,
                                        container_port = handle.container_port,
                                        distro = %distro,
                                        "Started automatic container port forwarder"
                                    );
                                    entry.insert(handle);
                                    None
                                } else {
                                    Some(handle)
                                }
                            };
                            if let Some(dup) = duplicate {
                                dup.stop_and_wait().await;
                            }
                        }
                        BindForwardOutcome::SkippedPortInUse => {
                            warn!(
                                container_id = %binding.container_id,
                                host_port = binding.host_port,
                                "Skipping automatic port forwarder: port is already in use on Windows"
                            );
                        }
                        BindForwardOutcome::Failed(reason) => {
                            warn!(
                                container_id = %binding.container_id,
                                host_port = binding.host_port,
                                error = %reason,
                                "Failed binding automatic container port forwarder"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Stops and removes all forwarders owned by `container_id`, waiting for sockets to release.
    pub async fn teardown_container(&self, container_id: &str) {
        let removed: Vec<ActivePortForwardHandle> = {
            let Ok(mut guard) = self.active.lock() else {
                warn!("Port forwarder registry mutex poisoned during container teardown");
                return;
            };
            let keys: Vec<u16> = guard
                .iter()
                .filter(|(_, handle)| handle.container_id == container_id)
                .map(|(port, _)| *port)
                .collect();
            keys.into_iter()
                .filter_map(|port| guard.remove(&port))
                .collect()
        };
        for handle in removed {
            debug!(
                container_id = %handle.container_id,
                host_port = handle.host_port,
                "Tearing down container port forwarder"
            );
            handle.stop_and_wait().await;
        }
    }

    /// Stops and removes forwarders for any container not present in `running_ids`.
    pub async fn teardown_missing_containers(&self, running_ids: &HashSet<String>) {
        let removed: Vec<ActivePortForwardHandle> = {
            let Ok(mut guard) = self.active.lock() else {
                return;
            };
            let keys: Vec<u16> = guard
                .iter()
                .filter(|(_, handle)| !running_ids.contains(&handle.container_id))
                .map(|(port, _)| *port)
                .collect();
            keys.into_iter()
                .filter_map(|port| guard.remove(&port))
                .collect()
        };
        for handle in removed {
            handle.stop_and_wait().await;
        }
    }

    /// Stops and removes every active forwarder, waiting for all sockets to close.
    pub async fn teardown_all(&self) {
        let removed: Vec<ActivePortForwardHandle> = {
            let Ok(mut guard) = self.active.lock() else {
                warn!("Port forwarder registry mutex poisoned during teardown_all");
                return;
            };
            guard.drain().map(|(_, h)| h).collect()
        };
        for handle in removed {
            handle.stop_and_wait().await;
        }
    }

    /// Signals cancellation synchronously on all active forwarders (for exit hooks).
    pub fn signal_stop_all(&self) {
        if let Ok(guard) = self.active.lock() {
            for handle in guard.values() {
                handle.signal_stop();
            }
        }
    }

    /// Returns a sorted snapshot of currently forwarded Windows loopback ports.
    pub fn active_ports(&self) -> Vec<u16> {
        let Ok(guard) = self.active.lock() else {
            return Vec::new();
        };
        let mut ports: Vec<u16> = guard.keys().copied().collect();
        ports.sort_unstable();
        ports
    }
}
