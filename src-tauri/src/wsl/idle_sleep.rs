use crate::docker::{
    self, external_named_pipe_connections, is_named_pipe_sleeping, is_named_pipe_waking,
};
use crate::state::AppState;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

/// Polling interval for checking whether `keel-wsl` is completely idle.
pub const IDLE_CHECK_INTERVAL_SECS: u64 = 30;

/// Snapshot of runtime activity used to decide whether `keel-wsl` is safe to auto-sleep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineActivitySnapshot {
    pub engine_online: bool,
    /// Containers holding a live process: running, paused or restarting.
    pub running_containers: u32,
    /// Named Pipe clients other than Keel itself (its own `/events` stream is always open).
    pub external_pipe_connections: usize,
    pub active_builds: usize,
    /// Long-running engine work Keel itself is doing (pulls, pushes, imports, prunes, compose).
    pub active_engine_tasks: usize,
    pub waking_in_flight: bool,
}

impl EngineActivitySnapshot {
    /// Returns `true` when any container, build, Named Pipe client, or in-flight wake is active.
    pub fn is_busy(self) -> bool {
        self.running_containers > 0
            || self.external_pipe_connections > 0
            || self.active_builds > 0
            || self.active_engine_tasks > 0
            || self.waking_in_flight
    }
}

/// Decision returned by [`IdleSleepTracker::evaluate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleDecision {
    /// Auto-idle sleep is disabled or engine is already offline.
    DisabledOrOffline,
    /// Workload or client activity detected; idle timer was reset.
    ActiveReset,
    /// Engine is idle, but elapsed idle time has not reached the configured threshold yet.
    Waiting {
        elapsed: Duration,
        threshold: Duration,
    },
    /// Engine remained completely idle past the threshold and should be put to sleep.
    ShouldSleep,
}

/// Pure, deterministic idle-sleep state machine for unit testing and background scheduling.
#[derive(Debug)]
pub struct IdleSleepTracker {
    idle_since: Option<Instant>,
}

impl Default for IdleSleepTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleSleepTracker {
    pub fn new() -> Self {
        Self { idle_since: None }
    }

    pub fn reset(&mut self) {
        self.idle_since = None;
    }

    pub fn evaluate(
        &mut self,
        now: Instant,
        threshold_minutes: Option<u32>,
        activity: EngineActivitySnapshot,
    ) -> IdleDecision {
        let Some(minutes) = threshold_minutes.filter(|&m| m > 0) else {
            self.idle_since = None;
            return IdleDecision::DisabledOrOffline;
        };

        if !activity.engine_online {
            self.idle_since = None;
            return IdleDecision::DisabledOrOffline;
        }

        if activity.is_busy() {
            self.idle_since = None;
            return IdleDecision::ActiveReset;
        }

        let start = *self.idle_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(start);
        let threshold = Duration::from_secs(u64::from(minutes).saturating_mul(60));

        if elapsed >= threshold {
            self.idle_since = None;
            IdleDecision::ShouldSleep
        } else {
            IdleDecision::Waiting { elapsed, threshold }
        }
    }
}

/// Manages the cancellable Auto-Idle Engine Sleep background monitor.
pub struct IdleSleepMonitor {
    active_token: Mutex<Option<CancellationToken>>,
}

impl Default for IdleSleepMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleSleepMonitor {
    pub fn new() -> Self {
        Self {
            active_token: Mutex::new(None),
        }
    }

