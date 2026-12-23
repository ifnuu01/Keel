use crate::config;
use crate::contracts::{
    AppConfig, BuildRecord, BuildStatus, BuildStep, EngineMode, KeelError, KeelResult,
    TelemetrySnapshot, TrayCloseBehavior,
};
use crate::databases::DatabaseManager;
use crate::docker::builds_networks::{
    is_same_build_window, spawn_buildkit_history_watcher, BuildProgressEvent,
    CliBuildProgressEvent, MAX_BUILD_LOG_LINES,
};
use crate::docker::wsl_bridge::{
    discover_docker_wsl_distro_outcome_for_mode, ensure_wsl_dockerd_ready, restart_dockerd,
    stop_dockerd_gracefully, terminate_wsl_distro, touch_dockerd_stop_sentinel,
    DistroDiscoveryOutcome, DockerdStopIntent, RelayBackend,
};
use crate::docker::{
    abort_named_pipe_wake, active_wsl_bridge_distro, docker_desktop_exe_exists,
    ensure_named_pipe_bridge_with_wake, ensure_wsl_docker_bridge_for_mode, is_named_pipe_sleeping,
    is_named_pipe_waking, set_named_pipe_sleeping, spawn_event_watcher_with_offline_hook,
    stop_named_pipe_bridge, stop_wsl_docker_bridge, BackoffPolicy, ContainerPortForwarder,
    DockerClient, DockerClientConfig, DockerEventBus, EngineLifecycleState, EngineStatus,
    EventWatcherHandle, ImportCancellationRegistry, LogsExecManager, OfflineCallback,
    PipeWakeCallback, PushCancellationRegistry, DEFAULT_KEEL_PIPE,
    DEFAULT_OFFLINE_FAILURE_THRESHOLD, WAKE_ENGINE_TIMEOUT,
};
use crate::telemetry::TelemetryController;
use crate::wsl::idle_sleep::IdleSleepMonitor;
use crate::wsl::supervisor::WslKeepaliveSupervisor;
use futures_util::StreamExt as _;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Notify, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// Live in-flight UI build state tracked with a bounded 1,000-line ring buffer.
#[derive(Debug, Clone)]
pub struct LiveUiBuildState {
    pub record: BuildRecord,
    pub logs: VecDeque<String>,
    pub cancel: CancellationToken,
    pub last_activity_at: i64,
}

/// Live in-flight CLI `BuildKit` build fed by the `Control/Status` gRPC stream (`TKT-KEEL-86`).
#[derive(Debug, Clone)]
pub struct LiveCliBuildState {
    pub record: BuildRecord,
    pub logs: VecDeque<String>,
    pub last_activity_at: i64,
}

/// A CLI build that just left Active, kept so History shows its steps/logs immediately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedCliBuild {
    pub record: BuildRecord,
    pub logs: Vec<String>,
}

/// Bound for [`AppState::recent_cli_builds`].
pub const MAX_RECENT_CLI_BUILDS: usize = 20;

/// Merges the final `BuildHistoryRecord` from a `COMPLETE` event with the live state.
///
/// Status, duration, error and step counters come from `BuildKit`'s final record; the step
/// list and logs come from the live stream (the record itself carries neither).
pub fn merge_completed_cli_build(
    live: LiveCliBuildState,
    completed: Option<BuildRecord>,
) -> CompletedCliBuild {
    let LiveCliBuildState {
        record: live_record,
        logs,
        ..
    } = live;
    let mut record = if let Some(mut done) = completed {
        if done.steps.is_empty() {
            done.steps = live_record.steps;
        }
        done.cached_steps = done.cached_steps.or(live_record.cached_steps);
        done.total_steps = done.total_steps.or(live_record.total_steps);
        done
    } else {
        let mut fallback = live_record;
        if fallback.status == BuildStatus::Running {
            fallback.status = BuildStatus::Cancelled;
        }
        fallback
    };
    record.source = Some("cli".to_string());
    CompletedCliBuild {
        record,
        logs: Vec::from(logs),
    }
}

pub const KEEL_APP_NAME: &str = "Keel";
pub const KEEL_WSL_DISTRO: &str = "keel-wsl";
pub const DOCKER_DELTA_EVENT_NAME: &str = "docker:delta-event";

/// Per-container Docker stop grace period (seconds) during explicit quit or `stop_engine`.
pub const GRACEFUL_CONTAINER_STOP_SECS: i64 = 4;

/// Total wall-clock budget for stopping all running containers before VM termination.
pub const GRACEFUL_SHUTDOWN_TOTAL_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum concurrent `docker stop` requests issued during graceful shutdown.
const MAX_CONCURRENT_GRACEFUL_STOPS: usize = 16;

/// Outcome summary returned by [`stop_containers_bounded`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GracefulStopSummary {
    pub attempted: usize,
    pub stopped: usize,
    pub failed: usize,
    pub timed_out: bool,
}

/// Runs `stop_fn` concurrently across `container_ids` bounded by `total_timeout`.
/// Partial completions are counted accurately even if one or more containers hang past the deadline.
pub async fn stop_containers_bounded<F, Fut>(
    container_ids: Vec<String>,
    total_timeout: Duration,
    stop_fn: F,
) -> GracefulStopSummary
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = KeelResult<()>>,
{
    let attempted = container_ids.len();
    if attempted == 0 {
        return GracefulStopSummary::default();
    }

    let stopped = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);

    let work = futures_util::stream::iter(container_ids)
        .map(|id| {
            let fut = stop_fn(id);
            let stopped_ref = &stopped;
            let failed_ref = &failed;
            async move {
                match fut.await {
                    Ok(()) => {
                        stopped_ref.fetch_add(1, Ordering::AcqRel);
                    }
                    Err(err) => {
                        failed_ref.fetch_add(1, Ordering::AcqRel);
                        debug!(error = %err, "Container graceful stop returned error");
                    }
                }
            }
        })
        .buffer_unordered(MAX_CONCURRENT_GRACEFUL_STOPS)
        .collect::<Vec<()>>();

    let timed_out = tokio::time::timeout(total_timeout, work).await.is_err();

    GracefulStopSummary {
        attempted,
        stopped: stopped.load(Ordering::Acquire),
        failed: failed.load(Ordering::Acquire),
        timed_out,
    }
}

/// RAII guard incrementing an `AppState` activity counter on creation and decrementing on drop.
pub struct ActivityGuard {
    counter: Arc<AtomicUsize>,
}

impl ActivityGuard {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self {
            counter: Arc::clone(counter),
        }
    }
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The engine-owned `/events` watcher together with the endpoint it is attached to.
struct EngineEventWatcher {
    endpoint: String,
    handle: EventWatcherHandle,
}

/// Shared runtime state managed by Tauri across IPC commands.
pub struct AppState {
    pub config: RwLock<AppConfig>,
    pub telemetry: RwLock<TelemetrySnapshot>,
    pub databases: DatabaseManager,
    pub docker_client: RwLock<Option<DockerClient>>,
    pub docker_events: DockerEventBus,
    pub port_forwarder: ContainerPortForwarder,
    pub logs_exec: LogsExecManager,
    pub push_cancellations: PushCancellationRegistry,
    pub import_cancellations: ImportCancellationRegistry,
    pub telemetry_controller: TelemetryController,
    pub wsl_supervisor: WslKeepaliveSupervisor,
    pub idle_sleep_monitor: IdleSleepMonitor,
    pub window_lifecycle_lock: Mutex<()>,
    pub build_history: RwLock<Vec<BuildRecord>>,
    pub build_logs: RwLock<HashMap<String, Vec<String>>>,
    pub live_ui_builds: Mutex<HashMap<String, LiveUiBuildState>>,
    pub live_cli_builds: Mutex<HashMap<String, LiveCliBuildState>>,
    pub recent_cli_builds: Mutex<VecDeque<CompletedCliBuild>>,
    pub active_builds: Arc<AtomicUsize>,
    active_engine_tasks: Arc<AtomicUsize>,
    pub data_dir: String,
    minimize_to_tray: AtomicBool,
    tray_close_behavior: Mutex<TrayCloseBehavior>,
    quitting: AtomicBool,
    startup_in_progress: AtomicBool,
    startup_notify: Notify,
    stop_generation: AtomicU64,
    app_handle: Mutex<Option<AppHandle>>,
    sleep_distro: Mutex<Option<String>>,
    event_watcher: Mutex<Option<EngineEventWatcher>>,
    event_bridge_token: Mutex<Option<CancellationToken>>,
    buildkit_watcher_token: Mutex<Option<CancellationToken>>,
    buildkit_watcher_generation: AtomicU64,
    buildkit_stream_connected: AtomicBool,
    disk_usage_dirty: AtomicBool,
    recovery_in_progress: AtomicBool,
    last_event_recovery_at: Mutex<Option<Instant>>,
}

