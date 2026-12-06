use crate::contracts::{EngineMode, KeelError, KeelResult};
use crate::docker::client::DEFAULT_KEEL_PIPE;
use crate::docker::wsl_bridge::{build_relay_command_args, RelayBackend, WSL_DOCKER_SOCKET_PATH};
use crate::state::KEEL_WSL_DISTRO;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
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

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn stop(&self) {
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
    _permit: OwnedSemaphorePermit,
}

impl ConnectionGuard {
    fn new(active_connections: Arc<AtomicUsize>, permit: OwnedSemaphorePermit) -> Self {
        active_connections.fetch_add(1, Ordering::AcqRel);
        Self {
            active_connections,
            _permit: permit,
        }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.active_connections.fetch_sub(1, Ordering::AcqRel);
    }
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

            // Create the next pipe instance immediately so new clients do not observe ERROR_PIPE_BUSY.
            server = match ServerOptions::new()
                .first_pipe_instance(false)
                .reject_remote_clients(true)
                .create(&loop_pipe_name)
            {
                Ok(next) => next,
                Err(err) => {
                    warn!(
                        pipe = %loop_pipe_name,
                        error = %err,
                        "Failed creating next Named Pipe instance; stopping accept loop"
                    );
                    break;
                }
            };

            let permit = tokio::select! {
                () = loop_cancel.cancelled() => break,
                acquired = Arc::clone(&semaphore).acquire_owned() => {
                    match acquired {
                        Ok(p) => p,
                        Err(_) => break,
                    }
                }
            };

            let guard = ConnectionGuard::new(Arc::clone(&loop_active), permit);
            let conn_handler = Arc::clone(&handler);
            let conn_cancel = loop_cancel.clone();

            tokio::spawn(async move {
                let _guard = guard;
                conn_handler(connected_pipe, conn_cancel).await;
            });
        }
    });

    Ok(NamedPipeBridgeHandle {
        distro: config.distro,
        pipe_name,
        cancel,
        active_connections,
    })
}

/// Ensures the native Windows Named Pipe bridge (`\\.\pipe\keel_docker_engine`) is active for `distro`.
///
/// Returns the bollard-compatible Named Pipe endpoint (`//./pipe/keel_docker_engine`).
pub async fn ensure_named_pipe_bridge(distro: &str, mode: EngineMode) -> KeelResult<String> {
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

    if let Ok(guard) = active_pipe_slot().lock() {
        if let Some(existing) = guard.as_ref() {
            if existing.distro.eq_ignore_ascii_case(&distro) && !existing.is_cancelled() {
                return Ok(DEFAULT_KEEL_PIPE.to_string());
            }
        }
    }

    stop_named_pipe_bridge();

    #[cfg(windows)]
    {
        let relay_args = build_relay_command_args(RelayBackend::Socat, WSL_DOCKER_SOCKET_PATH, "");
        let config = NamedPipeBridgeConfig::for_distro(distro.clone());
        let handler_distro = distro.clone();

        let handle = start_named_pipe_server_with_handler(config, move |pipe, cancel| {
            let conn_distro = handler_distro.clone();
            let conn_args = relay_args.clone();
            async move {
                let mut cmd = build_hidden_socat_wsl(&conn_distro, &conn_args);
                let mut child = match cmd.spawn() {
                    Ok(child) => child,
                    Err(err) => {
                        warn!(distro = %conn_distro, error = %err, "Failed spawning WSL2 socat relay");
                        return;
                    }
                };
                let Some(mut child_stdin) = child.stdin.take() else {
                    return;
                };
                let Some(mut child_stdout) = child.stdout.take() else {
                    return;
                };
                let (mut pipe_read, mut pipe_write) = tokio::io::split(pipe);

                let to_wsl = tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut pipe_read, &mut child_stdin).await;
                    let _ = child_stdin.shutdown().await;
                });

                tokio::select! {
                    () = cancel.cancelled() => {}
                    _ = tokio::io::copy(&mut child_stdout, &mut pipe_write) => {}
                }
                let _ = pipe_write.shutdown().await;
                to_wsl.abort();
                let _ = child.kill().await;
            }
        })?;

        if let Ok(mut guard) = active_pipe_slot().lock() {
            *guard = Some(handle);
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
        let _ = (distro, mode);
        Err(KeelError::new(
            "NAMED_PIPE_UNSUPPORTED",
            "Windows Named Pipe bridge is only supported on Windows",
        ))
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
}
