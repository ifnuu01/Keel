use crate::contracts::DockerDeltaEvent;
use crate::docker::client::{is_offline_error, BackoffPolicy, DockerClient};
use bollard::models::{EventMessage, EventMessageTypeEnum};
use bollard::system::EventsOptions;
use futures_util::StreamExt;
use tauri::async_runtime::JoinHandle;
use tokio::sync::{broadcast, watch};
use tracing::{debug, warn};

/// Default broadcast channel buffer capacity for normalized Docker Engine delta events.
pub const DEFAULT_EVENT_BUS_CAPACITY: usize = 256;

/// Broadcast bus for [`DockerDeltaEvent`] consumed by UI emitters (`TKT-KEEL-03`)
/// and Database Discovery caches.
#[derive(Clone)]
pub struct DockerEventBus {
    sender: broadcast::Sender<DockerDeltaEvent>,
}

impl Default for DockerEventBus {
    fn default() -> Self {
        Self::new(DEFAULT_EVENT_BUS_CAPACITY)
    }
}

impl DockerEventBus {
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(16));
        Self { sender }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DockerDeltaEvent> {
        self.sender.subscribe()
    }

    /// Publishes an event to all current subscribers, returning the subscriber count.
    pub fn publish(&self, event: DockerDeltaEvent) -> usize {
        self.sender.send(event).unwrap_or(0)
    }
}

/// Handle controlling the background Docker `events` watcher task.
pub struct EventWatcherHandle {
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl EventWatcherHandle {
    /// Signals the background watcher to stop without blocking.
    pub fn signal_stop(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Signals shutdown and awaits task completion cleanly.
    pub async fn stop(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.task.await;
    }
}

/// Converts a raw `bollard` [`EventMessage`] into a normalized [`DockerDeltaEvent`].
/// Returns `None` if essential fields (`action` or `entity_id`) are missing.
pub fn normalize_docker_event(msg: &EventMessage) -> Option<DockerDeltaEvent> {
    let entity_type = match msg.typ {
        Some(EventMessageTypeEnum::CONTAINER) => "container",
        Some(EventMessageTypeEnum::IMAGE) => "image",
        Some(EventMessageTypeEnum::VOLUME) => "volume",
        Some(EventMessageTypeEnum::NETWORK) => "network",
        Some(EventMessageTypeEnum::DAEMON) => "daemon",
        Some(EventMessageTypeEnum::PLUGIN) => "plugin",
        Some(EventMessageTypeEnum::SERVICE) => "service",
        Some(EventMessageTypeEnum::NODE) => "node",
        Some(EventMessageTypeEnum::SECRET) => "secret",
        Some(EventMessageTypeEnum::CONFIG) => "config",
        Some(EventMessageTypeEnum::BUILDER) => "builder",
        _ => return None,
    };

    let raw_action = msg.action.as_deref()?.trim();
    if raw_action.is_empty() {
        return None;
    }
    // Strip command arguments from actions like `exec_start: /bin/sh -c ...` so no sensitive
    // CLI args ever leak into delta events or logs.
    let action = raw_action
        .split(':')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(raw_action)
        .to_string();

    let entity_id = msg
        .actor
        .as_ref()
        .and_then(|actor| actor.id.as_deref())
        .map(str::trim)
        .filter(|id| !id.is_empty())?
        .to_string();

    let timestamp = msg
        .time
        .or_else(|| msg.time_nano.map(|ns| ns / 1_000_000_000))
        .unwrap_or(0);

    Some(DockerDeltaEvent {
        entity_type: entity_type.to_string(),
        action,
        entity_id,
        timestamp,
    })
}

/// Spawns a resilient background watcher for Docker Engine `/events`.
///
/// When the Docker Engine is offline or the Named Pipe disappears, the watcher sleeps with
/// exponential backoff instead of spinning 100% CPU, and terminates cleanly when stopped.
pub fn spawn_event_watcher(
    client: DockerClient,
    bus: DockerEventBus,
    backoff: BackoffPolicy,
) -> EventWatcherHandle {
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let task = tauri::async_runtime::spawn(async move {
        let mut consecutive_failures: u32 = 0;

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let mut stream = client
                .docker()
                .events(Some(EventsOptions::<String>::default()));

            let mut stream_had_event = false;

            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            return;
                        }
                    }
                    maybe_item = stream.next() => {
                        match maybe_item {
                            Some(Ok(msg)) => {
                                stream_had_event = true;
                                consecutive_failures = 0;
                                if let Some(delta) = normalize_docker_event(&msg) {
                                    debug!(
                                        entity_type = %delta.entity_type,
                                        action = %delta.action,
                                        entity_id = %delta.entity_id,
                                        "Publishing DockerDeltaEvent"
                                    );
                                    let _ = bus.publish(delta);
                                }
                            }
                            Some(Err(err)) => {
                                consecutive_failures = consecutive_failures.saturating_add(1);
                                let delay = backoff.delay_for_attempt(consecutive_failures);
                                if is_offline_error(&err) {
                                    warn!(
                                        attempt = consecutive_failures,
                                        delay_ms = delay.as_millis() as u64,
                                        "Docker Engine offline during events watch; backing off"
                                    );
                                } else {
                                    warn!(
                                        attempt = consecutive_failures,
                                        delay_ms = delay.as_millis() as u64,
                                        error = %err,
                                        "Docker events stream error; backing off"
                                    );
                                }
                                break;
                            }
                            None => {
                                if !stream_had_event {
                                    consecutive_failures = consecutive_failures.saturating_add(1);
                                }
                                break;
                            }
                        }
                    }
                }
            }

