use super::pki::{MtlsMaterial, MtlsRelayEndpoint};
use super::proxy::{reap_child_bounded, CHILD_REAP_TIMEOUT};
use crate::contracts::{KeelError, KeelResult};
use crate::docker::wsl_bridge::probe_socat_openssl_support;
use base64::Engine as _;
use secrecy::ExposeSecret as _;
use std::net::Ipv4Addr;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Child;
use tokio::sync::Mutex as AsyncMutex;
use tokio_rustls::client::TlsStream;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

/// Ephemeral directory inside WSL2 holding per-session mTLS certificates (`chmod 700`).
pub const WSL_RELAY_DIR: &str = "/run/keel-relay";

const MTLS_STARTUP_PROBE_TIMEOUT: Duration = Duration::from_millis(2_500);
pub(super) const MTLS_RECOVERY_BACKOFF: Duration = Duration::from_secs(5);
const RELAY_GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_millis(350);
const MAX_STARTUP_PORT_ATTEMPTS: u64 = 3;

#[cfg(windows)]
pub(super) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Builds the idempotent WSL2 shell script that runs a single persistent `socat OPENSSL-LISTEN`
/// relay for Docker Engine on `127.0.0.1:<port>` with mandatory client cert verification (`verify=1`).
///
/// Ephemeral PEM material is read from `stdin` (never argv), written under `/run/keel-relay` with
/// `chmod 600`, and automatically cleaned up when `stdin` closes or on exit signals.
pub fn build_docker_mtls_relay_script(session_id: &str, port: u16, socket_path: &str) -> String {
    format!(
        r#"set -eu
umask 077
RELAY_DIR="{WSL_RELAY_DIR}"
mkdir -p "$RELAY_DIR"
chmod 700 "$RELAY_DIR"
if [ -f "$RELAY_DIR/docker.pid" ]; then
    OLD_PID=$(cat "$RELAY_DIR/docker.pid" 2>/dev/null || true)
    if [ -n "$OLD_PID" ]; then
        kill "$OLD_PID" 2>/dev/null || true
    fi
fi
rm -rf "$RELAY_DIR"/docker-*
SESSION_DIR="$RELAY_DIR/docker-{session_id}"
mkdir -p "$SESSION_DIR"
chmod 700 "$SESSION_DIR"
IFS= read -r CA_B64
IFS= read -r CERT_B64
IFS= read -r KEY_B64
exec 3<&0
printf '%s' "$CA_B64" | base64 -d > "$SESSION_DIR/ca.pem"
printf '%s' "$CERT_B64" | base64 -d > "$SESSION_DIR/server.pem"
printf '%s' "$KEY_B64" | base64 -d > "$SESSION_DIR/server.key"
chmod 600 "$SESSION_DIR/ca.pem" "$SESSION_DIR/server.pem" "$SESSION_DIR/server.key"
SOCAT_PID=""
WATCHER_PID=""
cleanup() {{
    if [ -n "$SOCAT_PID" ]; then
        kill "$SOCAT_PID" 2>/dev/null || true
        wait "$SOCAT_PID" 2>/dev/null || true
    fi
    if [ -n "$WATCHER_PID" ]; then
        kill "$WATCHER_PID" 2>/dev/null || true
    fi
    if [ -n "$SOCAT_PID" ] && [ -f "$RELAY_DIR/docker.pid" ] && [ "$(cat "$RELAY_DIR/docker.pid" 2>/dev/null || true)" = "$SOCAT_PID" ]; then
        rm -f "$RELAY_DIR/docker.pid"
    fi
    rm -rf "$SESSION_DIR"
}}
trap cleanup EXIT INT TERM HUP
socat "OPENSSL-LISTEN:{port},bind=127.0.0.1,reuseaddr,backlog=128,fork,cert=$SESSION_DIR/server.pem,key=$SESSION_DIR/server.key,cafile=$SESSION_DIR/ca.pem,verify=1" "UNIX-CONNECT:{socket_path}" </dev/null >/dev/null 2>&1 3<&- &
SOCAT_PID=$!
printf '%s\n' "$SOCAT_PID" > "$RELAY_DIR/docker.pid"
( while IFS= read -r _ <&3; do :; done; kill "$SOCAT_PID" 2>/dev/null || true ) &
WATCHER_PID=$!
wait "$SOCAT_PID" 2>/dev/null || true
"#
    )
    .replace('\r', "")
}