    pub fn stop(&self) {
        if let Ok(mut guard) = self.active_token.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
        }
    }

    /// Starts (or cleanly restarts) the idle-sleep monitor loop tied to `CancellationToken`.
    pub fn start(&self, app: AppHandle) {
        let token = CancellationToken::new();
        let child_token = token.clone();

        if let Ok(mut guard) = self.active_token.lock() {
            if let Some(prev) = guard.replace(token) {
                prev.cancel();
            }
        }

        let _handle = tauri::async_runtime::spawn(async move {
            let mut tracker = IdleSleepTracker::new();
            let mut interval = tokio::time::interval(Duration::from_secs(IDLE_CHECK_INTERVAL_SECS));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    () = child_token.cancelled() => {
                        debug!("Auto-idle engine sleep monitor stopped via CancellationToken");
                        break;
                    }
                    _ = interval.tick() => {
                        let state = app.state::<AppState>();
                        let threshold_minutes = state.config.read().await.idle_sleep_minutes;
                        if threshold_minutes.is_none() {
                            tracker.reset();
                            continue;
                        }

                        let activity = sample_engine_activity(&state).await;
                        match tracker.evaluate(Instant::now(), threshold_minutes, activity) {
                            IdleDecision::DisabledOrOffline
                            | IdleDecision::ActiveReset
                            | IdleDecision::Waiting { .. } => {}
                            IdleDecision::ShouldSleep => {
                                info!(
                                    minutes = threshold_minutes.unwrap_or(0),
                                    "keel-wsl reached auto-idle sleep threshold with 0 active workloads; putting engine to sleep (pipe stays open)"
                                );
                                let status = state.sleep_engine().await;
                                let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &status);

                                let configured_gb = state.config.read().await.wsl_memory_gb;
                                let active_alerts = state.telemetry.read().await.active_alerts;
                                let snapshot = crate::telemetry::sample_host_only(
                                    configured_gb,
                                    active_alerts,
                                )
                                .await;
                                {
                                    let mut guard = state.telemetry.write().await;
                                    *guard = snapshot.clone();
                                }
                                if let Some(window) =
                                    app.get_webview_window(crate::tray::MAIN_WINDOW_LABEL)
                                {
                                    let _ = window.emit(
                                        crate::telemetry::TELEMETRY_EVENT_NAME,
                                        &snapshot,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

async fn sample_engine_activity(state: &AppState) -> EngineActivitySnapshot {
    if is_named_pipe_sleeping() {
        return EngineActivitySnapshot::default();
    }
    let waking_in_flight = is_named_pipe_waking();
    if waking_in_flight {
        return EngineActivitySnapshot {
            engine_online: true,
            waking_in_flight: true,
            ..EngineActivitySnapshot::default()
        };
    }
    let client = state.docker_client.read().await.clone();
    let Some(client) = client else {
        return EngineActivitySnapshot {
            engine_online: waking_in_flight,
            waking_in_flight,
            ..EngineActivitySnapshot::default()
        };
    };

    let ping_ok = tokio::time::timeout(Duration::from_secs(2), client.ping_once())
        .await
        .is_ok_and(|res| res.is_ok());
    if !ping_ok {
        return EngineActivitySnapshot {
            engine_online: waking_in_flight,
            waking_in_flight,
            ..EngineActivitySnapshot::default()
        };
    }

    let active_builds = state.active_builds_count();
    let active_engine_tasks = state.active_engine_tasks_count();

    let running_containers = match tokio::time::timeout(
        Duration::from_secs(2),
        docker::list_containers(&client, false),
    )
    .await
    {
        // `all=false` lists every container with a live process, paused and restarting included.
        Ok(Ok(list)) => u32::try_from(list.len()).unwrap_or(u32::MAX),
        // Conservative on probe error: assume busy so we never kill an active engine.
        Ok(Err(_)) | Err(_) => {
            return EngineActivitySnapshot {
                engine_online: true,
                running_containers: 1,
                external_pipe_connections: external_named_pipe_connections(),
                active_builds,
                active_engine_tasks,
                waking_in_flight,
            }
        }
    };

    EngineActivitySnapshot {
        engine_online: true,
        running_containers,
        external_pipe_connections: external_named_pipe_connections(),
        active_builds,
        active_engine_tasks,
        waking_in_flight,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_or_offline_never_triggers_sleep() {
        let mut tracker = IdleSleepTracker::new();
        let t0 = Instant::now();

        let idle_online = EngineActivitySnapshot {
            engine_online: true,
            running_containers: 0,
            external_pipe_connections: 0,
            active_builds: 0,
            active_engine_tasks: 0,
            waking_in_flight: false,
        };
        assert_eq!(
            tracker.evaluate(t0, None, idle_online),
            IdleDecision::DisabledOrOffline
        );

        let offline = EngineActivitySnapshot::default();
        assert_eq!(
            tracker.evaluate(t0 + Duration::from_secs(600), Some(5), offline),
            IdleDecision::DisabledOrOffline
        );
    }

    #[test]
    fn running_container_pipe_connection_or_build_resets_idle_timer() {
        let mut tracker = IdleSleepTracker::new();
        let t0 = Instant::now();
        let idle = EngineActivitySnapshot {
            engine_online: true,
            running_containers: 0,
            external_pipe_connections: 0,
            active_builds: 0,
            active_engine_tasks: 0,
            waking_in_flight: false,
        };

        assert!(matches!(
            tracker.evaluate(t0, Some(5), idle),
            IdleDecision::Waiting { .. }
        ));

        // 4 minutes idle, then a container starts -> must reset
        let with_container = EngineActivitySnapshot {
            running_containers: 1,
            ..idle
        };
        assert_eq!(
            tracker.evaluate(t0 + Duration::from_secs(240), Some(5), with_container),
            IdleDecision::ActiveReset
        );

        // Active Named Pipe client (e.g. docker exec / build) -> must reset
        let with_pipe = EngineActivitySnapshot {
            external_pipe_connections: 1,
            ..idle
        };
        assert_eq!(
            tracker.evaluate(t0 + Duration::from_secs(300), Some(5), with_pipe),
            IdleDecision::ActiveReset
        );

        // Active build -> must reset
        let with_build = EngineActivitySnapshot {
            active_builds: 1,
            ..idle
        };
        assert_eq!(
            tracker.evaluate(t0 + Duration::from_secs(360), Some(5), with_build),
            IdleDecision::ActiveReset
        );

        // Keel pulling an image itself -> must reset
        let with_task = EngineActivitySnapshot {
            active_engine_tasks: 1,
            ..idle
        };
        assert_eq!(
            tracker.evaluate(t0 + Duration::from_secs(380), Some(5), with_task),
            IdleDecision::ActiveReset
        );

        // Only after a full 5 minutes of uninterrupted idleness does it trigger sleep
        let t_idle_start = t0 + Duration::from_secs(400);
        assert!(matches!(
            tracker.evaluate(t_idle_start, Some(5), idle),
            IdleDecision::Waiting { .. }
        ));
        assert_eq!(
            tracker.evaluate(t_idle_start + Duration::from_secs(300), Some(5), idle),
            IdleDecision::ShouldSleep
        );

        let waking = EngineActivitySnapshot {
            waking_in_flight: true,
            ..idle
        };
        assert_eq!(
            tracker.evaluate(t_idle_start + Duration::from_secs(301), Some(5), waking),
            IdleDecision::ActiveReset
        );
    }

    #[tokio::test]
    async fn post_sleep_host_only_snapshot_reports_offline_and_zero_wsl_used() {
        let snapshot = crate::telemetry::sample_host_only(4, 1).await;
        assert!(!snapshot.engine_online);
        assert_eq!(snapshot.wsl_used_mb, 0.0);
        assert_eq!(snapshot.wsl_limit_mb, 4096.0);
        assert_eq!(snapshot.wsl_distro, None);
        assert_eq!(snapshot.disk_used_gb, 0.0);
        assert_eq!(snapshot.active_alerts, 1);
        assert!(snapshot.keel_ram_mb >= 0.0);
    }
}