            let delay = backoff.delay_for_attempt(consecutive_failures.max(1));
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                }
            }
        }
    });

    EventWatcherHandle { shutdown_tx, task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::EventActor;
    use std::collections::HashMap;

    #[test]
    fn normalizes_container_lifecycle_event() {
        let msg = EventMessage {
            typ: Some(EventMessageTypeEnum::CONTAINER),
            action: Some("unpause".to_string()),
            actor: Some(EventActor {
                id: Some("abc123def456".to_string()),
                attributes: Some(HashMap::new()),
            }),
            time: Some(1_764_670_123),
            time_nano: None,
            ..Default::default()
        };

        let delta = normalize_docker_event(&msg);
        assert_eq!(
            delta,
            Some(DockerDeltaEvent {
                entity_type: "container".to_string(),
                action: "unpause".to_string(),
                entity_id: "abc123def456".to_string(),
                timestamp: 1_764_670_123,
            })
        );
    }

    #[test]
    fn strips_sensitive_exec_arguments_from_event_action() {
        let msg = EventMessage {
            typ: Some(EventMessageTypeEnum::CONTAINER),
            action: Some("exec_start: env POSTGRES_PASSWORD=secret psql".to_string()),
            actor: Some(EventActor {
                id: Some("pg-1".to_string()),
                attributes: None,
            }),
            time: Some(1_764_670_200),
            time_nano: None,
            ..Default::default()
        };

        let delta = normalize_docker_event(&msg);
        assert!(delta.is_some());
        if let Some(ev) = delta {
            assert_eq!(ev.action, "exec_start");
            assert!(!ev.action.contains("secret"));
        }
    }

    #[test]
    fn event_bus_delivers_events_to_multiple_subscribers() {
        let bus = DockerEventBus::new(16);
        let mut sub_ui = bus.subscribe();
        let mut sub_db = bus.subscribe();

        let event = DockerDeltaEvent {
            entity_type: "container".to_string(),
            action: "start".to_string(),
            entity_id: "pg-dev".to_string(),
            timestamp: 1_764_670_300,
        };

        let delivered = bus.publish(event.clone());
        assert_eq!(delivered, 2);
        assert_eq!(sub_ui.try_recv().ok(), Some(event.clone()));
        assert_eq!(sub_db.try_recv().ok(), Some(event));
    }

    #[tokio::test]
    async fn event_watcher_stops_cleanly_when_engine_is_offline() {
        let cfg = crate::docker::client::DockerClientConfig::with_pipe(
            "//./pipe/keel_nonexistent_events_pipe_99999",
        );
        if let Ok(client) = DockerClient::connect(cfg) {
            let bus = DockerEventBus::default();
            let handle = spawn_event_watcher(client, bus, BackoffPolicy::new(3, 50, 200));
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            handle.stop().await;
        }
    }

    #[test]
    fn spawn_event_watcher_works_outside_tokio_runtime_context() {
        let join = std::thread::spawn(|| {
            let cfg = crate::docker::client::DockerClientConfig::with_pipe(
                "//./pipe/keel_nonexistent_events_pipe_sync_99999",
            );
            let client = DockerClient::connect(cfg)
                .expect("DockerClient::connect should construct a lazy Named Pipe client");
            let bus = DockerEventBus::default();
            let handle = spawn_event_watcher(client, bus, BackoffPolicy::new(3, 50, 200));
            handle.signal_stop();
        });

        join.join()
            .expect("spawn_event_watcher must not panic outside a Tokio runtime context");
    }
}