/// Builds the WSL2 shell script that runs a single persistent `nsenter` + `socat OPENSSL-LISTEN`
/// relay for a database container on `127.0.0.1:<relay_port>` without spawning per-query `wsl.exe`.
pub fn build_db_mtls_relay_script(
    tunnel_id: &str,
    container_pid: u32,
    container_port: u16,
    relay_port: u16,
) -> String {
    format!(
        r#"set -eu
umask 077
RELAY_DIR="{WSL_RELAY_DIR}/db-{tunnel_id}"
SOCK_PATH="$RELAY_DIR/db.sock"
mkdir -p "$RELAY_DIR"
chmod 700 "$RELAY_DIR"
IFS= read -r CA_B64
IFS= read -r CERT_B64
IFS= read -r KEY_B64
exec 3<&0
printf '%s' "$CA_B64" | base64 -d > "$RELAY_DIR/ca.pem"
printf '%s' "$CERT_B64" | base64 -d > "$RELAY_DIR/server.pem"
printf '%s' "$KEY_B64" | base64 -d > "$RELAY_DIR/server.key"
chmod 600 "$RELAY_DIR/ca.pem" "$RELAY_DIR/server.pem" "$RELAY_DIR/server.key"
NETNS_PID=""
TLS_PID=""
WATCHER_PID=""
cleanup() {{
    if [ -n "$TLS_PID" ]; then
        kill "$TLS_PID" 2>/dev/null || true
        wait "$TLS_PID" 2>/dev/null || true
    fi
    if [ -n "$NETNS_PID" ]; then
        kill "$NETNS_PID" 2>/dev/null || true
        wait "$NETNS_PID" 2>/dev/null || true
    fi
    if [ -n "$WATCHER_PID" ]; then
        kill "$WATCHER_PID" 2>/dev/null || true
    fi
    rm -rf "$RELAY_DIR"
}}
trap cleanup EXIT INT TERM HUP
nsenter -t {container_pid} -n socat "UNIX-LISTEN:$SOCK_PATH,fork,reuseaddr,backlog=128,mode=600" "TCP:127.0.0.1:{container_port}" </dev/null >/dev/null 2>&1 3<&- &
NETNS_PID=$!
i=0
while [ ! -S "$SOCK_PATH" ]; do
    if ! kill -0 "$NETNS_PID" 2>/dev/null; then
        exit 1
    fi
    i=$((i + 1))
    if [ "$i" -ge 50 ]; then
        exit 1
    fi
    sleep 0.02
done
socat "OPENSSL-LISTEN:{relay_port},bind=127.0.0.1,reuseaddr,backlog=128,fork,cert=$RELAY_DIR/server.pem,key=$RELAY_DIR/server.key,cafile=$RELAY_DIR/ca.pem,verify=1" "UNIX-CONNECT:$SOCK_PATH" </dev/null >/dev/null 2>&1 3<&- &
TLS_PID=$!
( while IFS= read -r _ <&3; do :; done; kill "$TLS_PID" 2>/dev/null || true ) &
WATCHER_PID=$!
wait "$TLS_PID" 2>/dev/null || true
"#
    )
    .replace('\r', "")
}