impl AppState {
    pub fn new(data_dir: String) -> Self {
        let loaded_config = config::load_app_config_or_default(&data_dir);
        let minimize_to_tray = loaded_config.minimize_to_tray;
        let tray_close_behavior = loaded_config.tray_close_behavior;
        let initial_telemetry = TelemetrySnapshot {
            wsl_limit_mb: f64::from(loaded_config.wsl_memory_gb.max(1)) * 1024.0,
            ..TelemetrySnapshot::default()
        };
        let databases = DatabaseManager::new(data_dir.clone());

        let initial_builds =
            crate::docker::builds_networks::load_persisted_build_history(&data_dir);

        Self {
            config: RwLock::new(loaded_config),
            telemetry: RwLock::new(initial_telemetry),
            databases,
            docker_client: RwLock::new(None),
            docker_events: DockerEventBus::default(),
            port_forwarder: ContainerPortForwarder::new(),
            logs_exec: LogsExecManager::new(),
            push_cancellations: PushCancellationRegistry::default(),
            import_cancellations: ImportCancellationRegistry::default(),
            telemetry_controller: TelemetryController::new(),
            wsl_supervisor: WslKeepaliveSupervisor::new(),
            idle_sleep_monitor: IdleSleepMonitor::new(),
            window_lifecycle_lock: Mutex::new(()),
            build_history: RwLock::new(initial_builds),
            build_logs: RwLock::new(HashMap::new()),
            live_ui_builds: Mutex::new(HashMap::new()),
            live_cli_builds: Mutex::new(HashMap::new()),
            recent_cli_builds: Mutex::new(VecDeque::new()),
            active_builds: Arc::new(AtomicUsize::new(0)),
            active_engine_tasks: Arc::new(AtomicUsize::new(0)),
            data_dir,
            minimize_to_tray: AtomicBool::new(minimize_to_tray),
            tray_close_behavior: Mutex::new(tray_close_behavior),
            quitting: AtomicBool::new(false),
            startup_in_progress: AtomicBool::new(false),
            startup_notify: Notify::new(),
            stop_generation: AtomicU64::new(0),
            app_handle: Mutex::new(None),
            sleep_distro: Mutex::new(None),
            event_watcher: Mutex::new(None),
            event_bridge_token: Mutex::new(None),
            buildkit_watcher_token: Mutex::new(None),
            buildkit_watcher_generation: AtomicU64::new(0),
            buildkit_stream_connected: AtomicBool::new(false),
            disk_usage_dirty: AtomicBool::new(false),
            recovery_in_progress: AtomicBool::new(false),
            last_event_recovery_at: Mutex::new(None),
        }
    }

