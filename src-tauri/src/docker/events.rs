use crate::contracts::DockerDeltaEvent;
use crate::docker::client::{is_offline_error, BackoffPolicy, DockerClient};
use crate::docker::named_pipe_bridge::{is_named_pipe_sleeping, is_named_pipe_waking};
use bollard::models::{EventMessage, EventMessageTypeEnum};
use bollard::system::EventsOptions;
use futures_util::StreamExt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::async_runtime::JoinHandle;
use tokio::sync::{broadcast, watch};
use tracing::{debug, warn};

/// Default broadcast channel buffer capacity for normalized Docker Engine delta events.
pub const DEFAULT_EVENT_BUS_CAPACITY: usize = 256;

/// Default number of consecutive `/events` stream failures before notifying `AppState` offline.
pub const DEFAULT_OFFLINE_FAILURE_THRESHOLD: u32 = 3;

/// `entity_type` of the synthetic event published after `/events` (re)connects.
pub const RESYNC_ENTITY_TYPE: &str = "daemon";

/// `action` of the synthetic event published after `/events` (re)connects.
///
/// Events that happened while the stream was down are lost, so every consumer holding derived
/// state (port forwards, container lists) must reconcile from scratch when it sees this.
pub const RESYNC_ACTION: &str = "keel_resync";

/// How long the stream must stay open before it counts as (re)connected.
const RESYNC_SETTLE_DELAY: Duration = Duration::from_secs(1);

/// Returns `true` for the synthetic "stream (re)connected, reconcile everything" event.
pub fn is_resync_event(event: &DockerDeltaEvent) -> bool {
    event.entity_type == RESYNC_ENTITY_TYPE && event.action == RESYNC_ACTION
}

/// Container events that change nothing Keel shows. A healthcheck alone fires three `exec_*`
/// events per run, and each one used to reload the container list and the open container.
fn is_unobservable_action(event: &DockerDeltaEvent) -> bool {
    event.entity_type == "container"
        && (event.action.starts_with("exec_")
            || matches!(
                event.action.as_str(),
                "attach" | "detach" | "top" | "resize" | "copy" | "export" | "archive-path"
            ))
}

fn resync_event() -> DockerDeltaEvent {
    DockerDeltaEvent {
        entity_type: RESYNC_ENTITY_TYPE.to_string(),
        action: RESYNC_ACTION.to_string(),
        entity_id: String::new(),
        timestamp: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX)),
    }
}

/// Callback invoked when the Docker `/events` watcher observes repeated failures
/// while the engine is neither sleeping nor waking.
pub type OfflineCallback =
    Arc<dyn Fn(u32, String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Input state evaluated by [`should_notify_offline`] to decide whether to emit
/// an offline notification and trigger a recovery check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfflineNotifyState {
    pub consecutive_failures: u32,
    pub threshold: u32,
    pub is_sleeping: bool,
    pub is_waking: bool,
    pub already_notified: bool,
}

/// Returns `true` when the watcher should emit an offline notification / recovery check.
pub const fn should_notify_offline(state: OfflineNotifyState) -> bool {
    !state.is_sleeping
        && !state.is_waking
        && !state.already_notified
        && state.threshold > 0
        && state.consecutive_failures >= state.threshold
}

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

    /// Returns `true` while the watcher task is still running.
    pub fn is_alive(&self) -> bool {
        !*self.shutdown_tx.borrow() && !self.task.inner().is_finished()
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
    spawn_event_watcher_with_offline_hook(
        client,
        bus,
        backoff,
        DEFAULT_OFFLINE_FAILURE_THRESHOLD,
        None,
    )
}