/// Encodes a POSIX shell script into a single-line base64 `eval` wrapper so `wsl.exe`
/// never corrupts multiline argv or CRLF line endings.
pub fn build_single_line_wsl_sh_wrapper(script: &str) -> String {
    let normalized = script.replace('\r', "");
    let encoded = base64::engine::general_purpose::STANDARD.encode(normalized.as_bytes());
    format!("eval \"$(printf '%s' '{encoded}' | base64 -d)\"")
}

/// Lifecycle handle owning a persistent WSL2 mTLS relay daemon process.
pub struct PersistentMtlsRelayHandle {
    distro: String,
    endpoint: Arc<MtlsRelayEndpoint>,
    cancel: CancellationToken,
}

impl std::fmt::Debug for PersistentMtlsRelayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentMtlsRelayHandle")
            .field("distro", &self.distro)
            .field("port", &self.endpoint.port())
            .field("generation", &self.endpoint.generation())
            .field("active", &self.is_active())
            .finish_non_exhaustive()
    }
}

impl PersistentMtlsRelayHandle {
    /// Returns the dialable mTLS endpoint for this relay instance.
    pub fn endpoint(&self) -> Arc<MtlsRelayEndpoint> {
        Arc::clone(&self.endpoint)
    }

    /// Returns `true` if the relay has not been cancelled or observed dead.
    pub fn is_active(&self) -> bool {
        !self.cancel.is_cancelled()
    }

    /// Signals graceful shutdown (closes WSL relay `stdin` -> `trap cleanup` -> bounded reap).
    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

/// Coordinates a single persistent mTLS Docker Engine relay inside `keel-wsl`, coalescing
/// concurrent startups/re-inits and automatically falling back when `socat` lacks OpenSSL.
pub struct DockerMtlsRelayManager {
    active: Arc<StdMutex<Option<PersistentMtlsRelayHandle>>>,
    start_lock: Arc<AsyncMutex<()>>,
    next_gen: Arc<AtomicU64>,
    pub(super) openssl_unavailable_distro: Arc<StdMutex<Option<String>>>,
    pub(super) retry_after: Arc<StdMutex<Option<Instant>>>,
}

impl Default for DockerMtlsRelayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for DockerMtlsRelayManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let port = self.active.lock().ok().and_then(|g| {
            g.as_ref()
                .filter(|h| h.is_active())
                .map(|h| h.endpoint.port())
        });
        f.debug_struct("DockerMtlsRelayManager")
            .field("active_port", &port)
            .finish_non_exhaustive()
    }
}

impl DockerMtlsRelayManager {
    pub fn new() -> Self {
        Self {
            active: Arc::new(StdMutex::new(None)),
            start_lock: Arc::new(AsyncMutex::new(())),
            next_gen: Arc::new(AtomicU64::new(1)),
            openssl_unavailable_distro: Arc::new(StdMutex::new(None)),
            retry_after: Arc::new(StdMutex::new(None)),
        }
    }

    fn active_endpoint_for(&self, distro: &str) -> Option<Arc<MtlsRelayEndpoint>> {
        self.active.lock().ok().and_then(|guard| {
            guard
                .as_ref()
                .filter(|h| h.distro.eq_ignore_ascii_case(distro) && h.is_active())
                .map(PersistentMtlsRelayHandle::endpoint)
        })
    }