    pub fn set_app_handle(&self, app: AppHandle) {
        if let Ok(mut guard) = self.app_handle.lock() {
            *guard = Some(app.clone());
        }
        let hook_app = app;
        self.wsl_supervisor
            .set_on_restart_hook(Arc::new(move |distro| {
                let app = hook_app.clone();
                Box::pin(async move {
                    if is_named_pipe_sleeping() || is_named_pipe_waking() {
                        return;
                    }
                    let state = app.state::<AppState>();
                    let gen_before = state.stop_generation();
                    let engine_mode = state.config.read().await.engine_mode;
                    if let Err(err) = ensure_wsl_dockerd_ready(&distro, engine_mode).await {
                        warn!(
                            distro = %distro,
                            error = %err,
                            "Failed ensuring dockerd ready after keepalive watchdog respawn"
                        );
                        return;
                    }
                    if state.stop_generation() != gen_before || is_named_pipe_sleeping() {
                        return;
                    }
                    if let Ok(client) = state.reconnect_docker_client().await {
                        let status = client.to_engine_status(true, Some(distro), None);
                        crate::tray::update_tray_engine_state(&app, EngineLifecycleState::Running);
                        let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &status);
                    }
                })
            }));
    }

    fn app_handle_cloned(&self) -> Option<AppHandle> {
        self.app_handle.lock().ok().and_then(|g| g.clone())
    }

    pub fn stop_generation(&self) -> u64 {
        self.stop_generation.load(Ordering::Acquire)
    }

    fn update_tray_lifecycle(&self, state: EngineLifecycleState) {
        if let Some(app) = self.app_handle_cloned() {
            crate::tray::update_tray_engine_state(&app, state);
        }
    }

    pub fn resolve_default_data_dir() -> String {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            if !local_app_data.trim().is_empty() {
                return format!(r"{}\Keel", local_app_data.trim_end_matches('\\'));
            }
        }
        String::from(r"%LOCALAPPDATA%\Keel")
    }

    pub fn should_minimize_to_tray(&self) -> bool {
        self.minimize_to_tray.load(Ordering::Acquire)
    }

    pub fn set_minimize_to_tray(&self, enabled: bool) {
        self.minimize_to_tray.store(enabled, Ordering::Release);
    }

    pub fn tray_close_behavior(&self) -> TrayCloseBehavior {
        self.tray_close_behavior
            .lock()
            .map_or(TrayCloseBehavior::DestroyWebview, |guard| *guard)
    }

    pub fn set_tray_close_behavior(&self, behavior: TrayCloseBehavior) {
        if let Ok(mut guard) = self.tray_close_behavior.lock() {
            *guard = behavior;
        }
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::Acquire)
    }

    pub fn mark_quitting(&self) {
        self.quitting.store(true, Ordering::Release);
    }

    /// Reverts [`Self::mark_quitting`] when an update install fails and Keel keeps running.
    pub fn cancel_quitting(&self) {
        self.quitting.store(false, Ordering::Release);
    }

    /// Atomically marks the app as quitting. Returns `true` only for the first caller.
    pub fn begin_quitting(&self) -> bool {
        !self.quitting.swap(true, Ordering::AcqRel)
    }

    /// Marks the cached `Docker` `/system/df` disk usage probe as stale so the next
    /// telemetry tick refreshes it immediately instead of waiting for the 60-second interval.
    pub fn mark_disk_usage_dirty(&self) {
        self.disk_usage_dirty.store(true, Ordering::Release);
    }

    /// Consumes and clears the pending disk usage dirty flag.
    pub fn take_disk_usage_dirty(&self) -> bool {
        self.disk_usage_dirty.swap(false, Ordering::AcqRel)
    }

    /// Exposes the `AtomicBool` dirty flag for the background telemetry sampler loop.
    pub fn disk_usage_dirty_flag(&self) -> &AtomicBool {
        &self.disk_usage_dirty
    }

    /// Marks an image build as in flight and returns an RAII guard that decrements on drop.
    pub fn begin_build(&self) -> ActivityGuard {
        ActivityGuard::new(&self.active_builds)
    }

    /// Marks long-running engine work (pull, push, import, prune, compose) as in flight so
    /// auto-idle sleep never stops the engine underneath it.
    pub fn begin_engine_task(&self) -> ActivityGuard {
        ActivityGuard::new(&self.active_engine_tasks)
    }

    /// Returns the number of in-flight engine tasks started by Keel itself.
    pub fn active_engine_tasks_count(&self) -> usize {
        self.active_engine_tasks.load(Ordering::Acquire)
    }

    /// Returns the number of currently active in-flight image builds.
    pub fn active_builds_count(&self) -> usize {
        self.active_builds.load(Ordering::Acquire)
    }

    /// Registers a new running UI build so Active Builds sees it immediately and Cancel can abort it.
    pub fn register_live_ui_build(&self, record: BuildRecord, cancel: CancellationToken) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(record.started_at, |d| {
                i64::try_from(d.as_secs()).unwrap_or(record.started_at)
            });
        let build_id = record.id.clone();
        if let Ok(mut guard) = self.live_ui_builds.lock() {
            guard.insert(
                build_id,
                LiveUiBuildState {
                    record,
                    logs: VecDeque::new(),
                    cancel,
                    last_activity_at: now,
                },
            );
        }
    }

    /// Appends a streamed line/step event to the active UI build state (bounded 1,000-line ring).
    pub fn push_live_ui_build_event(&self, evt: &BuildProgressEvent) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
        if let Ok(mut guard) = self.live_ui_builds.lock() {
            if let Some(entry) = guard.get_mut(&evt.build_id) {
                entry.last_activity_at = now.max(entry.last_activity_at);
                if !evt.line.is_empty() {
                    if entry.logs.len() >= MAX_BUILD_LOG_LINES {
                        entry.logs.pop_front();
                    }
                    entry.logs.push_back(evt.line.clone());
                }
                if let Some(step) = &evt.step {
                    if let Some(existing) = entry
                        .record
                        .steps
                        .iter_mut()
                        .find(|s| s.index == step.index)
                    {
                        *existing = step.clone();
                    } else {
                        entry.record.steps.push(step.clone());
                    }
                    entry.record.cached_steps = Some(
                        u32::try_from(entry.record.steps.iter().filter(|s| s.cached).count())
                            .unwrap_or(0),
                    );
                    entry.record.total_steps =
                        Some(u32::try_from(entry.record.steps.len()).unwrap_or(0));
                }
                entry.record.status = evt.status;
                if now >= entry.record.started_at {
                    entry.record.duration_ms =
                        u64::try_from(now - entry.record.started_at).unwrap_or(0) * 1000;
                }
            }
        }
    }

    /// Removes a finished UI build from live tracking and marks disk usage dirty.
    pub fn finish_live_ui_build(&self, build_id: &str) {
        if let Ok(mut guard) = self.live_ui_builds.lock() {
            guard.remove(build_id);
        }
        self.mark_disk_usage_dirty();
    }

    /// Cancels an active UI build via its [`CancellationToken`]; returns `false` if not found.
    pub fn cancel_live_ui_build(&self, build_id: &str) -> bool {
        if let Ok(guard) = self.live_ui_builds.lock() {
            if let Some(entry) = guard.get(build_id) {
                entry.cancel.cancel();
                return true;
            }
        }
        false
    }

    /// Snapshots all active UI builds along with their live logs and steps.
    pub fn snapshot_live_ui_builds(&self) -> Vec<(BuildRecord, Vec<String>, i64)> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
        self.live_ui_builds.lock().ok().map_or_default(|guard| {
            guard
                .values()
                .map(|entry| {
                    let mut rec = entry.record.clone();
                    if now >= rec.started_at && rec.status == BuildStatus::Running {
                        rec.duration_ms = u64::try_from(now - rec.started_at).unwrap_or(0) * 1000;
                    }
                    (rec, Vec::from(entry.logs.clone()), entry.last_activity_at)
                })
                .collect()
        })
    }

    /// Returns live steps and logs for an in-flight UI build if currently running.
    pub fn live_ui_build_details(&self, build_id: &str) -> Option<(Vec<BuildStep>, Vec<String>)> {
        self.live_ui_builds.lock().ok().and_then(|guard| {
            guard
                .get(build_id)
                .map(|entry| (entry.record.steps.clone(), Vec::from(entry.logs.clone())))
        })
    }

    /// Returns `true` when `record` (a CLI `BuildKit` record) is a Keel UI build already in flight.
    pub fn matches_live_ui_build(&self, record: &BuildRecord) -> bool {
        self.live_ui_builds.lock().is_ok_and(|guard| {
            guard
                .values()
                .any(|ui| is_same_build_window(&ui.record, record))
        })
    }

    /// Live UI builds + live CLI builds (drives the global `Active (N)` badge).
    pub fn active_build_total(&self) -> usize {
        let ui = self.live_ui_builds.lock().map_or(0, |g| g.len());
        let cli = self.live_cli_builds.lock().map_or(0, |g| g.len());
        ui + cli
    }

    /// Whether the `BuildKit` `ListenBuildHistory` gRPC stream is currently open.
    pub fn is_buildkit_stream_connected(&self) -> bool {
        self.buildkit_stream_connected.load(Ordering::Acquire)
    }

    /// `true` while `generation` is the most recently started `BuildKit` watcher, so a watcher
    /// that is shutting down never clears state owned by its replacement.
    pub fn is_current_buildkit_watcher(&self, generation: u64) -> bool {
        self.buildkit_watcher_generation.load(Ordering::Acquire) == generation
    }

    /// Sets the stream flag and returns the previous value.
    pub fn set_buildkit_stream_connected(&self, connected: bool) -> bool {
        self.buildkit_stream_connected
            .swap(connected, Ordering::AcqRel)
    }

    /// Registers a running CLI build from a `STARTED` event. Returns `false` when it is already
    /// tracked or is the `BuildKit` twin of a Keel UI build (no `Keel` + `CLI` duplicate).
    pub fn register_live_cli_build(&self, record: BuildRecord) -> bool {
        if self.matches_live_ui_build(&record) {
            return false;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(record.started_at, |d| {
                i64::try_from(d.as_secs()).unwrap_or(record.started_at)
            });
        let Ok(mut guard) = self.live_cli_builds.lock() else {
            return false;
        };
        if guard.contains_key(&record.id) {
            return false;
        }
        guard.insert(
            record.id.clone(),
            LiveCliBuildState {
                record,
                logs: VecDeque::new(),
                last_activity_at: now,
            },
        );
        true
    }

    /// Applies throttled `Status` progress (bounded 1,000-line ring) and returns the event payload.
    pub fn apply_live_cli_progress(
        &self,
        build_id: &str,
        steps: Vec<BuildStep>,
        lines: Vec<String>,
        activity_at: i64,
    ) -> Option<CliBuildProgressEvent> {
        let mut guard = self.live_cli_builds.lock().ok()?;
        let entry = guard.get_mut(build_id)?;
        entry.last_activity_at = activity_at.max(entry.last_activity_at);
        for line in &lines {
            if entry.logs.len() >= MAX_BUILD_LOG_LINES {
                entry.logs.pop_front();
            }
            entry.logs.push_back(line.clone());
        }
        if !steps.is_empty() {
            let cached = u32::try_from(steps.iter().filter(|s| s.cached).count()).unwrap_or(0);
            let total = u32::try_from(steps.len()).unwrap_or(0);
            entry.record.cached_steps = Some(cached);
            entry.record.total_steps = Some(total.max(entry.record.total_steps.unwrap_or(0)));
            entry.record.steps = steps;
        }
        if activity_at >= entry.record.started_at {
            entry.record.duration_ms =
                u64::try_from(activity_at - entry.record.started_at).unwrap_or(0) * 1000;
        }
        Some(CliBuildProgressEvent {
            build_id: build_id.to_string(),
            steps: entry.record.steps.clone(),
            lines,
            cached_steps: entry.record.cached_steps.unwrap_or(0),
            total_steps: entry.record.total_steps.unwrap_or(0),
            last_activity_at: entry.last_activity_at,
        })
    }

    /// Snapshots live CLI builds with the last `tail` log lines each.
    pub fn snapshot_live_cli_builds(&self, tail: usize) -> Vec<(BuildRecord, Vec<String>, i64)> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
        self.live_cli_builds.lock().ok().map_or_default(|guard| {
            guard
                .values()
                .map(|entry| {
                    let mut rec = entry.record.clone();
                    if now >= rec.started_at {
                        rec.duration_ms = u64::try_from(now - rec.started_at).unwrap_or(0) * 1000;
                    }
                    let skip = entry.logs.len().saturating_sub(tail);
                    let recent = entry.logs.iter().skip(skip).cloned().collect();
                    (rec, recent, entry.last_activity_at)
                })
                .collect()
        })
    }

    /// Returns live steps and logs for a running CLI build.
    pub fn live_cli_build_details(&self, build_id: &str) -> Option<(Vec<BuildStep>, Vec<String>)> {
        self.live_cli_builds.lock().ok().and_then(|guard| {
            guard
                .get(build_id)
                .map(|entry| (entry.record.steps.clone(), Vec::from(entry.logs.clone())))
        })
    }

    /// Drops a live CLI build (`BuildKit` `DELETED`). Returns `true` if it was tracked.
    pub fn remove_live_cli_build(&self, build_id: &str) -> bool {
        self.live_cli_builds
            .lock()
            .is_ok_and(|mut guard| guard.remove(build_id).is_some())
    }

    /// Clears every live CLI build (stream lost / engine sleeping); returns how many were removed.
    pub fn clear_live_cli_builds(&self) -> usize {
        self.live_cli_builds.lock().map_or(0, |mut guard| {
            let count = guard.len();
            guard.clear();
            count
        })
    }

    /// Moves a CLI build from Active into the recent-completed cache read by History.
    pub fn complete_live_cli_build(
        &self,
        build_id: &str,
        completed: Option<BuildRecord>,
    ) -> Option<BuildRecord> {
        let live = self.live_cli_builds.lock().ok()?.remove(build_id)?;
        let done = merge_completed_cli_build(live, completed);
        let record = done.record.clone();
        if let Ok(mut recent) = self.recent_cli_builds.lock() {
            recent.retain(|r| r.record.id != record.id);
            recent.push_front(done);
            recent.truncate(MAX_RECENT_CLI_BUILDS);
        }
        self.mark_disk_usage_dirty();
        Some(record)
    }

    /// Steps + logs of a recently completed CLI build, if still cached.
    pub fn recent_cli_build_details(
        &self,
        build_id: &str,
    ) -> Option<(Vec<BuildStep>, Vec<String>)> {
        self.recent_cli_builds.lock().ok().and_then(|recent| {
            recent
                .iter()
                .find(|r| r.record.id == build_id)
                .map(|r| (r.record.steps.clone(), r.logs.clone()))
        })
    }

    /// Records of recently completed CLI builds (newest first).
    pub fn recent_cli_build_records(&self) -> Vec<BuildRecord> {
        self.recent_cli_builds
            .lock()
            .map_or_default(|recent| recent.iter().map(|r| r.record.clone()).collect())
    }

    /// Forgets recently completed CLI builds the user removed from History.
    pub fn forget_recent_cli_builds(&self, ids: &[String]) {
        if let Ok(mut recent) = self.recent_cli_builds.lock() {
            recent.retain(|r| !ids.contains(&r.record.id));
        }
    }

    pub fn begin_startup_connect(&self) {
        self.startup_in_progress.store(true, Ordering::Release);
    }

    pub fn finish_startup_connect(&self) {
        self.startup_in_progress.store(false, Ordering::Release);
        self.startup_notify.notify_waiters();
    }

    async fn wait_for_startup_if_in_progress(&self) {
        if !self.startup_in_progress.load(Ordering::Acquire) {
            return;
        }
        let notified = self.startup_notify.notified();
        if !self.startup_in_progress.load(Ordering::Acquire) {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_secs(15), notified).await;
    }

    /// Returns the active [`DockerClient`], waiting briefly if initial startup discovery is in progress.
    pub async fn get_docker_client(&self) -> KeelResult<DockerClient> {
        if let Some(existing) = self.docker_client.read().await.clone() {
            return Ok(existing);
        }

        self.wait_for_startup_if_in_progress().await;

        if let Some(existing) = self.docker_client.read().await.clone() {
            return Ok(existing);
        }

        self.reconnect_docker_client().await
    }

    /// Reconnects and verifies Docker Engine reachability via `_ping` across local candidate endpoints
    /// permitted by the active [`EngineMode`].
    pub async fn reconnect_docker_client(&self) -> KeelResult<DockerClient> {
        let (allow_alias, engine_mode) = {
            let cfg = self.config.read().await;
            (cfg.cli_shim_enabled, cfg.engine_mode)
        };
        if engine_mode == EngineMode::KeelIsolated {
            if let Some(active_distro) = active_wsl_bridge_distro() {
                if !active_distro.eq_ignore_ascii_case(KEEL_WSL_DISTRO) {
                    stop_named_pipe_bridge();
                    stop_wsl_docker_bridge();
                    self.wsl_supervisor.stop();
                }
            }
        }
        let cfg = DockerClientConfig::from_env()
            .with_engine_mode(engine_mode)
            .with_docker_engine_alias(allow_alias)
            .with_backoff(BackoffPolicy::new(2, 100, 500));

        match DockerClient::connect_and_ping(cfg).await {
            Ok(client) => {
                let mut guard = self.docker_client.write().await;
                *guard = Some(client.clone());
                Ok(client)
            }
            Err(err) => {
                let mut guard = self.docker_client.write().await;
                *guard = None;
                Err(err)
            }
        }
    }

    /// Returns a snapshot of the current cached [`EngineStatus`] without starting any daemon.
    pub async fn current_engine_status(&self) -> EngineStatus {
        let client_opt = self.docker_client.read().await.clone();
        if let Some(client) = client_opt {
            let online = client.ping_once().await.is_ok();
            client.to_engine_status(online, active_wsl_bridge_distro(), None)
        } else {
            let sleep_distro = self
                .sleep_distro
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .or_else(|| self.wsl_supervisor.active_distro());
            if is_named_pipe_waking() {
                EngineStatus::waking(sleep_distro)
            } else if is_named_pipe_sleeping() {
                EngineStatus::sleeping(sleep_distro)
            } else {
                EngineStatus::offline(
                    self.wsl_supervisor.active_distro(),
                    Some("Docker Engine is offline".to_string()),
                )
            }
        }
    }

    /// Probes already-live local endpoints permitted by [`EngineMode`] first; if offline, discovers a
    /// Docker-capable WSL2 distro (performing bounded 1-shot recovery if registered but unresponsive),
    /// starts the keepalive supervisor + `dockerd` + bridge, and verifies `_ping`.
    pub async fn start_and_connect(&self) -> KeelResult<EngineStatus> {
        if is_named_pipe_sleeping() {
            set_named_pipe_sleeping(false);
        } else if let Ok(client) = self.reconnect_docker_client().await {
            self.update_tray_lifecycle(EngineLifecycleState::Running);
            return Ok(client.to_engine_status(true, active_wsl_bridge_distro(), None));
        }

        self.discover_and_start_engine().await
    }

    /// Shared discovery + bounded 1-shot recovery path used by both launch startup (`lib.rs`)
    /// and explicit `start_and_connect()` requests.
    pub async fn discover_and_start_engine(&self) -> KeelResult<EngineStatus> {
        let engine_mode = self.config.read().await.engine_mode;
        let outcome = discover_docker_wsl_distro_outcome_for_mode(engine_mode).await;

        match outcome {
            DistroDiscoveryOutcome::Ready(distro_name) => {
                self.start_and_connect_with_distro(&distro_name).await
            }
            DistroDiscoveryOutcome::Unresponsive { distro, reason } => {
                self.recover_unresponsive_distro(&distro, &reason).await
            }
            DistroDiscoveryOutcome::MissingCapabilities { distro, caps } => {
                let mut missing = Vec::new();
                if !caps.has_dockerd {
                    missing.push("dockerd");
                }
                if !caps.has_socat {
                    missing.push("socat");
                }
                let detail = if missing.is_empty() {
                    "Required Docker relay binaries are missing".to_string()
                } else {
                    format!("Missing binaries inside '{distro}': {}", missing.join(", "))
                };
                Err(KeelError::with_detail(
                    "WSL_RELAY_UNAVAILABLE",
                    format!(
                        "WSL2 distro '{distro}' is provisioned but missing required Docker components"
                    ),
                    detail,
                ))
            }
            DistroDiscoveryOutcome::ListFailed(reason) => Err(KeelError::with_detail(
                "WSL_LIST_FAILED",
                "Could not list WSL2 distros, so Keel cannot tell whether keel-wsl is installed. Your engine data is untouched; try again in a moment.",
                reason,
            )),
            DistroDiscoveryOutcome::NotProvisioned => match engine_mode {
                EngineMode::KeelIsolated => Err(KeelError::new(
                    "KEEL_WSL_NOT_PROVISIONED",
                    "Isolated Alpine keel-wsl engine is not provisioned yet. Open Settings and run the Setup Wizard to provision keel-wsl.",
                )),
                EngineMode::Auto => {
                    if docker_desktop_exe_exists() {
                        Err(KeelError::new(
                            "DOCKER_ENGINE_OFFLINE",
                            "Docker Desktop is installed but not running, and no WSL2 distro with dockerd was found. Launch Docker Desktop or install Docker Engine inside a WSL2 distro.",
                        ))
                    } else {
                        Err(KeelError::new(
                            "DOCKER_ENGINE_OFFLINE",
                            "No Docker Engine found. Install Docker Engine inside a WSL2 distro (e.g. keel-wsl) or start Docker Desktop.",
                        ))
                    }
                }
            },
        }
    }

    async fn recover_unresponsive_distro(
        &self,
        distro: &str,
        initial_reason: &str,
    ) -> KeelResult<EngineStatus> {
        warn!(
            distro = %distro,
            reason = %initial_reason,
            "WSL2 distro exists but is unresponsive; running bounded 1-shot auto-recovery"
        );

        let gen_before = self.stop_generation();
        self.wsl_supervisor.stop();
        let _ = terminate_wsl_distro(distro).await;

        if self.stop_generation() != gen_before {
            return Err(KeelError::new(
                "KEEL_ENGINE_STOPPED",
                "Engine recovery cancelled because Keel engine was stopped",
            ));
        }

        match self.start_and_connect_with_distro(distro).await {
            Ok(status) => Ok(status),
            Err(retry_err) => {
                warn!(
                    distro = %distro,
                    initial_reason = %initial_reason,
                    retry_error = %retry_err,
                    "1-shot WSL2 auto-recovery failed"
                );
                Err(KeelError::with_detail(
                    "KEEL_WSL_UNRESPONSIVE",
                    format!(
                        "WSL2 distro '{distro}' exists but did not respond even after automatic recovery"
                    ),
                    format!("Initial probe: {initial_reason}; recovery attempt: {retry_err}"),
                ))
            }
        }
    }

    fn should_trigger_event_recovery(&self) -> bool {
        const EVENT_RECOVERY_DEBOUNCE: Duration = Duration::from_secs(30);
        if is_named_pipe_sleeping() || is_named_pipe_waking() {
            return false;
        }
        let Ok(mut guard) = self.last_event_recovery_at.lock() else {
            return false;
        };
        if let Some(last) = *guard {
            if last.elapsed() < EVENT_RECOVERY_DEBOUNCE {
                return false;
            }
        }
        *guard = Some(Instant::now());
        true
    }

    fn build_pipe_wake_callback(&self, distro: &str) -> Option<PipeWakeCallback> {
        let app = self.app_handle_cloned()?;
        let wake_distro = distro.to_string();
        Some(Arc::new(move || {
            let app = app.clone();
            let distro = wake_distro.clone();
            Box::pin(async move {
                let state = app.state::<AppState>();
                let gen_before = state.stop_generation();
                let engine_mode = state.config.read().await.engine_mode;

                crate::tray::update_tray_engine_state(&app, EngineLifecycleState::Waking);
                let waking_status = EngineStatus::waking(Some(distro.clone()));
                let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &waking_status);

                if let Err(err) = state.wsl_supervisor.start(&distro) {
                    let offline =
                        EngineStatus::offline(Some(distro.clone()), Some(err.to_string()));
                    crate::tray::update_tray_engine_state(&app, EngineLifecycleState::Stopped);
                    let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &offline);
                    return Err(err.message);
                }

                let ready = tokio::time::timeout(
                    WAKE_ENGINE_TIMEOUT,
                    ensure_wsl_dockerd_ready(&distro, engine_mode),
                )
                .await
                .unwrap_or_else(|_| {
                    Err(KeelError::new(
                        "WSL_WAKE_TIMEOUT",
                        format!(
                            "Docker Engine did not become ready within {}s",
                            WAKE_ENGINE_TIMEOUT.as_secs()
                        ),
                    ))
                });
                if let Err(err) = ready {
                    state.wsl_supervisor.stop();
                    let sleeping_back = EngineStatus::sleeping(Some(distro.clone()));
                    crate::tray::update_tray_engine_state(&app, EngineLifecycleState::Sleeping);
                    let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &sleeping_back);
                    return Err(err.message);
                }

                if state.stop_generation() != gen_before {
                    state.wsl_supervisor.stop_and_terminate(Some(&distro)).await;
                    return Err("Keel engine was stopped".to_string());
                }

                let app_post = app.clone();
                let distro_post = distro.clone();
                tauri::async_runtime::spawn(async move {
                    let post_state = app_post.state::<AppState>();
                    if let Ok(client) = DockerClient::connect_endpoint_and_ping(
                        DEFAULT_KEEL_PIPE,
                        BackoffPolicy::new(3, 100, 300),
                    )
                    .await
                    {
                        {
                            let mut guard = post_state.docker_client.write().await;
                            *guard = Some(client.clone());
                        }
                        post_state.mark_disk_usage_dirty();
                        post_state
                            .ensure_port_forwarder_running(client.clone(), distro_post.clone());
                        post_state.start_docker_event_bridge(app_post.clone());
                        let mut status = client.to_engine_status(
                            true,
                            Some(distro_post),
                            Some("Woken by docker CLI".to_string()),
                        );
                        status.woken_by_cli = true;
                        crate::tray::update_tray_engine_state(
                            &app_post,
                            EngineLifecycleState::Running,
                        );
                        let _ = app_post.emit(crate::commands::ENGINE_STATUS_EVENT, &status);

                        let configured_gb = post_state.config.read().await.wsl_memory_gb;
                        let active_alerts = post_state.telemetry.read().await.active_alerts;
                        let snapshot = crate::telemetry::sample_once(
                            Some(&client),
                            configured_gb,
                            active_alerts,
                        )
                        .await;
                        {
                            let mut guard = post_state.telemetry.write().await;
                            *guard = snapshot.clone();
                        }
                        if let Some(window) = app_post.get_webview_window("main") {
                            let _ = window.emit(crate::telemetry::TELEMETRY_EVENT_NAME, &snapshot);
                        }
                    }
                });

                Ok(())
            })
        }))
    }

    /// Starts the keepalive supervisor + `dockerd` inside a known WSL2 distro and connects via the
    /// ACL-protected Named Pipe (`\\.\pipe\keel_docker_engine`) on Windows without leaving an
    /// unauthenticated loopback HTTP bridge running (falling back to the HTTP bridge only if Named Pipe fails).
    pub async fn start_and_connect_with_distro(&self, distro: &str) -> KeelResult<EngineStatus> {
        let engine_mode = self.config.read().await.engine_mode;
        let spawned_keepalive = self.wsl_supervisor.start(distro)?;

        let relay_backend = match ensure_wsl_dockerd_ready(distro, engine_mode).await {
            Ok(backend) => backend,
            Err(err) => {
                if spawned_keepalive {
                    self.wsl_supervisor.stop();
                }
                return Err(err);
            }
        };

        // Ensure no stale unauthenticated loopback HTTP bridge remains open before Named Pipe connect.
        stop_wsl_docker_bridge();

        let client = if cfg!(windows) && relay_backend == RelayBackend::Socat {
            let wake_cb = self.build_pipe_wake_callback(distro);
            match ensure_named_pipe_bridge_with_wake(distro, engine_mode, wake_cb).await {
                Ok(pipe_endpoint) => {
                    set_named_pipe_sleeping(false);
                    match DockerClient::connect_endpoint_and_ping(
                        pipe_endpoint,
                        BackoffPolicy::new(3, 150, 500),
                    )
                    .await
                    {
                        Ok(c) => c,
                        Err(pipe_err) => {
                            warn!(
                                distro = %distro,
                                error = %pipe_err,
                                "Named Pipe _ping failed; falling back to loopback HTTP bridge"
                            );
                            stop_named_pipe_bridge();
                            self.connect_via_loopback_bridge(distro, engine_mode, spawned_keepalive)
                                .await?
                        }
                    }
                }
                Err(err) => {
                    warn!(
                        distro = %distro,
                        code = %err.code,
                        error = %err.message,
                        "Native Named Pipe bridge unavailable; falling back to loopback HTTP bridge"
                    );
                    self.connect_via_loopback_bridge(distro, engine_mode, spawned_keepalive)
                        .await?
                }
            }
        } else {
            self.connect_via_loopback_bridge(distro, engine_mode, spawned_keepalive)
                .await?
        };

        {
            let mut guard = self.docker_client.write().await;
            *guard = Some(client.clone());
        }
        if let Ok(mut guard) = self.sleep_distro.lock() {
            *guard = Some(distro.to_string());
        }
        if distro.eq_ignore_ascii_case(KEEL_WSL_DISTRO) {
            let sync_distro = distro.to_string();
            drop(tokio::task::spawn_blocking(move || {
                let runner = crate::wsl::SystemCommandRunner;
                if let Err(err) = crate::wsl::alpine_bootstrap::ensure_host_gateway_hosts_entry(
                    &runner,
                    &sync_distro,
                ) {
                    warn!(distro = %sync_distro, error = %err, "Non-fatal host.docker.internal sync skipped");
                }
            }));
        }
        self.ensure_port_forwarder_running(client.clone(), distro.to_string());
        self.update_tray_lifecycle(EngineLifecycleState::Running);

        Ok(client.to_engine_status(
            true,
            Some(distro.to_string()),
            Some(format!("Connected via WSL2 distro '{distro}'")),
        ))
    }

    async fn connect_via_loopback_bridge(
        &self,
        distro: &str,
        engine_mode: EngineMode,
        spawned_keepalive: bool,
    ) -> KeelResult<DockerClient> {
        let bridge_url = match ensure_wsl_docker_bridge_for_mode(distro, engine_mode).await {
            Ok(url) => url,
            Err(err) => {
                if spawned_keepalive {
                    self.wsl_supervisor.stop();
                }
                return Err(err);
            }
        };

        DockerClient::connect_endpoint_and_ping(bridge_url, BackoffPolicy::new(5, 200, 1_000))
            .await
            .map_err(|err| {
                stop_wsl_docker_bridge();
                if spawned_keepalive {
                    self.wsl_supervisor.stop();
                }
                KeelError::with_detail(
                    "DOCKER_ENGINE_OFFLINE",
                    format!("WSL2 bridge started in '{distro}', but Docker Engine _ping failed"),
                    err.detail.unwrap_or(err.message),
                )
            })
    }

    /// Puts the WSL2 VM to sleep while keeping the Windows Named Pipe open for wake-on-demand CLI calls.
    pub async fn sleep_engine(&self) -> EngineStatus {
        self.stop_docker_event_bridge();
        self.port_forwarder.stop_all().await;
        let active_distro = self.wsl_supervisor.active_distro();
        // Containers must exit cleanly before the VM disappears underneath them.
        let _ = self
            .shut_down_engine_workloads(active_distro.as_deref())
            .await;
        stop_wsl_docker_bridge();
        {
            let mut guard = self.docker_client.write().await;
            *guard = None;
        }
        let distro = active_distro
            .clone()
            .or_else(|| self.sleep_distro.lock().ok().and_then(|g| g.clone()));
        let fallback_distro = if self.config.read().await.engine_mode == EngineMode::KeelIsolated {
            Some(KEEL_WSL_DISTRO)
        } else {
            None
        };
        if let Some(ref d) = distro {
            if let Ok(mut guard) = self.sleep_distro.lock() {
                *guard = Some(d.clone());
            }
        }
        set_named_pipe_sleeping(true);
        if let Some(target_distro) = active_distro.as_deref() {
            touch_dockerd_stop_sentinel(target_distro).await;
        }
        self.wsl_supervisor
            .stop_and_terminate(fallback_distro)
            .await;

        if is_named_pipe_sleeping() {
            self.update_tray_lifecycle(EngineLifecycleState::Sleeping);
            EngineStatus::sleeping(distro.or_else(|| fallback_distro.map(str::to_string)))
        } else {
            self.update_tray_lifecycle(EngineLifecycleState::Stopped);
            EngineStatus::offline(None, Some("Docker Engine stopped".to_string()))
        }
    }

    /// Shuts the engine's containers down cleanly before its distro is terminated.
    ///
    /// Prefers letting `dockerd` stop everything itself: each container gets its own stop signal
    /// and grace period, and restart policies still apply on the next start. Falls back to
    /// stopping containers over the API when `dockerd` could not be asked directly.
    async fn shut_down_engine_workloads(&self, distro: Option<&str>) -> bool {
        if is_named_pipe_sleeping() || is_named_pipe_waking() {
            return true;
        }
        if let Some(distro) = distro {
            if stop_dockerd_gracefully(distro, DockerdStopIntent::Terminate).await {
                return true;
            }
        }
        let summary = self.gracefully_stop_running_containers().await;
        !summary.timed_out && summary.failed == 0
    }

    /// Restarts `dockerd` in the active distro, reconnects and resumes the containers that were
    /// running, reporting any failure.
    pub async fn restart_engine(&self) -> KeelResult<EngineStatus> {
        let distro = self.wsl_supervisor.active_distro();
        let Some(distro) = distro.filter(|_| !is_named_pipe_sleeping()) else {
            return self.start_and_connect().await;
        };
        self.stop_docker_event_bridge();
        self.port_forwarder.stop_all().await;
        let running_before = crate::wsl::running_container_ids(self).await;
        restart_dockerd(&distro).await?;
        let status = self.start_and_connect_with_distro(&distro).await?;
        crate::wsl::start_containers_again(self, &running_before).await;
        Ok(status)
    }

    /// Attempts a bounded parallel graceful stop of every container with a live process so
    /// database WAL/transactions can flush cleanly before `keel-wsl` is terminated.
    pub async fn gracefully_stop_running_containers(&self) -> GracefulStopSummary {
        if is_named_pipe_sleeping() || is_named_pipe_waking() {
            return GracefulStopSummary::default();
        }
        let client_opt = {
            let guard = self.docker_client.read().await;
            guard.clone()
        };
        let Some(client) = client_opt else {
            return GracefulStopSummary::default();
        };

        let started = Instant::now();
        let list_res = tokio::time::timeout(
            Duration::from_secs(1),
            crate::docker::list_containers(&client, false),
        )
        .await;
        let running_ids: Vec<String> = match list_res {
            Ok(Ok(containers)) => containers.into_iter().map(|c| c.id).collect(),
            Ok(Err(err)) => {
                debug!(error = %err, "Skipping graceful container stop: list_containers failed");
                return GracefulStopSummary::default();
            }
            Err(_) => {
                debug!("Skipping graceful container stop: list_containers timed out");
                return GracefulStopSummary::default();
            }
        };

        if running_ids.is_empty() {
            return GracefulStopSummary::default();
        }

        let remaining = GRACEFUL_SHUTDOWN_TOTAL_TIMEOUT.saturating_sub(started.elapsed());
        let summary = stop_containers_bounded(running_ids, remaining, |id| {
            let c = client.clone();
            async move {
                crate::docker::stop_container(&c, &id, Some(GRACEFUL_CONTAINER_STOP_SECS)).await
            }
        })
        .await;

        if summary.timed_out {
            warn!(
                attempted = summary.attempted,
                stopped = summary.stopped,
                failed = summary.failed,
                "Graceful container stop hit total timeout; proceeding with shutdown"
            );
        } else {
            debug!(
                attempted = summary.attempted,
                stopped = summary.stopped,
                failed = summary.failed,
                "Completed graceful container stop before engine termination"
            );
        }

        summary
    }

    /// Stops the active WSL2 bridge, cancels the keepalive supervisor, terminates the active WSL2 distro,
    /// closes the Named Pipe bridge, and clears the cached Docker client.
    pub async fn stop_engine(&self) -> EngineStatus {
        self.stop_generation.fetch_add(1, Ordering::AcqRel);
        self.stop_docker_event_bridge();
        self.port_forwarder.stop_all().await;
        abort_named_pipe_wake();
        let _ = self
            .shut_down_engine_workloads(self.wsl_supervisor.active_distro().as_deref())
            .await;
        stop_named_pipe_bridge();
        stop_wsl_docker_bridge();
        {
            let mut guard = self.docker_client.write().await;
            *guard = None;
        }
        if let Ok(mut guard) = self.sleep_distro.lock() {
            *guard = None;
        }
        let fallback_distro = if self.config.read().await.engine_mode == EngineMode::KeelIsolated {
            Some(KEEL_WSL_DISTRO)
        } else {
            None
        };
        if let Some(target_distro) = self.wsl_supervisor.active_distro() {
            touch_dockerd_stop_sentinel(&target_distro).await;
        }
        self.wsl_supervisor
            .stop_and_terminate(fallback_distro)
            .await;

        self.update_tray_lifecycle(EngineLifecycleState::Stopped);
        EngineStatus::offline(None, Some("Docker Engine stopped".to_string()))
    }

    /// Starts the event-driven host-side container port forwarder when the engine is awake.
    pub fn ensure_port_forwarder_running(&self, client: DockerClient, distro: String) {
        if is_named_pipe_sleeping() || is_named_pipe_waking() {
            return;
        }
        let rx = self.docker_events.subscribe();
        self.port_forwarder.start(client, distro, rx);
    }

    /// Keeps the engine-owned `/events` watcher and port forwarder alive and, when the `"main"`
    /// window exists, forwards normalized `DockerDeltaEvent`s to it.
    pub fn start_docker_event_bridge(&self, app: AppHandle) {
        let Ok(client) = self.docker_client.try_read().map(|guard| guard.clone()) else {
            // Someone is swapping the client right now: wait for it instead of silently skipping.
            tauri::async_runtime::spawn(async move {
                let state = app.state::<AppState>();
                let client = state.docker_client.read().await.clone();
                state.attach_docker_event_bridge(&app, client);
            });
            return;
        };
        self.attach_docker_event_bridge(&app, client);
    }

    fn attach_docker_event_bridge(&self, app: &AppHandle, client: Option<DockerClient>) {
        let Some(client) = client else {
            debug!("Docker client unavailable; skipping Docker event watcher startup");
            return;
        };
        if self.is_quitting() || is_named_pipe_sleeping() {
            return;
        }

        if let Some(distro) = active_wsl_bridge_distro()
            .or_else(|| self.wsl_supervisor.active_distro())
            .or_else(|| self.sleep_distro.lock().ok().and_then(|g| g.clone()))
        {
            self.ensure_port_forwarder_running(client.clone(), distro);
        }

        self.ensure_engine_event_watcher(app, &client);

        if app.get_webview_window("main").is_some() {
            self.start_ui_event_bridge(app.clone(), client.active_pipe().to_string());
        }
    }

    /// Starts the `/events` watcher + offline recovery unless one is already alive for the same
    /// endpoint. Owned by the engine: it keeps running while Keel sits in the tray.
    fn ensure_engine_event_watcher(&self, app: &AppHandle, client: &DockerClient) {
        let Ok(mut guard) = self.event_watcher.lock() else {
            return;
        };
        let endpoint = client.active_pipe();
        if guard
            .as_ref()
            .is_some_and(|w| w.endpoint == endpoint && w.handle.is_alive())
        {
            return;
        }
        if let Some(prev) = guard.take() {
            prev.handle.signal_stop();
        }

        let offline_app = app.clone();
        let offline_hook: OfflineCallback = Arc::new(move |failures, reason| {
            let app = offline_app.clone();
            Box::pin(async move {
                if is_named_pipe_sleeping() || is_named_pipe_waking() {
                    return;
                }
                let state = app.state::<AppState>();
                let gen_before = state.stop_generation();
                let distro = state
                    .wsl_supervisor
                    .active_distro()
                    .or_else(active_wsl_bridge_distro);
                let offline_status = EngineStatus::offline(
                    distro,
                    Some(format!(
                        "Docker events stream failed {failures} times: {reason}"
                    )),
                );
                crate::tray::update_tray_engine_state(&app, EngineLifecycleState::Stopped);
                let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &offline_status);

                if !state.should_trigger_event_recovery() {
                    return;
                }
                if state
                    .recovery_in_progress
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return;
                }

                let recovered = if is_named_pipe_sleeping()
                    || is_named_pipe_waking()
                    || state.stop_generation() != gen_before
                {
                    None
                } else {
                    match state.discover_and_start_engine().await {
                        Ok(status) => Some(status),
                        Err(err) => {
                            warn!(error = %err, "Debounced event-watcher recovery failed");
                            None
                        }
                    }
                };

                state.recovery_in_progress.store(false, Ordering::Release);
                if let Some(status) = recovered {
                    let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &status);
                    if status.connected {
                        state.start_docker_event_bridge(app.clone());
                    }
                }
            })
        });
        let handle = spawn_event_watcher_with_offline_hook(
            client.clone(),
            self.docker_events.clone(),
            BackoffPolicy::new(5, 500, 5_000),
            DEFAULT_OFFLINE_FAILURE_THRESHOLD,
            Some(offline_hook),
        );
        *guard = Some(EngineEventWatcher {
            endpoint: endpoint.to_string(),
            handle,
        });
    }

    /// Forwards delta events and live CLI builds to the `"main"` window until it closes.
    fn start_ui_event_bridge(&self, app: AppHandle, watcher_pipe: String) {
        // Disk usage may have changed while no window was listening.
        self.mark_disk_usage_dirty();
        let watcher_app = app.clone();

        let token = CancellationToken::new();
        let child_token = token.clone();
        let mut rx = self.docker_events.subscribe();

        tauri::async_runtime::spawn(async move {
            loop {
                tokio::select! {
                    () = child_token.cancelled() => {
                        debug!("Docker event bridge stopped via CancellationToken");
                        break;
                    }
                    msg = rx.recv() => {
                        match msg {
                            Ok(delta) => {
                                if crate::telemetry::is_disk_mutating_docker_event(&delta) {
                                    app.state::<AppState>().mark_disk_usage_dirty();
                                }
                                if let Some(window) = app.get_webview_window("main") {
                                    if let Err(err) = window.emit(DOCKER_DELTA_EVENT_NAME, &delta) {
                                        warn!(error = %err, "Failed to emit DockerDeltaEvent to main window");
                                    }
                                } else {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                debug!(skipped, "DockerDeltaEvent receiver lagged");
                                app.state::<AppState>().mark_disk_usage_dirty();
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                break;
                            }
                        }
                    }
                }
            }
        });

        if let Ok(mut guard) = self.event_bridge_token.lock() {
            if let Some(prev) = guard.replace(token) {
                prev.cancel();
            }
        }

        // TKT-KEEL-86: live CLI builds share the event bridge lifecycle, so sleep/stop/
        // Destroy-on-Close tear the gRPC stream down before the Named Pipe is marked sleeping.
        let watcher_token = CancellationToken::new();
        let generation = self
            .buildkit_watcher_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        spawn_buildkit_history_watcher(
            watcher_app,
            watcher_pipe,
            generation,
            watcher_token.clone(),
        );
        if let Ok(mut guard) = self.buildkit_watcher_token.lock() {
            if let Some(prev) = guard.replace(watcher_token) {
                prev.cancel();
            }
        }
    }

    /// Stops only the window-bound event forwarding; the engine watcher keeps running.
    fn stop_ui_event_bridge(&self) {
        if let Ok(mut guard) = self.buildkit_watcher_token.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
        }
        if let Ok(mut guard) = self.event_bridge_token.lock() {
            if let Some(prev) = guard.take() {
                prev.cancel();
            }
        }
    }

    /// Stops the UI forwarding and the engine-owned `/events` watcher (sleep, stop, restart, quit).
    pub fn stop_docker_event_bridge(&self) {
        self.stop_ui_event_bridge();
        if let Ok(mut guard) = self.event_watcher.lock() {
            if let Some(prev) = guard.take() {
                prev.handle.signal_stop();
            }
        }
    }

    /// Suspends all window-bound background polling and UI event channels (used on Destroy-on-Close).
    pub fn stop_background_ui_tasks(&self) {
        self.telemetry_controller.stop();
        self.stop_ui_event_bridge();
        self.logs_exec.stop_all();
        self.push_cancellations.cancel_all();
    }

    /// Cleanly cancels all background tasks, tunnels, bridges, and WSL keepalive on application exit.
    pub fn shutdown_all_background_services(&self) {
        self.stop_background_ui_tasks();
        self.stop_docker_event_bridge();
        if let Ok(guard) = self.live_ui_builds.lock() {
            for entry in guard.values() {
                entry.cancel.cancel();
            }
        }
        self.idle_sleep_monitor.stop();
        self.import_cancellations.cancel_all();
        self.databases.import_cancels.cancel_all();
        self.databases.sql_sessions.cancel_all();
        self.databases.stop_all_tunnels();
        self.port_forwarder.stop_all_sync();
        self.wsl_supervisor.stop();
        stop_named_pipe_bridge();
        stop_wsl_docker_bridge();
    }

    /// Performs bounded graceful container shutdown before terminating `keel-wsl` and cleaning up
    /// all background services on explicit application quit.
    pub async fn shutdown_all_background_services_graceful(&self) {
        self.stop_generation.fetch_add(1, Ordering::AcqRel);
        self.stop_background_ui_tasks();
        self.stop_docker_event_bridge();
        self.port_forwarder.stop_all().await;
        self.idle_sleep_monitor.stop();
        abort_named_pipe_wake();

        let active_distro = self.wsl_supervisor.active_distro();
        let engine_mode = {
            let guard = self.config.read().await;
            guard.engine_mode
        };

        if active_distro.is_some()
            || active_wsl_bridge_distro().is_some()
            || engine_mode == EngineMode::KeelIsolated
        {
            // Only `keel-wsl` is terminated on quit; in other distros `dockerd` itself stays up.
            let owned_distro = active_distro
                .as_deref()
                .filter(|d| d.eq_ignore_ascii_case(KEEL_WSL_DISTRO));
            let _ = self.shut_down_engine_workloads(owned_distro).await;
        }

        {
            let mut guard = self.docker_client.write().await;
            *guard = None;
        }

        if let Some(ref target_distro) = active_distro {
            touch_dockerd_stop_sentinel(target_distro).await;
            if target_distro.eq_ignore_ascii_case(KEEL_WSL_DISTRO) {
                self.wsl_supervisor.stop_and_terminate(None).await;
            } else {
                self.wsl_supervisor.stop();
            }
        }

        self.shutdown_all_background_services();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn app_state_initializes_defaults_cleanly() {
        let unique = format!("keel_state_test_{}", std::process::id());
        let dir = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&dir);
        let state = AppState::new(dir.to_string_lossy().to_string());
        let config = state.config.read().await;
        assert!(config.minimize_to_tray);
        assert!(!config.launch_at_login);
        assert!(state.should_minimize_to_tray());
        assert!(!state.is_quitting());
    }

    #[tokio::test]
    async fn startup_gate_waits_until_finished_then_resolves() {
        let dir = std::env::temp_dir().join(format!("keel_startup_gate_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = std::sync::Arc::new(AppState::new(dir.to_string_lossy().to_string()));
        state.begin_startup_connect();

        let waiter_state = state.clone();
        let waiter = tokio::spawn(async move {
            waiter_state.wait_for_startup_if_in_progress().await;
            true
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());

        state.finish_startup_connect();
        let completed = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("waiter should complete immediately after finish_startup_connect")
            .expect("join ok");
        assert!(completed);
    }

    #[test]
    fn active_build_guard_tracks_and_decrements_on_drop() {
        let dir = std::env::temp_dir().join(format!("keel_build_guard_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = AppState::new(dir.to_string_lossy().to_string());
        assert_eq!(state.active_builds_count(), 0);

        {
            let _g1 = state.begin_build();
            assert_eq!(state.active_builds_count(), 1);
            let _g2 = state.begin_build();
            assert_eq!(state.active_builds_count(), 2);
        }

        assert_eq!(state.active_builds_count(), 0);
    }

    fn cli_record(id: &str, tag: &str, started_at: i64) -> BuildRecord {
        BuildRecord {
            id: id.to_string(),
            tag: tag.to_string(),
            context_path: "CLI BuildKit session".to_string(),
            dockerfile: "Dockerfile".to_string(),
            status: BuildStatus::Running,
            started_at,
            duration_ms: 0,
            steps: Vec::new(),
            error_message: None,
            source: Some("cli".to_string()),
            cached_steps: None,
            total_steps: None,
        }
    }

    fn step(index: u32, status: BuildStatus) -> BuildStep {
        BuildStep {
            index,
            command: format!("[{index}/2] RUN echo step{index}"),
            cached: false,
            duration_ms: 0,
            status,
        }
    }

    #[test]
    fn parallel_cli_builds_keep_independent_1000_line_rings() {
        let dir = std::env::temp_dir().join(format!("keel_cli_parallel_{}", std::process::id()));
        let state = AppState::new(dir.to_string_lossy().to_string());
        assert!(state.register_live_cli_build(cli_record("bk-api", "api:dev", 1_800_000_000)));
        assert!(state.register_live_cli_build(cli_record("bk-web", "web:dev", 1_800_000_001)));
        assert!(!state.register_live_cli_build(cli_record("bk-api", "api:dev", 1_800_000_000)));
        assert_eq!(state.active_build_total(), 2);

        let api_lines: Vec<String> = (0..1_200).map(|i| format!("api-{i}")).collect();
        let evt = state
            .apply_live_cli_progress(
                "bk-api",
                vec![step(1, BuildStatus::Running)],
                api_lines,
                1_800_000_010,
            )
            .expect("api tracked");
        assert_eq!(evt.total_steps, 1);
        state.apply_live_cli_progress(
            "bk-web",
            Vec::new(),
            vec!["web-0".to_string()],
            1_800_000_011,
        );

        let (_, api_logs) = state.live_cli_build_details("bk-api").expect("api live");
        let (_, web_logs) = state.live_cli_build_details("bk-web").expect("web live");
        assert_eq!(api_logs.len(), MAX_BUILD_LOG_LINES);
        assert_eq!(api_logs.first().map(String::as_str), Some("api-200"));
        assert_eq!(web_logs, vec!["web-0".to_string()]);
        assert!(state
            .apply_live_cli_progress("missing", Vec::new(), Vec::new(), 0)
            .is_none());

        assert_eq!(state.clear_live_cli_builds(), 2);
        assert_eq!(state.active_build_total(), 0);
    }

    #[test]
    fn cli_twin_of_running_ui_build_is_not_registered_twice() {
        let dir = std::env::temp_dir().join(format!("keel_cli_dedup_{}", std::process::id()));
        let state = AppState::new(dir.to_string_lossy().to_string());
        let mut ui = cli_record("ui-uuid", "app:latest", 1_800_000_000);
        ui.source = Some("ui".to_string());
        state.register_live_ui_build(ui, CancellationToken::new());

        assert!(!state.register_live_cli_build(cli_record("bk-twin", "app:latest", 1_800_000_003)));
        assert!(state.register_live_cli_build(cli_record("bk-other", "app:latest", 1_800_000_060)));
        assert_eq!(state.active_build_total(), 2);
    }

    #[test]
    fn completed_cli_build_moves_to_recent_cache_with_steps_and_logs() {
        let dir = std::env::temp_dir().join(format!("keel_cli_complete_{}", std::process::id()));
        let state = AppState::new(dir.to_string_lossy().to_string());
        assert!(state.register_live_cli_build(cli_record("bk-1", "web:dev", 1_800_000_000)));
        state.apply_live_cli_progress(
            "bk-1",
            vec![
                step(1, BuildStatus::Succeeded),
                step(2, BuildStatus::Succeeded),
            ],
            vec!["step1".to_string(), "step2".to_string()],
            1_800_000_006,
        );

        let mut final_record = cli_record("bk-1", "web:dev", 1_800_000_000);
        final_record.status = BuildStatus::Succeeded;
        final_record.duration_ms = 7_000;
        final_record.total_steps = Some(2);
        final_record.cached_steps = Some(0);
        let done = state
            .complete_live_cli_build("bk-1", Some(final_record))
            .expect("completes");
        assert_eq!(done.status, BuildStatus::Succeeded);
        assert_eq!(done.duration_ms, 7_000);
        assert_eq!(done.steps.len(), 2);
        assert!(state.live_cli_build_details("bk-1").is_none());
        assert!(
            state.complete_live_cli_build("bk-1", None).is_none(),
            "no double completion"
        );

        let (steps, logs) = state
            .recent_cli_build_details("bk-1")
            .expect("recent cached");
        assert_eq!(steps.len(), 2);
        assert_eq!(logs, vec!["step1".to_string(), "step2".to_string()]);
        assert_eq!(state.recent_cli_build_records().len(), 1);

        state.forget_recent_cli_builds(&["bk-1".to_string()]);
        assert!(state.recent_cli_build_details("bk-1").is_none());
    }

    #[test]
    fn stream_loss_without_complete_record_never_stays_running() {
        let live = LiveCliBuildState {
            record: cli_record("bk-lost", "x:y", 10),
            logs: VecDeque::from(vec!["a".to_string()]),
            last_activity_at: 10,
        };
        let done = merge_completed_cli_build(live, None);
        assert_eq!(done.record.status, BuildStatus::Cancelled);
        assert_eq!(done.logs, vec!["a".to_string()]);
    }

    #[test]
    fn recent_cli_cache_is_bounded() {
        let dir = std::env::temp_dir().join(format!("keel_cli_recent_{}", std::process::id()));
        let state = AppState::new(dir.to_string_lossy().to_string());
        for i in 0..(MAX_RECENT_CLI_BUILDS + 5) {
            let id = format!("bk-{i}");
            assert!(state.register_live_cli_build(cli_record(
                &id,
                &format!("t{i}:x"),
                1_800_000_000 + i as i64 * 100
            )));
            state.complete_live_cli_build(&id, None);
        }
        assert_eq!(
            state.recent_cli_build_records().len(),
            MAX_RECENT_CLI_BUILDS
        );
    }

    #[test]
    fn only_latest_buildkit_watcher_generation_is_current() {
        let dir = std::env::temp_dir().join(format!("keel_cli_gen_{}", std::process::id()));
        let state = AppState::new(dir.to_string_lossy().to_string());
        assert!(state.is_current_buildkit_watcher(0));
        state
            .buildkit_watcher_generation
            .fetch_add(1, Ordering::AcqRel);
        assert!(!state.is_current_buildkit_watcher(0));
        assert!(state.is_current_buildkit_watcher(1));
    }

    #[test]
    fn stream_connected_flag_swaps() {
        let dir = std::env::temp_dir().join(format!("keel_cli_flag_{}", std::process::id()));
        let state = AppState::new(dir.to_string_lossy().to_string());
        assert!(!state.is_buildkit_stream_connected());
        assert!(!state.set_buildkit_stream_connected(true));
        assert!(state.is_buildkit_stream_connected());
        assert!(state.set_buildkit_stream_connected(false));
    }

    #[test]
    fn live_ui_build_bounds_log_ring_to_1000_lines_and_cancels() {
        let dir = std::env::temp_dir().join(format!("keel_live_build_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = AppState::new(dir.to_string_lossy().to_string());

        let token = CancellationToken::new();
        let rec = BuildRecord {
            id: "ui-bld-1".to_string(),
            tag: "demo:dev".to_string(),
            context_path: ".".to_string(),
            dockerfile: "Dockerfile".to_string(),
            status: BuildStatus::Running,
            started_at: 1_700_000_000,
            duration_ms: 0,
            steps: Vec::new(),
            error_message: None,
            source: Some("ui".to_string()),
            cached_steps: Some(0),
            total_steps: Some(0),
        };
        state.register_live_ui_build(rec, token.clone());

        for i in 0..1_050 {
            state.push_live_ui_build_event(&BuildProgressEvent {
                build_id: "ui-bld-1".to_string(),
                line: format!("line-{i}"),
                step: None,
                status: BuildStatus::Running,
            });
        }

        let (_, logs) = state
            .live_ui_build_details("ui-bld-1")
            .expect("live build present");
        assert_eq!(logs.len(), MAX_BUILD_LOG_LINES);
        assert_eq!(logs.first().map(String::as_str), Some("line-50"));
        assert_eq!(logs.last().map(String::as_str), Some("line-1049"));

        assert!(state.cancel_live_ui_build("ui-bld-1"));
        assert!(token.is_cancelled());
        assert!(!state.cancel_live_ui_build("missing-build"));

        state.finish_live_ui_build("ui-bld-1");
        assert!(state.live_ui_build_details("ui-bld-1").is_none());
    }

    #[test]
    fn disk_usage_dirty_flag_marks_and_clears_atomically() {
        let dir = std::env::temp_dir().join(format!("keel_disk_dirty_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = AppState::new(dir.to_string_lossy().to_string());

        assert!(!state.take_disk_usage_dirty());
        state.mark_disk_usage_dirty();
        assert!(state.take_disk_usage_dirty());
        assert!(!state.take_disk_usage_dirty());
    }

    #[tokio::test]
    async fn stop_containers_bounded_runs_in_parallel_and_counts_outcomes() {
        let ids = vec![
            "c1".to_string(),
            "c2".to_string(),
            "c3".to_string(),
            "c4".to_string(),
        ];
        let started = Instant::now();
        let summary = stop_containers_bounded(ids, Duration::from_secs(2), |id| async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            if id == "c3" {
                Err(KeelError::new("STOP_FAIL", "simulated failure"))
            } else {
                Ok(())
            }
        })
        .await;

        assert!(
            started.elapsed() < Duration::from_millis(250),
            "expected parallel execution, took {:?}",
            started.elapsed()
        );
        assert_eq!(
            summary,
            GracefulStopSummary {
                attempted: 4,
                stopped: 3,
                failed: 1,
                timed_out: false,
            }
        );
    }

    #[tokio::test]
    async fn stop_containers_bounded_enforces_deadline_when_container_hangs() {
        let ids = vec!["fast".to_string(), "hanging".to_string()];
        let started = Instant::now();
        let summary = stop_containers_bounded(ids, Duration::from_millis(120), |id| async move {
            if id == "fast" {
                tokio::time::sleep(Duration::from_millis(10)).await;
                Ok(())
            } else {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Ok(())
            }
        })
        .await;

        assert!(
            started.elapsed() < Duration::from_millis(400),
            "expected bounded timeout, took {:?}",
            started.elapsed()
        );
        assert_eq!(summary.attempted, 2);
        assert_eq!(summary.stopped, 1);
        assert!(summary.timed_out);
    }

    #[test]
    fn begin_quitting_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("keel_quit_flag_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = AppState::new(dir.to_string_lossy().to_string());

        assert!(!state.is_quitting());
        assert!(state.begin_quitting());
        assert!(state.is_quitting());
        assert!(!state.begin_quitting());
    }
}