/// Spawns a resilient background watcher for Docker Engine `/events` with an optional
/// repeated-offline notification callback (guarded against sleeping/waking states).
pub fn spawn_event_watcher_with_offline_hook(
    client: DockerClient,
    bus: DockerEventBus,
    backoff: BackoffPolicy,
    offline_threshold: u32,
    on_offline: Option<OfflineCallback>,
) -> EventWatcherHandle {
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let task = tauri::async_runtime::spawn(async move {
        let mut consecutive_failures: u32 = 0;
        let mut offline_notified = false;

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let mut stream = client
                .docker()
                .events(Some(EventsOptions::<String>::default()));

            let mut stream_had_event = false;
            let mut resync_pending = true;
            let settle = tokio::time::sleep(RESYNC_SETTLE_DELAY);
            tokio::pin!(settle);

            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            return;
                        }
                    }
                    () = &mut settle, if resync_pending => {
                        resync_pending = false;
                        if client.ping_once().await.is_ok() {
                            consecutive_failures = 0;
                            offline_notified = false;
                            let _ = bus.publish(resync_event());
                        }
                    }
                    maybe_item = stream.next() => {
                        match maybe_item {
                            Some(Ok(msg)) => {
                                stream_had_event = true;
                                consecutive_failures = 0;
                                offline_notified = false;
                                if let Some(delta) = normalize_docker_event(&msg)
                                    .filter(|delta| !is_unobservable_action(delta))
                                {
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
                                let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
                                if is_offline_error(&err) {
                                    warn!(
                                        attempt = consecutive_failures,
                                        delay_ms,
                                        "Docker Engine offline during events watch; backing off"
                                    );
                                } else {
                                    warn!(
                                        attempt = consecutive_failures,
                                        delay_ms,
                                        error = %err,
                                        "Docker events stream error; backing off"
                                    );
                                }
                                if should_notify_offline(OfflineNotifyState {
                                    consecutive_failures,
                                    threshold: offline_threshold,
                                    is_sleeping: is_named_pipe_sleeping(),
                                    is_waking: is_named_pipe_waking(),
                                    already_notified: offline_notified,
                                }) {
                                    offline_notified = true;
                                    if let Some(ref hook) = on_offline {
                                        let hook_fn = Arc::clone(hook);
                                        let reason = err.to_string();
                                        let failures = consecutive_failures;
                                        tauri::async_runtime::spawn(async move {
                                            hook_fn(failures, reason).await;
                                        });
                                    }
                                }
                                break;
                            }
                            None => {
                                if !stream_had_event {
                                    consecutive_failures = consecutive_failures.saturating_add(1);
                                    if should_notify_offline(OfflineNotifyState {
                                        consecutive_failures,
                                        threshold: offline_threshold,
                                        is_sleeping: is_named_pipe_sleeping(),
                                        is_waking: is_named_pipe_waking(),
                                        already_notified: offline_notified,
                                    }) {
                                        offline_notified = true;
                                        if let Some(ref hook) = on_offline {
                                            let hook_fn = Arc::clone(hook);
                                            let failures = consecutive_failures;
                                            tauri::async_runtime::spawn(async move {
                                                hook_fn(
                                                    failures,
                                                    "Docker events stream closed repeatedly"
                                                        .to_string(),
                                                )
                                                .await;
                                            });
                                        }
                                    }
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

    #[test]
    fn healthcheck_exec_events_are_dropped_but_health_changes_are_kept() {
        let event = |entity_type: &str, action: &str| DockerDeltaEvent {
            entity_type: entity_type.to_string(),
            action: action.to_string(),
            entity_id: "c1".to_string(),
            timestamp: 0,
        };
        for action in ["exec_create", "exec_start", "exec_die", "top", "attach"] {
            assert!(
                is_unobservable_action(&event("container", action)),
                "{action}"
            );
        }
        for action in ["start", "die", "health_status", "rename", "update"] {
            assert!(
                !is_unobservable_action(&event("container", action)),
                "{action}"
            );
        }
        assert!(!is_unobservable_action(&event("image", "top")));
        assert!(!is_unobservable_action(&resync_event()));
    }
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
    fn offline_notification_guard_respects_threshold_and_sleep_state() {
        assert!(!should_notify_offline(OfflineNotifyState {
            consecutive_failures: 2,
            threshold: 3,
            is_sleeping: false,
            is_waking: false,
            already_notified: false,
        }));
        assert!(should_notify_offline(OfflineNotifyState {
            consecutive_failures: 3,
            threshold: 3,
            is_sleeping: false,
            is_waking: false,
            already_notified: false,
        }));
        assert!(should_notify_offline(OfflineNotifyState {
            consecutive_failures: 5,
            threshold: 3,
            is_sleeping: false,
            is_waking: false,
            already_notified: false,
        }));
        assert!(!should_notify_offline(OfflineNotifyState {
            consecutive_failures: 5,
            threshold: 3,
            is_sleeping: true,
            is_waking: false,
            already_notified: false,
        }));
        assert!(!should_notify_offline(OfflineNotifyState {
            consecutive_failures: 5,
            threshold: 3,
            is_sleeping: false,
            is_waking: true,
            already_notified: false,
        }));
        assert!(!should_notify_offline(OfflineNotifyState {
            consecutive_failures: 5,
            threshold: 3,
            is_sleeping: false,
            is_waking: false,
            already_notified: true,
        }));
        assert!(!should_notify_offline(OfflineNotifyState {
            consecutive_failures: 5,
            threshold: 0,
            is_sleeping: false,
            is_waking: false,
            already_notified: false,
        }));
    }

    #[tokio::test]
    async fn event_watcher_invokes_offline_hook_after_threshold_when_awake() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_ref = Arc::clone(&hits);
        let cfg = crate::docker::client::DockerClientConfig::with_pipe(
            "//./pipe/keel_nonexistent_events_pipe_hook_99999",
        );
        if let Ok(client) = DockerClient::connect(cfg) {
            let bus = DockerEventBus::default();
            let hook: OfflineCallback = Arc::new(move |_failures, _reason| {
                let c = Arc::clone(&hits_ref);
                Box::pin(async move {
                    c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                })
            });
            let handle = spawn_event_watcher_with_offline_hook(
                client,
                bus,
                BackoffPolicy::new(5, 5, 10),
                2,
                Some(hook),
            );
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            handle.stop().await;
            assert!(
                hits.load(std::sync::atomic::Ordering::SeqCst) <= 1,
                "offline callback should fire at most once per outage window"
            );
            if !is_named_pipe_sleeping() && !is_named_pipe_waking() {
                assert_eq!(
                    hits.load(std::sync::atomic::Ordering::SeqCst),
                    1,
                    "offline callback must fire once after threshold failures while awake"
                );
            }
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