    /// Returns `true` if automatic mTLS relay recovery is currently suppressed for `distro`
    /// (either `socat` lacks OpenSSL or a recent startup failure is still in backoff).
    pub fn is_recovery_suppressed(&self, distro: &str) -> bool {
        let openssl_missing = self
            .openssl_unavailable_distro
            .lock()
            .is_ok_and(|g| g.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(distro)));
        if openssl_missing {
            return true;
        }
        self.retry_after
            .lock()
            .is_ok_and(|g| g.is_some_and(|deadline| Instant::now() < deadline))
    }

    /// Returns the currently active mTLS endpoint without blocking or spawning.
    pub fn current_endpoint(&self) -> Option<Arc<MtlsRelayEndpoint>> {
        self.active.lock().ok().and_then(|g| {
            g.as_ref()
                .filter(|h| h.is_active())
                .map(PersistentMtlsRelayHandle::endpoint)
        })
    }

    /// Invalidates the active relay only if its generation matches `generation`, preventing races
    /// where multiple concurrent connections try to tear down a newly recovered relay.
    pub fn invalidate_if_generation(&self, generation: u64) {
        if let Ok(mut guard) = self.active.lock() {
            if guard
                .as_ref()
                .is_some_and(|h| h.endpoint.generation() == generation)
            {
                if let Some(prev) = guard.take() {
                    prev.stop();
                }
            }
        }
    }

    /// Stops any active relay and clears the capability cache so the next start/wake re-probes.
    pub fn stop(&self) {
        if let Ok(mut guard) = self.active.lock() {
            if let Some(prev) = guard.take() {
                prev.stop();
            }
        }
        if let Ok(mut guard) = self.openssl_unavailable_distro.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.retry_after.lock() {
            *guard = None;
        }
    }

    /// Ensures the persistent mTLS Docker relay is running for `distro`.
    ///
    /// Returns `None` if `socat` lacks OpenSSL support or loopback mTLS cannot be established,
    /// allowing callers to fall back seamlessly to hardened stdio.
    pub async fn ensure_started(&self, distro: &str) -> Option<Arc<MtlsRelayEndpoint>> {
        if let Some(ep) = self.active_endpoint_for(distro) {
            return Some(ep);
        }

        let _setup_guard = self.start_lock.lock().await;

        if let Some(ep) = self.active_endpoint_for(distro) {
            return Some(ep);
        }

        if self.is_recovery_suppressed(distro) {
            return None;
        }

        let probe_distro = distro.to_string();
        let has_openssl =
            tokio::task::spawn_blocking(move || probe_socat_openssl_support(&probe_distro))
                .await
                .unwrap_or(false);
        if !has_openssl {
            warn!(
                distro = %distro,
                "WSL2 socat lacks WITH_OPENSSL support; using hardened stdio fallback"
            );
            if let Ok(mut guard) = self.openssl_unavailable_distro.lock() {
                *guard = Some(distro.to_string());
            }
            return None;
        }

        let previous = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(prev) = previous {
            prev.stop();
        }

        let socket_path = crate::docker::wsl_bridge::WSL_DOCKER_SOCKET_PATH;
        for attempt in 1..=MAX_STARTUP_PORT_ATTEMPTS {
            let Ok(port) = pick_ephemeral_loopback_port().await else {
                warn!(
                    attempt,
                    "Failed picking ephemeral loopback port for Docker mTLS relay"
                );
                continue;
            };
            let generation = self.next_gen.fetch_add(1, Ordering::AcqRel);
            let session_id = Uuid::new_v4().simple().to_string();
            let script = build_docker_mtls_relay_script(&session_id, port, socket_path);
            let Ok((mut child, child_stdin, endpoint)) =
                spawn_mtls_relay_child(distro, generation, port, &script).await
            else {
                continue;
            };

            if probe_docker_mtls_ready(&mut child, &endpoint).await {
                let cancel = CancellationToken::new();
                spawn_relay_monitor(
                    distro.to_string(),
                    generation,
                    child,
                    child_stdin,
                    cancel.clone(),
                    Some(Arc::clone(&self.active)),
                );
                let handle = PersistentMtlsRelayHandle {
                    distro: distro.to_string(),
                    endpoint: Arc::clone(&endpoint),
                    cancel,
                };
                if let Ok(mut guard) = self.active.lock() {
                    *guard = Some(handle);
                }
                if let Ok(mut guard) = self.retry_after.lock() {
                    *guard = None;
                }
                info!(
                    distro = %distro,
                    port,
                    generation,
                    "Persistent mTLS WSL2 Docker relay ready"
                );
                return Some(endpoint);
            }

            drop(child_stdin);
            reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
            warn!(
                distro = %distro,
                port,
                attempt,
                "Docker mTLS relay probe failed; retrying or falling back"
            );
        }

        if let Ok(mut guard) = self.retry_after.lock() {
            *guard = Some(Instant::now() + MTLS_RECOVERY_BACKOFF);
        }
        None
    }
}

