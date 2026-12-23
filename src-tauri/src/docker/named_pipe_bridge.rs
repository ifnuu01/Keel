use crate::contracts::{EngineMode, KeelError, KeelResult};
use crate::docker::client::DEFAULT_KEEL_PIPE;
use crate::docker::mtls_relay::{
    dial_or_recover_mtls, proxy_bidirectional, proxy_http_stdio_fallback, DockerMtlsRelayManager,
};
use crate::docker::wsl_bridge::{build_relay_command_args, RelayBackend, WSL_DOCKER_SOCKET_PATH};
use crate::state::KEEL_WSL_DISTRO;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{watch, Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Native Windows Named Pipe path served by Keel (`\\.\pipe\keel_docker_engine`).
pub const KEEL_NAMED_PIPE_WIN: &str = r"\\.\pipe\keel_docker_engine";

/// Maximum concurrent client connections allowed on the Named Pipe bridge.
pub const MAX_CONCURRENT_PIPE_CONNECTIONS: usize = 64;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
const WIN32_ERROR_ACCESS_DENIED: i32 = 5;

#[cfg(windows)]
const WIN32_ERROR_PIPE_BUSY: i32 = 231;

/// Upper bound for a full wake (`WAKE_ENGINE_TIMEOUT` inside the callback plus relay startup).
const WAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// Upper bound for `dockerd` becoming ready during a wake. Must stay above the sum of the
/// capability probe, `dockerd` start and socket wait budgets, and below [`WAKE_TIMEOUT`] so the
/// wake callback always gets to clean up after itself.
pub const WAKE_ENGINE_TIMEOUT: Duration = Duration::from_secs(45);

/// Backoff bounds while re-creating a pipe instance after a transient OS failure.
#[cfg(windows)]
const PIPE_RECREATE_INITIAL_BACKOFF: Duration = Duration::from_millis(100);
#[cfg(windows)]
const PIPE_RECREATE_MAX_BACKOFF: Duration = Duration::from_secs(2);

/// Async callback invoked by the Named Pipe bridge when a CLI request arrives while sleeping.
pub type PipeWakeCallback =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

struct ActiveWakeSlot {
    rx: watch::Receiver<Option<Result<(), String>>>,
    tx: watch::Sender<Option<Result<(), String>>>,
}

/// Coordinates wake-on-demand state and coalesces concurrent CLI wakes into a single VM start.
pub struct WakeCoordinator {
    sleeping: AtomicBool,
    waking: AtomicBool,
    slot: StdMutex<Option<ActiveWakeSlot>>,
}

impl std::fmt::Debug for WakeCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeCoordinator")
            .field("sleeping", &self.sleeping.load(Ordering::Acquire))
            .field("waking", &self.waking.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl Default for WakeCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl WakeCoordinator {
    pub fn new() -> Self {
        Self {
            sleeping: AtomicBool::new(false),
            waking: AtomicBool::new(false),
            slot: StdMutex::new(None),
        }
    }

    pub fn is_sleeping(&self) -> bool {
        self.sleeping.load(Ordering::Acquire)
    }

    pub fn set_sleeping(&self, sleeping: bool) {
        self.sleeping.store(sleeping, Ordering::Release);
    }

    pub fn is_waking(&self) -> bool {
        self.waking.load(Ordering::Acquire)
    }

    /// Ensures the engine is awake, coalescing concurrent callers onto a single `wake_fn`.
    /// Returns `Ok(true)` if a wake was performed/joined, or `Ok(false)` if already awake.
    pub async fn ensure_awake<F, Fut>(&self, wake_fn: F) -> Result<bool, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(), String>>,
    {
        enum Role {
            Leader(watch::Sender<Option<Result<(), String>>>),
            Follower(watch::Receiver<Option<Result<(), String>>>),
        }

        if !self.is_sleeping() && !self.is_waking() {
            return Ok(false);
        }

        let role = {
            let mut guard = self
                .slot
                .lock()
                .map_err(|_| "Wake coordinator mutex poisoned".to_string())?;
            if let Some(existing) = guard.as_ref() {
                Role::Follower(existing.rx.clone())
            } else if !self.is_sleeping() && !self.is_waking() {
                return Ok(false);
            } else {
                let (tx, rx) = watch::channel(None);
                *guard = Some(ActiveWakeSlot { rx, tx: tx.clone() });
                self.waking.store(true, Ordering::Release);
                Role::Leader(tx)
            }
        };

        match role {
            Role::Follower(mut rx) => loop {
                if let Some(res) = rx.borrow_and_update().clone() {
                    return res.map(|()| true);
                }
                if rx.changed().await.is_err() {
                    return Err("Keel engine wake was aborted".to_string());
                }
            },
            Role::Leader(tx) => {
                let res = wake_fn().await;
                let still_active = {
                    let mut guard = self
                        .slot
                        .lock()
                        .map_err(|_| "Wake coordinator mutex poisoned".to_string())?;
                    let active = guard.as_ref().is_some_and(|s| s.tx.same_channel(&tx));
                    if active {
                        *guard = None;
                        self.waking.store(false, Ordering::Release);
                        if res.is_ok() {
                            self.sleeping.store(false, Ordering::Release);
                        }
                    }
                    active
                };
                if still_active {
                    let _ = tx.send(Some(res.clone()));
                    res.map(|()| true)
                } else {
                    Err("Keel engine was stopped".to_string())
                }
            }
        }
    }

    /// Aborts any in-flight wake cleanly when an explicit user Stop wins.
    pub fn abort_for_stop(&self) {
        self.sleeping.store(false, Ordering::Release);
        self.waking.store(false, Ordering::Release);
        if let Ok(mut guard) = self.slot.lock() {
            if let Some(active) = guard.take() {
                let _ = active
                    .tx
                    .send(Some(Err("Keel engine was stopped".to_string())));
            }
        }
    }
}

/// Formats a clean Docker-compatible HTTP 503 JSON response when Named Pipe wake fails.
pub fn format_http_503_json(reason: &str) -> String {
    let body = serde_json::json!({
        "message": format!("Keel engine could not start: {reason}")
    })
    .to_string();
    format!(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

/// Configuration for [`NamedPipeBridgeHandle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedPipeBridgeConfig {
    pub pipe_name: String,
    pub max_connections: usize,
    pub distro: String,
}

impl NamedPipeBridgeConfig {
    pub fn for_distro(distro: impl Into<String>) -> Self {
        Self {
            pipe_name: KEEL_NAMED_PIPE_WIN.to_string(),
            max_connections: MAX_CONCURRENT_PIPE_CONNECTIONS,
            distro: distro.into(),
        }
    }
}

/// Handle controlling a running Windows Named Pipe bridge instance.
#[derive(Debug)]
pub struct NamedPipeBridgeHandle {
    distro: String,
    pipe_name: String,
    cancel: CancellationToken,
    active_connections: Arc<AtomicUsize>,
    external_connections: Arc<AtomicUsize>,
    wake: Arc<WakeCoordinator>,
    relay: Arc<DockerMtlsRelayManager>,
}

impl NamedPipeBridgeHandle {
    pub fn distro(&self) -> &str {
        &self.distro
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn active_connections(&self) -> usize {
        self.active_connections.load(Ordering::Acquire)
    }

    /// Connections opened by processes other than Keel itself (docker CLI, IDEs, compose...).
    pub fn external_connections(&self) -> usize {
        self.external_connections.load(Ordering::Acquire)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn wake_coordinator(&self) -> &Arc<WakeCoordinator> {
        &self.wake
    }

    pub fn stop(&self) {
        self.wake.abort_for_stop();
        self.relay.stop();
        self.cancel.cancel();
    }
}

static PIPE_SETUP_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
static ACTIVE_PIPE_BRIDGE: OnceLock<StdMutex<Option<NamedPipeBridgeHandle>>> = OnceLock::new();

fn pipe_setup_lock() -> &'static AsyncMutex<()> {
    PIPE_SETUP_LOCK.get_or_init(|| AsyncMutex::new(()))
}

fn active_pipe_slot() -> &'static StdMutex<Option<NamedPipeBridgeHandle>> {
    ACTIVE_PIPE_BRIDGE.get_or_init(|| StdMutex::new(None))
}

/// Validates that a Windows Named Pipe name starts with `\\.\pipe\` and has no control characters.
pub fn validate_pipe_name(pipe_name: &str) -> KeelResult<&str> {
    let trimmed = pipe_name.trim();
    if !trimmed.starts_with(r"\\.\pipe\") || trimmed.len() <= r"\\.\pipe\".len() {
        return Err(KeelError::new(
            "NAMED_PIPE_INVALID",
            format!("Invalid Windows Named Pipe path: '{pipe_name}'"),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(KeelError::new(
            "NAMED_PIPE_INVALID",
            "Windows Named Pipe path contains control characters",
        ));
    }
    Ok(trimmed)
}

/// Maps an OS error from `ServerOptions::create` into a structured, non-panicking [`KeelError`].
pub fn map_pipe_create_error(pipe_name: &str, err: &std::io::Error) -> KeelError {
    #[cfg(windows)]
    if let Some(code) = err.raw_os_error() {
        if code == WIN32_ERROR_ACCESS_DENIED {
            return KeelError::with_detail(
                "NAMED_PIPE_ACCESS_DENIED",
                format!(
                    "Named pipe '{pipe_name}' is already owned by another process or access was denied"
                ),
                err.to_string(),
            );
        }
        if code == WIN32_ERROR_PIPE_BUSY {
            return KeelError::with_detail(
                "NAMED_PIPE_BUSY",
                format!("Named pipe '{pipe_name}' is currently busy"),
                err.to_string(),
            );
        }
    }

    KeelError::with_detail(
        "NAMED_PIPE_CREATE_FAILED",
        format!("Failed to create Windows Named Pipe '{pipe_name}'"),
        err.to_string(),
    )
}

/// RAII guard that increments/decrements the active connection count and holds a semaphore permit.
struct ConnectionGuard {
    active_connections: Arc<AtomicUsize>,
    external_connections: Option<Arc<AtomicUsize>>,
    _permit: OwnedSemaphorePermit,
}

impl ConnectionGuard {
    fn new(
        active_connections: Arc<AtomicUsize>,
        external_connections: Option<Arc<AtomicUsize>>,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        active_connections.fetch_add(1, Ordering::AcqRel);
        if let Some(external) = external_connections.as_ref() {
            external.fetch_add(1, Ordering::AcqRel);
        }
        Self {
            active_connections,
            external_connections,
            _permit: permit,
        }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.active_connections.fetch_sub(1, Ordering::AcqRel);
        if let Some(external) = self.external_connections.as_ref() {
            external.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Returns `true` when the connected pipe client is this very Keel process.
///
/// Keel keeps its own `/events` and `BuildKit` streams open on the pipe; they must not count as
/// user activity. An unknown client PID is treated as external so a real client is never missed.
#[cfg(windows)]
fn is_own_process_client(pipe: &tokio::net::windows::named_pipe::NamedPipeServer) -> bool {
    use std::os::windows::io::AsRawHandle as _;

    let mut client_pid: u32 = 0;
    #[allow(
        unsafe_code,
        reason = "GetNamedPipeClientProcessId only writes one u32 through a valid pointer for a live pipe handle"
    )]
    let ok = unsafe {
        windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId(
            pipe.as_raw_handle().cast(),
            &raw mut client_pid,
        )
    };
    ok != 0 && client_pid == std::process::id()
}

fn build_hidden_socat_wsl(distro: &str, relay_args: &[String]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("wsl.exe");
    cmd.args(["-d", distro, "-u", "root", "--"])
        .args(relay_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Starts a Windows Named Pipe server with a custom async connection handler.
///
/// Uses 100% safe `tokio::net::windows::named_pipe::ServerOptions` with
/// `reject_remote_clients(true)` and a bounded [`Semaphore`].
#[cfg(windows)]
pub fn start_named_pipe_server_with_handler<F, Fut>(
    config: NamedPipeBridgeConfig,
    handler: F,
) -> KeelResult<NamedPipeBridgeHandle>
where
    F: Fn(tokio::net::windows::named_pipe::NamedPipeServer, CancellationToken) -> Fut
        + Send
        + Sync
        + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    use tokio::net::windows::named_pipe::ServerOptions;

    let pipe_name = validate_pipe_name(&config.pipe_name)?.to_string();
    let max_conns = config.max_connections.max(1);

    let first_server = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(&pipe_name)
        .map_err(|err| map_pipe_create_error(&pipe_name, &err))?;

    let cancel = CancellationToken::new();
    let loop_cancel = cancel.clone();
    let active_connections = Arc::new(AtomicUsize::new(0));
    let loop_active = Arc::clone(&active_connections);
    let external_connections = Arc::new(AtomicUsize::new(0));
    let loop_external = Arc::clone(&external_connections);
    let semaphore = Arc::new(Semaphore::new(max_conns));
    let loop_pipe_name = pipe_name.clone();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        let mut server = first_server;

        loop {
            let connected = tokio::select! {
                () = loop_cancel.cancelled() => {
                    debug!(pipe = %loop_pipe_name, "Named Pipe bridge stopped via CancellationToken");
                    break;
                }
                res = server.connect() => res,
            };

            if let Err(err) = connected {
                warn!(pipe = %loop_pipe_name, error = %err, "Named Pipe connect error");
                tokio::time::sleep(Duration::from_millis(25)).await;
                continue;
            }

            let connected_pipe = server;
            let external =
                (!is_own_process_client(&connected_pipe)).then(|| Arc::clone(&loop_external));

            // Create the next pipe instance immediately so new clients do not observe ERROR_PIPE_BUSY.
            let next_server = ServerOptions::new()
                .first_pipe_instance(false)
                .reject_remote_clients(true)
                .create(&loop_pipe_name);

            let permit = tokio::select! {
                () = loop_cancel.cancelled() => break,
                acquired = Arc::clone(&semaphore).acquire_owned() => {
                    match acquired {
                        Ok(p) => p,
                        Err(_) => break,
                    }
                }
            };

            let guard = ConnectionGuard::new(Arc::clone(&loop_active), external, permit);
            let conn_handler = Arc::clone(&handler);
            let conn_cancel = loop_cancel.clone();

            tokio::spawn(async move {
                let _guard = guard;
                conn_handler(connected_pipe, conn_cancel).await;
            });

            // A transient failure must not leave Keel "running" without a listener: keep retrying.
            server = match next_server {
                Ok(next) => next,
                Err(err) => {
                    warn!(
                        pipe = %loop_pipe_name,
                        error = %err,
                        "Failed creating next Named Pipe instance; retrying"
                    );
                    let Some(next) = recreate_pipe_instance(&loop_pipe_name, &loop_cancel).await
                    else {
                        break;
                    };
                    next
                }
            };
        }
    });

    Ok(NamedPipeBridgeHandle {
        distro: config.distro,
        pipe_name,
        cancel,
        active_connections,
        external_connections,
        wake: Arc::new(WakeCoordinator::new()),
        relay: Arc::new(DockerMtlsRelayManager::new()),
    })
}

/// Re-creates a pipe instance with backoff until it succeeds or the bridge is cancelled.
#[cfg(windows)]
async fn recreate_pipe_instance(
    pipe_name: &str,
    cancel: &CancellationToken,
) -> Option<tokio::net::windows::named_pipe::NamedPipeServer> {
    let mut delay = PIPE_RECREATE_INITIAL_BACKOFF;
    loop {
        tokio::select! {
            () = cancel.cancelled() => return None,
            () = tokio::time::sleep(delay) => {}
        }
        match tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(false)
            .reject_remote_clients(true)
            .create(pipe_name)
        {
            Ok(server) => {
                info!(pipe = %pipe_name, "Named Pipe instance re-created");
                return Some(server);
            }
            Err(err) => {
                debug!(pipe = %pipe_name, error = %err, "Named Pipe instance still unavailable");
                delay = delay.saturating_mul(2).min(PIPE_RECREATE_MAX_BACKOFF);
            }
        }
    }
}

/// Ensures the native Windows Named Pipe bridge (`\\.\pipe\keel_docker_engine`) is active for `distro`.
///
/// Returns the bollard-compatible Named Pipe endpoint (`//./pipe/keel_docker_engine`).
pub async fn ensure_named_pipe_bridge(distro: &str, mode: EngineMode) -> KeelResult<String> {
    ensure_named_pipe_bridge_with_wake(distro, mode, None).await
}

/// Ensures the native Windows Named Pipe bridge is active, invoking `wake_cb` when a CLI request
/// arrives while the bridge is marked sleeping.
pub async fn ensure_named_pipe_bridge_with_wake(
    distro: &str,
    mode: EngineMode,
    wake_cb: Option<PipeWakeCallback>,
) -> KeelResult<String> {
    let distro = distro.trim().to_string();
    if distro.is_empty() || distro.chars().any(char::is_control) {
        return Err(KeelError::new("INVALID_INPUT", "Invalid WSL2 distro name"));
    }
    if mode == EngineMode::KeelIsolated && !distro.eq_ignore_ascii_case(KEEL_WSL_DISTRO) {
        return Err(KeelError::new(
            "WSL_ISOLATION_VIOLATION",
            format!(
                "Keel Isolated mode only permits '{KEEL_WSL_DISTRO}', refusing Named Pipe bridge for '{distro}'"
            ),
        ));
    }

    let _setup_guard = pipe_setup_lock().lock().await;

    let existing_relay = {
        let guard = active_pipe_slot().lock().ok();
        guard
            .as_ref()
            .and_then(|opt| opt.as_ref())
            .and_then(|existing| {
                if existing.distro.eq_ignore_ascii_case(&distro) && !existing.is_cancelled() {
                    existing.wake.set_sleeping(false);
                    Some(Arc::clone(&existing.relay))
                } else {
                    None
                }
            })
    };
    if let Some(relay) = existing_relay {
        let _ = relay.ensure_started(&distro).await;
        return Ok(DEFAULT_KEEL_PIPE.to_string());
    }

    stop_named_pipe_bridge();

    #[cfg(windows)]
    {
        let relay_args = build_relay_command_args(RelayBackend::Socat, WSL_DOCKER_SOCKET_PATH, "");
        let config = NamedPipeBridgeConfig::for_distro(distro.clone());
        let handler_distro = distro.clone();
        let wake = Arc::new(WakeCoordinator::new());
        let handler_wake = Arc::clone(&wake);
        let relay = Arc::new(DockerMtlsRelayManager::new());
        let _ = relay.ensure_started(&distro).await;
        let handler_relay = Arc::clone(&relay);
        let handler_cb = wake_cb;

        let handle = start_named_pipe_server_with_handler(config, move |mut pipe, cancel| {
            let conn_distro = handler_distro.clone();
            let conn_args = relay_args.clone();
            let conn_wake = Arc::clone(&handler_wake);
            let conn_relay = Arc::clone(&handler_relay);
            let conn_cb = handler_cb.clone();
            async move {
                if conn_wake.is_sleeping() || conn_wake.is_waking() {
                    let wake_relay = Arc::clone(&conn_relay);
                    let wake_distro = conn_distro.clone();
                    let wake_res = conn_wake
                        .ensure_awake(|| async {
                            let Some(cb) = conn_cb else {
                                return Err("No wake callback registered".to_string());
                            };
                            let res = match tokio::time::timeout(WAKE_TIMEOUT, cb()).await {
                                Ok(res) => res,
                                Err(_) => Err("Timed out waiting for keel-wsl to wake".to_string()),
                            };
                            if res.is_ok() {
                                let _ = wake_relay.ensure_started(&wake_distro).await;
                            }
                            res
                        })
                        .await;
                    if let Err(reason) = wake_res {
                        let mut drain = [0u8; 4096];
                        let _ =
                            tokio::time::timeout(Duration::from_millis(50), pipe.read(&mut drain))
                                .await;
                        let payload = format_http_503_json(&reason);
                        let _ = pipe.write_all(payload.as_bytes()).await;
                        let _ = pipe.flush().await;
                        let _ = pipe.shutdown().await;
                        return;
                    }
                }

                if let Some(tls_stream) = dial_or_recover_mtls(&conn_relay, &conn_distro).await {
                    proxy_bidirectional(pipe, tls_stream, cancel, Duration::ZERO).await;
                    return;
                }

                let mut cmd = build_hidden_socat_wsl(&conn_distro, &conn_args);
                let child = match cmd.spawn() {
                    Ok(child) => child,
                    Err(err) => {
                        warn!(distro = %conn_distro, error = %err, "Failed spawning WSL2 socat relay");
                        let mut drain = [0u8; 4096];
                        let _ =
                            tokio::time::timeout(Duration::from_millis(50), pipe.read(&mut drain))
                                .await;
                        let payload =
                            format_http_503_json(&format!("Failed spawning WSL2 relay: {err}"));
                        let _ = pipe.write_all(payload.as_bytes()).await;
                        let _ = pipe.flush().await;
                        let _ = pipe.shutdown().await;
                        return;
                    }
                };
                proxy_http_stdio_fallback(pipe, child, cancel, Duration::ZERO).await;
            }
        })?;

        let stored_handle = NamedPipeBridgeHandle {
            distro: handle.distro,
            pipe_name: handle.pipe_name,
            cancel: handle.cancel,
            active_connections: handle.active_connections,
            external_connections: handle.external_connections,
            wake,
            relay,
        };

        if let Ok(mut guard) = active_pipe_slot().lock() {
            *guard = Some(stored_handle);
        }

        info!(
            distro = %distro,
            pipe = KEEL_NAMED_PIPE_WIN,
            max_connections = MAX_CONCURRENT_PIPE_CONNECTIONS,
            "Native Windows Named Pipe Docker bridge ready"
        );
        Ok(DEFAULT_KEEL_PIPE.to_string())
    }

    #[cfg(not(windows))]
    {
        let _ = (distro, mode, wake_cb);
        Err(KeelError::new(
            "NAMED_PIPE_UNSUPPORTED",
            "Windows Named Pipe bridge is only supported on Windows",
        ))
    }
}

/// Marks the active Named Pipe bridge as sleeping (keeping the pipe open for wake-on-demand).
pub fn set_named_pipe_sleeping(sleeping: bool) {
    if let Ok(guard) = active_pipe_slot().lock() {
        if let Some(handle) = guard.as_ref() {
            handle.wake.set_sleeping(sleeping);
            if sleeping {
                handle.relay.stop();
            }
        }
    }
}

/// Returns whether the active Named Pipe bridge is currently sleeping.
pub fn is_named_pipe_sleeping() -> bool {
    active_pipe_slot()
        .lock()
        .is_ok_and(|guard| guard.as_ref().is_some_and(|h| h.wake.is_sleeping()))
}

/// Returns whether the active Named Pipe bridge currently has a wake in flight.
pub fn is_named_pipe_waking() -> bool {
    active_pipe_slot()
        .lock()
        .is_ok_and(|guard| guard.as_ref().is_some_and(|h| h.wake.is_waking()))
}

/// Aborts any pending wake-on-demand operation so waiting clients receive HTTP 503 cleanly.
pub fn abort_named_pipe_wake() {
    if let Ok(guard) = active_pipe_slot().lock() {
        if let Some(handle) = guard.as_ref() {
            handle.wake.abort_for_stop();
        }
    }
}

/// Stops the active Windows Named Pipe bridge cleanly via its [`CancellationToken`].
pub fn stop_named_pipe_bridge() {
    if let Ok(mut guard) = active_pipe_slot().lock() {
        if let Some(prev) = guard.take() {
            prev.stop();
        }
    }
}

/// Returns the number of currently active client connections on the Named Pipe bridge.
pub fn active_named_pipe_connections() -> usize {
    active_pipe_slot()
        .lock()
        .ok()
        .and_then(|guard| {
            guard
                .as_ref()
                .map(NamedPipeBridgeHandle::active_connections)
        })
        .unwrap_or(0)
}

/// Returns the number of active pipe connections opened by processes other than Keel itself.
pub fn external_named_pipe_connections() -> usize {
    active_pipe_slot()
        .lock()
        .ok()
        .and_then(|guard| {
            guard
                .as_ref()
                .map(NamedPipeBridgeHandle::external_connections)
        })
        .unwrap_or(0)
}

/// Returns whether the native Windows Named Pipe bridge is currently running.
pub fn is_named_pipe_bridge_running() -> bool {
    active_pipe_slot()
        .lock()
        .is_ok_and(|guard| guard.as_ref().is_some_and(|h| !h.is_cancelled()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

    fn unique_test_pipe(label: &str) -> String {
        let seq = TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        format!(r"\\.\pipe\keel_test_{label}_{}_{seq}", std::process::id())
    }

    #[test]
    fn validate_pipe_name_accepts_valid_and_rejects_malformed() {
        assert!(validate_pipe_name(KEEL_NAMED_PIPE_WIN).is_ok());
        assert!(validate_pipe_name("").is_err());
        assert!(validate_pipe_name(r"\\.\pipe\").is_err());
        assert!(validate_pipe_name("http://127.0.0.1:23750").is_err());
        assert!(validate_pipe_name("\\\\.\\pipe\\bad\nname").is_err());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_server_roundtrips_echo_and_cancels_cleanly() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::windows::named_pipe::ClientOptions;

        let pipe_name = unique_test_pipe("echo");
        let cfg = NamedPipeBridgeConfig {
            pipe_name: pipe_name.clone(),
            max_connections: 4,
            distro: KEEL_WSL_DISTRO.to_string(),
        };

        let handle = start_named_pipe_server_with_handler(cfg, |mut pipe, _cancel| async move {
            let mut buf = [0u8; 64];
            if let Ok(n) = pipe.read(&mut buf).await {
                if n > 0 {
                    let _ = pipe.write_all(&buf[..n]).await;
                    let _ = pipe.flush().await;
                }
            }
        })
        .expect("start named pipe echo server");

        let mut client = ClientOptions::new()
            .open(&pipe_name)
            .expect("open named pipe client");
        client
            .write_all(b"GET /_ping HTTP/1.1\r\n\r\n")
            .await
            .expect("write request");

        let mut resp = [0u8; 64];
        let n = client.read(&mut resp).await.expect("read response");
        assert_eq!(&resp[..n], b"GET /_ping HTTP/1.1\r\n\r\n");

        drop(client);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(handle.active_connections(), 0);

        handle.stop();
        assert!(handle.is_cancelled());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn duplicate_first_pipe_instance_returns_structured_access_denied_error() {
        let pipe_name = unique_test_pipe("dup");
        let cfg = NamedPipeBridgeConfig {
            pipe_name: pipe_name.clone(),
            max_connections: 2,
            distro: KEEL_WSL_DISTRO.to_string(),
        };

        let first = start_named_pipe_server_with_handler(cfg.clone(), |_pipe, _cancel| async {})
            .expect("first server should bind");

        let second_err = start_named_pipe_server_with_handler(cfg, |_pipe, _cancel| async {})
            .expect_err("second first_pipe_instance must fail cleanly");
        assert!(
            second_err.code == "NAMED_PIPE_ACCESS_DENIED"
                || second_err.code == "NAMED_PIPE_CREATE_FAILED"
        );

        first.stop();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn client_disconnect_mid_stream_releases_semaphore_and_active_count() {
        use tokio::io::AsyncReadExt;
        use tokio::net::windows::named_pipe::ClientOptions;

        let pipe_name = unique_test_pipe("disconnect");
        let cfg = NamedPipeBridgeConfig {
            pipe_name: pipe_name.clone(),
            max_connections: 1,
            distro: KEEL_WSL_DISTRO.to_string(),
        };

        let handle = start_named_pipe_server_with_handler(cfg, |mut pipe, _cancel| async move {
            let mut buf = [0u8; 16];
            // Wait until client disconnects (EOF / error)
            let _ = pipe.read(&mut buf).await;
        })
        .expect("start disconnect test server");

        let client1 = ClientOptions::new().open(&pipe_name).expect("open client1");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(handle.active_connections(), 1);

        // Drop client1 mid-stream; permit and active_connections must be released via RAII
        drop(client1);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(handle.active_connections(), 0);

        // A second client can immediately acquire the single permit
        let client2 = ClientOptions::new().open(&pipe_name).expect("open client2");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(handle.active_connections(), 1);

        drop(client2);
        handle.stop();
    }

    #[tokio::test]
    async fn wake_coordinator_coalesces_concurrent_wakes_into_single_start() {
        let coord = Arc::new(WakeCoordinator::new());
        coord.set_sleeping(true);
        let calls = Arc::new(AtomicUsize::new(0));

        let mut joins = Vec::new();
        for _ in 0..8 {
            let c = Arc::clone(&coord);
            let cnt = Arc::clone(&calls);
            joins.push(tokio::spawn(async move {
                c.ensure_awake(|| async move {
                    cnt.fetch_add(1, Ordering::AcqRel);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    Ok(())
                })
                .await
            }));
        }

        for j in joins {
            assert_eq!(j.await.expect("task"), Ok(true));
        }
        assert_eq!(calls.load(Ordering::Acquire), 1);
        assert!(!coord.is_sleeping());
        assert!(!coord.is_waking());
    }

    #[tokio::test]
    async fn wake_coordinator_returns_error_and_formats_503_json_cleanly() {
        let coord = Arc::new(WakeCoordinator::new());
        coord.set_sleeping(true);

        let res = coord
            .ensure_awake(|| async { Err("keel-wsl VHDX missing".to_string()) })
            .await;
        assert_eq!(res, Err("keel-wsl VHDX missing".to_string()));
        assert!(coord.is_sleeping());
        assert!(!coord.is_waking());

        let http = format_http_503_json("keel-wsl VHDX missing");
        assert!(http.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
        assert!(
            http.contains("{\"message\":\"Keel engine could not start: keel-wsl VHDX missing\"}")
        );
    }

    #[tokio::test]
    async fn wake_coordinator_abort_for_stop_unblocks_waiters_with_error() {
        let coord = Arc::new(WakeCoordinator::new());
        coord.set_sleeping(true);

        let c = Arc::clone(&coord);
        let task = tokio::spawn(async move {
            c.ensure_awake(|| async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(())
            })
            .await
        });

        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(coord.is_waking());
        coord.abort_for_stop();

        let res = task.await.expect("task");
        assert_eq!(res, Err("Keel engine was stopped".to_string()));
        assert!(!coord.is_sleeping());
        assert!(!coord.is_waking());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_24_concurrent_connections_over_single_mtls_relay_zero_leak() {
        use crate::docker::mtls_relay::{MtlsMaterial, MtlsRelayEndpoint};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::windows::named_pipe::ClientOptions;
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;

        let mat = MtlsMaterial::generate().expect("generate mTLS");
        let acceptor = TlsAcceptor::from(mat.server_config());
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mTLS server");
        let port = listener.local_addr().expect("addr").port();

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acc = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acc.accept(tcp).await {
                        let mut buf = [0u8; 256];
                        if let Ok(n) = tls.read(&mut buf).await {
                            if n > 0 {
                                let _ = tls
                                    .write_all(
                                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                                    )
                                    .await;
                                let _ = tls.flush().await;
                                let _ = tls.shutdown().await;
                            }
                        }
                    }
                });
            }
        });

        let endpoint = Arc::new(MtlsRelayEndpoint::new(1, port, mat.client_config()));
        let pipe_name = unique_test_pipe("mtls_24");
        let cfg = NamedPipeBridgeConfig {
            pipe_name: pipe_name.clone(),
            max_connections: MAX_CONCURRENT_PIPE_CONNECTIONS,
            distro: KEEL_WSL_DISTRO.to_string(),
        };

        let handle = start_named_pipe_server_with_handler(cfg, move |pipe, cancel| {
            let ep = Arc::clone(&endpoint);
            async move {
                if let Ok(tls) = ep.connect().await {
                    proxy_bidirectional(pipe, tls, cancel, Duration::ZERO).await;
                }
            }
        })
        .expect("start mTLS pipe server");

        let mut clients = Vec::new();
        for _ in 0..24 {
            let pn = pipe_name.clone();
            clients.push(tokio::spawn(async move {
                let mut client = loop {
                    match ClientOptions::new().open(&pn) {
                        Ok(c) => break c,
                        Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                };
                client
                    .write_all(b"GET /_ping HTTP/1.1\r\nHost: localhost\r\n\r\n")
                    .await
                    .expect("write ping");
                let mut resp = Vec::new();
                client.read_to_end(&mut resp).await.expect("read ok");
                let text = String::from_utf8(resp).expect("utf8");
                assert!(text.starts_with("HTTP/1.1 200 OK"), "got: {text}");
                assert!(text.ends_with("OK"));
            }));
        }

        for task in clients {
            task.await.expect("concurrent pipe client succeeds");
        }

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(handle.active_connections(), 0);
        handle.stop();
        server_task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_early_client_drop_over_mtls_releases_permit_under_500ms() {
        use crate::docker::mtls_relay::{MtlsMaterial, MtlsRelayEndpoint};
        use tokio::io::AsyncReadExt;
        use tokio::net::windows::named_pipe::ClientOptions;
        use tokio::net::TcpListener;
        use tokio_rustls::TlsAcceptor;

        let mat = MtlsMaterial::generate().expect("generate mTLS");
        let acceptor = TlsAcceptor::from(mat.server_config());
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind stalled mTLS server");
        let port = listener.local_addr().expect("addr").port();

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acc = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acc.accept(tcp).await {
                        let mut buf = [0u8; 64];
                        // Hold connection open silently until peer closes
                        while let Ok(n) = tls.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                        }
                    }
                });
            }
        });

        let endpoint = Arc::new(MtlsRelayEndpoint::new(1, port, mat.client_config()));
        let pipe_name = unique_test_pipe("mtls_early_drop");
        let cfg = NamedPipeBridgeConfig {
            pipe_name: pipe_name.clone(),
            max_connections: 1,
            distro: KEEL_WSL_DISTRO.to_string(),
        };

        let handle = start_named_pipe_server_with_handler(cfg, move |pipe, cancel| {
            let ep = Arc::clone(&endpoint);
            async move {
                if let Ok(tls) = ep.connect().await {
                    proxy_bidirectional(pipe, tls, cancel, Duration::ZERO).await;
                }
            }
        })
        .expect("start single-permit mTLS pipe server");

        let client1 = ClientOptions::new().open(&pipe_name).expect("open client1");
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(handle.active_connections(), 1);

        drop(client1);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while handle.active_connections() != 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "permit was not released within 500ms after early client drop"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let client2 = ClientOptions::new().open(&pipe_name).expect("open client2");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(handle.active_connections(), 1);
        drop(client2);

        handle.stop();
        server_task.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_dead_mtls_relay_returns_clean_503_without_panic() {
        use crate::docker::mtls_relay::{MtlsMaterial, MtlsRelayEndpoint};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::windows::named_pipe::ClientOptions;
        use tokio::net::TcpListener;

        let mat = MtlsMaterial::generate().expect("generate mTLS");
        let dead_listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind dead port");
        let dead_port = dead_listener.local_addr().expect("addr").port();
        drop(dead_listener);

        let endpoint = Arc::new(MtlsRelayEndpoint::new(1, dead_port, mat.client_config()));
        let pipe_name = unique_test_pipe("mtls_dead");
        let cfg = NamedPipeBridgeConfig {
            pipe_name: pipe_name.clone(),
            max_connections: 2,
            distro: KEEL_WSL_DISTRO.to_string(),
        };

        let handle = start_named_pipe_server_with_handler(cfg, move |mut pipe, cancel| {
            let ep = Arc::clone(&endpoint);
            async move {
                match ep.connect().await {
                    Ok(tls) => proxy_bidirectional(pipe, tls, cancel, Duration::ZERO).await,
                    Err(err) => {
                        let payload =
                            format_http_503_json(&format!("mTLS relay unavailable: {err}"));
                        let _ = pipe.write_all(payload.as_bytes()).await;
                        let _ = pipe.flush().await;
                        let _ = pipe.shutdown().await;
                    }
                }
            }
        })
        .expect("start dead-relay fallback pipe server");

        let mut client = ClientOptions::new().open(&pipe_name).expect("open client");
        client
            .write_all(b"GET /_ping HTTP/1.1\r\n\r\n")
            .await
            .expect("write");
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).await.expect("read 503");
        let text = String::from_utf8(resp).expect("utf8");
        assert!(text.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
        assert!(text.contains("mTLS relay unavailable"));

        handle.stop();
    }
}