/// Dials the active mTLS endpoint and performs at most one coalesced recovery if the daemon died.
pub async fn dial_or_recover_mtls(
    manager: &DockerMtlsRelayManager,
    distro: &str,
) -> Option<TlsStream<TcpStream>> {
    let ep = if let Some(ep) = manager.current_endpoint() {
        ep
    } else {
        if manager.is_recovery_suppressed(distro) {
            return None;
        }
        manager.ensure_started(distro).await?
    };
    match ep.connect().await {
        Ok(stream) => Some(stream),
        Err(err) => {
            warn!(
                distro = %distro,
                port = ep.port(),
                generation = ep.generation(),
                error = %err,
                "Persistent mTLS relay dial failed; attempting one coalesced recovery"
            );
            manager.invalidate_if_generation(ep.generation());
            let recovered = manager.ensure_started(distro).await?;
            match recovered.connect().await {
                Ok(stream) => Some(stream),
                Err(err2) => {
                    warn!(
                        distro = %distro,
                        port = recovered.port(),
                        error = %err2,
                        "Recovered mTLS relay dial failed; falling back to hardened stdio"
                    );
                    manager.invalidate_if_generation(recovered.generation());
                    None
                }
            }
        }
    }
}

/// Starts a persistent mTLS relay daemon inside `distro` bridging `127.0.0.1:<relay_port>` to
/// `<container_pid>`'s network namespace TCP `127.0.0.1:<container_port>`.
pub async fn start_db_mtls_relay(
    distro: &str,
    container_pid: u32,
    container_port: u16,
) -> Option<PersistentMtlsRelayHandle> {
    let tunnel_id = Uuid::new_v4().simple().to_string();
    for attempt in 1..=MAX_STARTUP_PORT_ATTEMPTS {
        let Ok(relay_port) = pick_ephemeral_loopback_port().await else {
            continue;
        };
        let script =
            build_db_mtls_relay_script(&tunnel_id, container_pid, container_port, relay_port);
        let Ok((mut child, child_stdin, endpoint)) =
            spawn_mtls_relay_child(distro, attempt, relay_port, &script).await
        else {
            continue;
        };

        if probe_db_mtls_ready(&mut child, &endpoint).await {
            let cancel = CancellationToken::new();
            spawn_relay_monitor(
                distro.to_string(),
                attempt,
                child,
                child_stdin,
                cancel.clone(),
                None,
            );
            info!(
                distro = %distro,
                container_pid,
                container_port,
                relay_port,
                "Persistent mTLS DB netns relay ready"
            );
            return Some(PersistentMtlsRelayHandle {
                distro: distro.to_string(),
                endpoint,
                cancel,
            });
        }

        drop(child_stdin);
        reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
        warn!(
            distro = %distro,
            container_pid,
            container_port,
            relay_port,
            attempt,
            "DB mTLS relay probe failed"
        );
    }
    None
}

async fn pick_ephemeral_loopback_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    Ok(listener.local_addr()?.port())
}

async fn spawn_mtls_relay_child(
    distro: &str,
    generation: u64,
    port: u16,
    script: &str,
) -> KeelResult<(Child, tokio::process::ChildStdin, Arc<MtlsRelayEndpoint>)> {
    let material = MtlsMaterial::generate()?;
    let payload = material.stdin_pem_payload();
    let endpoint = Arc::new(MtlsRelayEndpoint::new(
        generation,
        port,
        material.client_config(),
    ));

    let wrapper = build_single_line_wsl_sh_wrapper(script);
    let mut cmd = tokio::process::Command::new("wsl.exe");
    // `--exec` bypasses WSL2's outer default shell so `$VAR` and `$(...)` are not pre-expanded.
    cmd.args(["-d", distro, "-u", "root", "--exec", "sh", "-c", &wrapper])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|err| {
        KeelError::with_detail(
            "MTLS_RELAY_SPAWN_FAILED",
            format!("Failed spawning WSL2 mTLS relay in '{distro}'"),
            err.to_string(),
        )
    })?;

    let Some(mut child_stdin) = child.stdin.take() else {
        reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
        return Err(KeelError::new(
            "MTLS_RELAY_SPAWN_FAILED",
            "Failed capturing stdin of WSL2 mTLS relay",
        ));
    };

    if let Err(err) = child_stdin
        .write_all(payload.expose_secret().as_bytes())
        .await
    {
        drop(child_stdin);
        reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
        return Err(KeelError::with_detail(
            "MTLS_RELAY_BOOTSTRAP_FAILED",
            "Failed writing ephemeral mTLS material to WSL2 relay",
            err.to_string(),
        ));
    }
    if let Err(err) = child_stdin.flush().await {
        drop(child_stdin);
        reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
        return Err(KeelError::with_detail(
            "MTLS_RELAY_BOOTSTRAP_FAILED",
            "Failed flushing ephemeral mTLS material to WSL2 relay",
            err.to_string(),
        ));
    }

    Ok((child, child_stdin, endpoint))
}

async fn probe_docker_mtls_ready(child: &mut Child, endpoint: &MtlsRelayEndpoint) -> bool {
    let deadline = tokio::time::Instant::now() + MTLS_STARTUP_PROBE_TIMEOUT;
    loop {
        if let Ok(Some(_status)) = child.try_wait() {
            return false;
        }
        if let Ok(mut stream) = endpoint.connect().await {
            let ping = b"GET /_ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
            if stream.write_all(ping).await.is_ok() && stream.flush().await.is_ok() {
                let mut buf = [0u8; 32];
                if let Ok(Ok(n)) =
                    tokio::time::timeout(Duration::from_millis(800), stream.read(&mut buf)).await
                {
                    if n >= 7 && buf[..n].starts_with(b"HTTP/1.") {
                        return true;
                    }
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn probe_db_mtls_ready(child: &mut Child, endpoint: &MtlsRelayEndpoint) -> bool {
    let deadline = tokio::time::Instant::now() + MTLS_STARTUP_PROBE_TIMEOUT;
    loop {
        if let Ok(Some(_status)) = child.try_wait() {
            return false;
        }
        if endpoint.connect().await.is_ok() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn spawn_relay_monitor(
    distro: String,
    generation: u64,
    mut child: Child,
    child_stdin: tokio::process::ChildStdin,
    cancel: CancellationToken,
    active_slot: Option<Arc<StdMutex<Option<PersistentMtlsRelayHandle>>>>,
) {
    tokio::spawn(async move {
        let mut stdin_opt = Some(child_stdin);
        tokio::select! {
            () = cancel.cancelled() => {
                debug!(distro = %distro, generation, "Stopping persistent mTLS WSL2 relay");
                drop(stdin_opt.take());
                if tokio::time::timeout(RELAY_GRACEFUL_STOP_TIMEOUT, child.wait())
                    .await
                    .is_err()
                {
                    reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
                }
            }
            wait_res = child.wait() => {
                drop(stdin_opt.take());
                debug!(distro = %distro, generation, ?wait_res, "Persistent mTLS WSL2 relay exited");
                if let Some(slot) = active_slot {
                    if let Ok(mut guard) = slot.lock() {
                        if guard.as_ref().is_some_and(|h| h.endpoint.generation() == generation) {
                            guard.take();
                        }
                    }
                }
                cancel.cancel();
            }
        }
    });
}
