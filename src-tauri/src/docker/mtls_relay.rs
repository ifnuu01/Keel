use crate::contracts::{KeelError, KeelResult};
use crate::docker::named_pipe_bridge::format_http_503_json;
use crate::docker::wsl_bridge::{decode_wsl_output, probe_socat_openssl_support};
use base64::Engine as _;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use secrecy::{ExposeSecret as _, SecretString};
use std::net::{IpAddr, Ipv4Addr, TcpListener as StdTcpListener};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::process::Child;
use tokio::sync::Mutex as AsyncMutex;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

/// Ephemeral directory inside WSL2 holding per-session mTLS certificates (`chmod 700`).
pub const WSL_RELAY_DIR: &str = "/run/keel-relay";

/// Bounded wait for child process reaping after `kill()`.
pub const CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(2);

/// Timeout for dialing and completing the mTLS handshake against loopback WSL2 relays.
pub const MTLS_DIAL_TIMEOUT: Duration = Duration::from_secs(2);

const MTLS_STARTUP_PROBE_TIMEOUT: Duration = Duration::from_millis(2_500);
const MTLS_RECOVERY_BACKOFF: Duration = Duration::from_secs(5);
const RELAY_GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_millis(350);
const MAX_HTTP_HEAD_PEEK_BYTES: usize = 4_096;
const MAX_STARTUP_PORT_ATTEMPTS: u64 = 3;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Ephemeral per-boot mTLS PKI material generated in pure Rust on Windows.
///
/// The private server key stays in [`SecretString`] and is delivered exclusively via
/// stdin pipes (never CLI arguments or logs).
pub struct MtlsMaterial {
    ca_cert_pem: String,
    server_cert_pem: String,
    server_key_pem: SecretString,
    client_config: Arc<ClientConfig>,
    #[cfg(test)]
    server_config: Arc<rustls::ServerConfig>,
    #[cfg(test)]
    ca_cert_der: CertificateDer<'static>,
}

impl std::fmt::Debug for MtlsMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MtlsMaterial")
            .field("ca_cert_pem_len", &self.ca_cert_pem.len())
            .field("server_cert_pem_len", &self.server_cert_pem.len())
            .finish_non_exhaustive()
    }
}

impl MtlsMaterial {
    /// Generates a fresh ephemeral ECDSA P-256 CA, server cert (`127.0.0.1` / `localhost`),
    /// and client cert (`keel-windows-client`) with strict `rustls` verification.
    pub fn generate() -> KeelResult<Self> {
        let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|err| {
            KeelError::with_detail(
                "MTLS_KEYGEN_FAILED",
                "Failed generating CA key",
                err.to_string(),
            )
        })?;
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).map_err(|err| {
            KeelError::with_detail(
                "MTLS_CERT_FAILED",
                "Failed building CA params",
                err.to_string(),
            )
        })?;
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let mut ca_dn = DistinguishedName::new();
        ca_dn.push(DnType::CommonName, "Keel Ephemeral Relay CA");
        ca_params.distinguished_name = ca_dn;
        let ca_cert = ca_params.self_signed(&ca_key).map_err(|err| {
            KeelError::with_detail(
                "MTLS_CERT_FAILED",
                "Failed self-signing CA",
                err.to_string(),
            )
        })?;

        let server_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|err| {
            KeelError::with_detail(
                "MTLS_KEYGEN_FAILED",
                "Failed generating server key",
                err.to_string(),
            )
        })?;
        let mut server_params =
            CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
                .map_err(|err| {
                    KeelError::with_detail(
                        "MTLS_CERT_FAILED",
                        "Failed building server cert params",
                        err.to_string(),
                    )
                })?;
        server_params.is_ca = IsCa::NoCa;
        server_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let mut server_dn = DistinguishedName::new();
        server_dn.push(DnType::CommonName, "127.0.0.1");
        server_params.distinguished_name = server_dn;
        let server_cert = server_params
            .signed_by(&server_key, &ca_cert, &ca_key)
            .map_err(|err| {
                KeelError::with_detail(
                    "MTLS_CERT_FAILED",
                    "Failed signing server certificate",
                    err.to_string(),
                )
            })?;

        let client_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|err| {
            KeelError::with_detail(
                "MTLS_KEYGEN_FAILED",
                "Failed generating client key",
                err.to_string(),
            )
        })?;
        let mut client_params = CertificateParams::new(vec!["keel-windows-client".to_string()])
            .map_err(|err| {
                KeelError::with_detail(
                    "MTLS_CERT_FAILED",
                    "Failed building client cert params",
                    err.to_string(),
                )
            })?;
        client_params.is_ca = IsCa::NoCa;
        client_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let mut client_dn = DistinguishedName::new();
        client_dn.push(DnType::CommonName, "keel-windows-client");
        client_params.distinguished_name = client_dn;
        let client_cert = client_params
            .signed_by(&client_key, &ca_cert, &ca_key)
            .map_err(|err| {
                KeelError::with_detail(
                    "MTLS_CERT_FAILED",
                    "Failed signing client certificate",
                    err.to_string(),
                )
            })?;

        let ca_cert_der = CertificateDer::from(ca_cert.der().to_vec());
        let mut root_store = RootCertStore::empty();
        root_store.add(ca_cert_der.clone()).map_err(|err| {
            KeelError::with_detail(
                "MTLS_CONFIG_FAILED",
                "Failed adding ephemeral CA to root store",
                err.to_string(),
            )
        })?;

        let client_cert_der = CertificateDer::from(client_cert.der().to_vec());
        let client_key_der =
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(client_key.serialize_der()));
        let mut client_config = ClientConfig::builder()
            .with_root_certificates(root_store.clone())
            .with_client_auth_cert(vec![client_cert_der], client_key_der)
            .map_err(|err| {
                KeelError::with_detail(
                    "MTLS_CONFIG_FAILED",
                    "Failed configuring mTLS client certificate",
                    err.to_string(),
                )
            })?;
        // socat 1.8.x + OpenSSL 3.3 (verify=1) does not initialize SSL_CTX session_id_context;
        // disabling client resumption prevents AlertReceived(InternalError) on subsequent dials.
        client_config.resumption = rustls::client::Resumption::disabled();

        #[cfg(test)]
        let server_config = {
            let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(root_store))
                .build()
                .map_err(|err| {
                    KeelError::with_detail(
                        "MTLS_CONFIG_FAILED",
                        "Failed building mTLS client verifier",
                        err.to_string(),
                    )
                })?;
            let server_cert_der = CertificateDer::from(server_cert.der().to_vec());
            let server_key_der =
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der()));
            rustls::ServerConfig::builder()
                .with_client_cert_verifier(verifier)
                .with_single_cert(vec![server_cert_der], server_key_der)
                .map_err(|err| {
                    KeelError::with_detail(
                        "MTLS_CONFIG_FAILED",
                        "Failed configuring mTLS server cert",
                        err.to_string(),
                    )
                })?
        };

        Ok(Self {
            ca_cert_pem: ca_cert.pem(),
            server_cert_pem: server_cert.pem(),
            server_key_pem: SecretString::from(server_key.serialize_pem()),
            client_config: Arc::new(client_config),
            #[cfg(test)]
            server_config: Arc::new(server_config),
            #[cfg(test)]
            ca_cert_der,
        })
    }

    /// Returns the client [`ClientConfig`] configured with ephemeral CA trust and client auth.
    pub fn client_config(&self) -> Arc<ClientConfig> {
        Arc::clone(&self.client_config)
    }

    /// Encodes CA cert, server cert, and server private key as three single-line base64 values
    /// suitable for piping over `stdin` to the WSL2 relay bootstrapper.
    pub fn stdin_pem_payload(&self) -> SecretString {
        let b64 = base64::engine::general_purpose::STANDARD;
        let ca = b64.encode(self.ca_cert_pem.as_bytes());
        let cert = b64.encode(self.server_cert_pem.as_bytes());
        let key = b64.encode(self.server_key_pem.expose_secret().as_bytes());
        SecretString::from(format!("{ca}\n{cert}\n{key}\n"))
    }
}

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

/// Dialer handle for an active persistent mTLS relay on `127.0.0.1:<port>`.
#[derive(Clone)]
pub struct MtlsRelayEndpoint {
    generation: u64,
    port: u16,
    connector: TlsConnector,
}

impl std::fmt::Debug for MtlsRelayEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MtlsRelayEndpoint")
            .field("generation", &self.generation)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl MtlsRelayEndpoint {
    /// Creates an mTLS endpoint targeting `127.0.0.1:<port>` for the given relay generation.
    pub fn new(generation: u64, port: u16, client_config: Arc<ClientConfig>) -> Self {
        Self {
            generation,
            port,
            connector: TlsConnector::from(client_config),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Connects to `127.0.0.1:<port>` and performs the mutual TLS handshake within [`MTLS_DIAL_TIMEOUT`].
    pub async fn connect(&self) -> std::io::Result<TlsStream<TcpStream>> {
        let tcp = tokio::time::timeout(
            MTLS_DIAL_TIMEOUT,
            TcpStream::connect(("127.0.0.1", self.port)),
        )
        .await
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "mTLS relay TCP connect timed out",
            )
        })??;
        let _ = tcp.set_nodelay(true);
        let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
        tokio::time::timeout(MTLS_DIAL_TIMEOUT, self.connector.connect(server_name, tcp))
            .await
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "mTLS relay TLS handshake timed out",
                )
            })?
    }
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
    openssl_unavailable_distro: Arc<StdMutex<Option<String>>>,
    retry_after: Arc<StdMutex<Option<std::time::Instant>>>,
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
            .is_ok_and(|g| g.is_some_and(|deadline| std::time::Instant::now() < deadline))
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
        if let Ok(guard) = self.active.lock() {
            if let Some(existing) = guard.as_ref() {
                if existing.distro.eq_ignore_ascii_case(distro) && existing.is_active() {
                    return Some(existing.endpoint());
                }
            }
        }

        let _setup_guard = self.start_lock.lock().await;

        if let Ok(guard) = self.active.lock() {
            if let Some(existing) = guard.as_ref() {
                if existing.distro.eq_ignore_ascii_case(distro) && existing.is_active() {
                    return Some(existing.endpoint());
                }
            }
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
            let Ok(port) = pick_ephemeral_loopback_port() else {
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
            *guard = Some(std::time::Instant::now() + MTLS_RECOVERY_BACKOFF);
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
        let Ok(relay_port) = pick_ephemeral_loopback_port() else {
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

fn pick_ephemeral_loopback_port() -> std::io::Result<u16> {
    let listener = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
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

/// Force-kills `child` and waits up to `timeout` so exited processes are reaped cleanly.
pub async fn reap_child_bounded(child: &mut Child, timeout: Duration) {
    let _ = child.kill().await;
    let _ = tokio::time::timeout(timeout, child.wait()).await;
}

/// Result of inspecting the initial upstream bytes from an HTTP stdio relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamHeadVerdict {
    ValidHttp(Vec<u8>),
    CorruptedBanner(String),
    EmptyEof,
}

fn sanitize_banner_reason(decoded: &str) -> String {
    let collapsed = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return "WSL2 Docker relay returned non-HTTP output".to_string();
    }
    let truncated: String = trimmed.chars().take(200).collect();
    truncated
}

/// Validates initial upstream bytes from a `wsl.exe` stdio relay before forwarding to a Docker client.
///
/// Rejects UTF-16LE BOMs, NUL bytes inside the HTTP status line, empty EOF, and non-HTTP banners
/// while preserving valid `HTTP/...` responses whose binary bodies may contain NUL bytes.
pub fn classify_initial_http_bytes(bytes: &[u8]) -> UpstreamHeadVerdict {
    if bytes.is_empty() {
        return UpstreamHeadVerdict::EmptyEof;
    }

    let status_line_end = bytes
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or_else(|| bytes.len().min(64));
    let head_slice = &bytes[..status_line_end];

    if bytes.starts_with(&[0xFF, 0xFE]) || head_slice.contains(&0x00) {
        let decoded = decode_wsl_output(bytes);
        return UpstreamHeadVerdict::CorruptedBanner(sanitize_banner_reason(&decoded));
    }

    if bytes.starts_with(b"HTTP/") {
        UpstreamHeadVerdict::ValidHttp(bytes.to_vec())
    } else {
        let decoded = decode_wsl_output(bytes);
        UpstreamHeadVerdict::CorruptedBanner(sanitize_banner_reason(&decoded))
    }
}

/// Reads the opening bytes from an HTTP stdio stream and classifies them with [`classify_initial_http_bytes`].
pub async fn read_and_validate_http_head<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<UpstreamHeadVerdict> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];

    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            return Ok(classify_initial_http_bytes(&buf));
        }

        let remaining = MAX_HTTP_HEAD_PEEK_BYTES.saturating_sub(buf.len());
        let take = n.min(remaining);
        buf.extend_from_slice(&chunk[..take]);

        if buf.starts_with(&[0xFF, 0xFE])
            || (!buf.starts_with(b"HTTP/") && (buf.contains(&0x00) || buf.len() >= 5))
        {
            let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(40);
            while buf.len() < MAX_HTTP_HEAD_PEEK_BYTES {
                let left = drain_deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                match tokio::time::timeout(left, reader.read(&mut chunk)).await {
                    Ok(Ok(0) | Err(_)) | Err(_) => break,
                    Ok(Ok(extra)) => {
                        let room = MAX_HTTP_HEAD_PEEK_BYTES.saturating_sub(buf.len());
                        buf.extend_from_slice(&chunk[..extra.min(room)]);
                    }
                }
            }
            return Ok(classify_initial_http_bytes(&buf));
        }

        if buf.len() >= 5 || buf.len() >= MAX_HTTP_HEAD_PEEK_BYTES {
            return Ok(classify_initial_http_bytes(&buf));
        }
    }
}

/// Copies bytes bidirectionally between `client` and `upstream`, exiting immediately when
/// `cancel` fires, `upstream` closes, or `client` errors/drops (bounded by `half_close_grace`
/// on clean client EOF).
pub async fn proxy_bidirectional<C, U>(
    client: C,
    upstream: U,
    cancel: CancellationToken,
    half_close_grace: Duration,
) where
    C: AsyncRead + AsyncWrite + Unpin,
    U: AsyncRead + AsyncWrite + Unpin,
{
    let (mut c_read, mut c_write) = tokio::io::split(client);
    let (mut u_read, mut u_write) = tokio::io::split(upstream);

    let c_to_u = async {
        let res = tokio::io::copy(&mut c_read, &mut u_write).await;
        let _ = u_write.shutdown().await;
        res
    };

    let u_to_c = async {
        let _ = tokio::io::copy(&mut u_read, &mut c_write).await;
        let _ = c_write.flush().await;
        let _ = c_write.shutdown().await;
    };

    tokio::pin!(u_to_c);

    tokio::select! {
        () = cancel.cancelled() => {}
        () = &mut u_to_c => {}
        c_res = c_to_u => {
            if c_res.is_ok() && !half_close_grace.is_zero() {
                tokio::select! {
                    () = cancel.cancelled() => {}
                    _ = tokio::time::timeout(half_close_grace, &mut u_to_c) => {}
                }
            }
        }
    }
}

/// Proxies an HTTP stream whose upstream (`wsl.exe` stdio) may emit UTF-16LE errors or exit early,
/// substituting a clean Docker-compatible HTTP 503 JSON response when invalid bytes are detected.
pub async fn proxy_http_stream_with_head_guard<C, UR, UW>(
    client: C,
    mut upstream_read: UR,
    mut upstream_write: UW,
    cancel: CancellationToken,
    half_close_grace: Duration,
) where
    C: AsyncRead + AsyncWrite + Unpin,
    UR: AsyncRead + Unpin,
    UW: AsyncWrite + Unpin,
{
    let (mut c_read, mut c_write) = tokio::io::split(client);

    let c_to_u = async {
        let res = tokio::io::copy(&mut c_read, &mut upstream_write).await;
        let _ = upstream_write.shutdown().await;
        res
    };
    tokio::pin!(c_to_u);

    let mut client_done = false;
    let head_result = tokio::select! {
        () = cancel.cancelled() => return,
        res = read_and_validate_http_head(&mut upstream_read) => res,
        c_res = &mut c_to_u => {
            client_done = true;
            if c_res.is_err() || half_close_grace.is_zero() {
                return;
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                timed = tokio::time::timeout(half_close_grace, read_and_validate_http_head(&mut upstream_read)) => {
                    let Ok(inner) = timed else {
                        return;
                    };
                    inner
                }
            }
        }
    };

    match head_result {
        Ok(UpstreamHeadVerdict::ValidHttp(prefix)) => {
            if c_write.write_all(&prefix).await.is_err() || c_write.flush().await.is_err() {
                return;
            }

            let u_to_c = async {
                let _ = tokio::io::copy(&mut upstream_read, &mut c_write).await;
                let _ = c_write.flush().await;
                let _ = c_write.shutdown().await;
            };
            tokio::pin!(u_to_c);

            if client_done {
                tokio::select! {
                    () = cancel.cancelled() => {}
                    _ = tokio::time::timeout(half_close_grace, &mut u_to_c) => {}
                }
            } else {
                tokio::select! {
                    () = cancel.cancelled() => {}
                    () = &mut u_to_c => {}
                    c_res = &mut c_to_u => {
                        if c_res.is_ok() && !half_close_grace.is_zero() {
                            tokio::select! {
                                () = cancel.cancelled() => {}
                                _ = tokio::time::timeout(half_close_grace, &mut u_to_c) => {}
                            }
                        }
                    }
                }
            }
        }
        Ok(UpstreamHeadVerdict::CorruptedBanner(reason)) => {
            warn!(reason = %reason, "Intercepted corrupted WSL2 stdio output before forwarding to client");
            let payload = format_http_503_json(&reason);
            let _ = c_write.write_all(payload.as_bytes()).await;
            let _ = c_write.flush().await;
            let _ = c_write.shutdown().await;
        }
        Ok(UpstreamHeadVerdict::EmptyEof) => {
            warn!("WSL2 Docker stdio relay exited with empty output before sending HTTP status");
            let payload =
                format_http_503_json("WSL2 Docker relay exited before sending an HTTP response");
            let _ = c_write.write_all(payload.as_bytes()).await;
            let _ = c_write.flush().await;
            let _ = c_write.shutdown().await;
        }
        Err(err) => {
            warn!(error = %err, "WSL2 Docker stdio relay read error before HTTP headers");
            let payload = format_http_503_json(&format!("WSL2 Docker relay read error: {err}"));
            let _ = c_write.write_all(payload.as_bytes()).await;
            let _ = c_write.flush().await;
            let _ = c_write.shutdown().await;
        }
    }
}

/// Proxies an HTTP client against a spawned `wsl.exe` fallback `Child` with UTF-16LE banner
/// interception, bidirectional disconnect cleanup, and bounded child reaping.
pub async fn proxy_http_stdio_fallback<C>(
    client: C,
    mut child: Child,
    cancel: CancellationToken,
    half_close_grace: Duration,
) where
    C: AsyncRead + AsyncWrite + Unpin,
{
    let Some(child_stdin) = child.stdin.take() else {
        let mut client = client;
        let payload = format_http_503_json("WSL2 Docker relay stdin unavailable");
        let _ = client.write_all(payload.as_bytes()).await;
        let _ = client.flush().await;
        let _ = client.shutdown().await;
        reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
        return;
    };
    let Some(child_stdout) = child.stdout.take() else {
        let mut client = client;
        let payload = format_http_503_json("WSL2 Docker relay stdout unavailable");
        let _ = client.write_all(payload.as_bytes()).await;
        let _ = client.flush().await;
        let _ = client.shutdown().await;
        reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
        return;
    };

    proxy_http_stream_with_head_guard(client, child_stdout, child_stdin, cancel, half_close_grace)
        .await;
    reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
}

/// Proxies a raw binary stream (such as a DB netns tunnel) against a spawned `wsl.exe` `Child`
/// with bidirectional disconnect cleanup and bounded child reaping.
pub async fn proxy_raw_stdio_child<C>(client: C, mut child: Child, cancel: CancellationToken)
where
    C: AsyncRead + AsyncWrite + Unpin,
{
    let Some(mut child_stdin) = child.stdin.take() else {
        reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
        return;
    };
    let Some(mut child_stdout) = child.stdout.take() else {
        reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
        return;
    };

    let (mut c_read, mut c_write) = tokio::io::split(client);

    let c_to_u = async {
        let _ = tokio::io::copy(&mut c_read, &mut child_stdin).await;
        let _ = child_stdin.shutdown().await;
    };
    let u_to_c = async {
        let _ = tokio::io::copy(&mut child_stdout, &mut c_write).await;
        let _ = c_write.flush().await;
        let _ = c_write.shutdown().await;
    };

    tokio::select! {
        () = cancel.cancelled() => {}
        () = c_to_u => {}
        () = u_to_c => {}
    }

    reap_child_bounded(&mut child, CHILD_REAP_TIMEOUT).await;
}

#[cfg(test)]
impl MtlsMaterial {
    pub(crate) fn server_config(&self) -> Arc<rustls::ServerConfig> {
        Arc::clone(&self.server_config)
    }

    pub(crate) fn ca_cert_der(&self) -> CertificateDer<'static> {
        self.ca_cert_der.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    fn encode_utf16le_no_bom(text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() * 2);
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[tokio::test]
    async fn mtls_material_accepts_valid_client_and_rejects_plaintext_nocert_and_wrong_ca() {
        let mat = MtlsMaterial::generate().expect("generate ephemeral mTLS material");
        let acceptor = TlsAcceptor::from(mat.server_config());

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mTLS test server");
        let port = listener.local_addr().expect("addr").port();

        let server_task = tokio::spawn(async move {
            for _ in 0..4 {
                let (tcp, _) = listener.accept().await.expect("accept");
                let acc = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acc.accept(tcp).await {
                        let mut buf = [0u8; 32];
                        if let Ok(n) = tls.read(&mut buf).await {
                            let _ = tls.write_all(&buf[..n]).await;
                            let _ = tls.flush().await;
                        }
                    }
                });
            }
        });

        // 1. Valid mTLS client succeeds
        let endpoint = MtlsRelayEndpoint::new(1, port, mat.client_config());
        let mut valid = endpoint.connect().await.expect("valid mTLS must succeed");
        valid.write_all(b"ping").await.expect("write");
        valid.flush().await.expect("flush");
        let mut echo = [0u8; 4];
        valid.read_exact(&mut echo).await.expect("read");
        assert_eq!(&echo, b"ping");
        drop(valid);

        // 2. Plaintext TCP client fails (never exposes unauthenticated loopback HTTP)
        let mut plain = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("tcp connect");
        plain
            .write_all(b"GET /_ping HTTP/1.1\r\n\r\n")
            .await
            .expect("write plaintext");
        let mut plain_buf = Vec::new();
        let plain_res = plain.read_to_end(&mut plain_buf).await;
        assert!(
            plain_res.is_err() || plain_buf.is_empty() || plain_buf.first() == Some(&0x15),
            "plaintext connection must be rejected with TLS alert or disconnect"
        );
        drop(plain);

        // 3. TLS client WITHOUT client certificate is rejected
        let mut roots = RootCertStore::empty();
        roots.add(mat.ca_cert_der()).expect("add ca");
        let no_auth_cfg = Arc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let no_auth_connector = TlsConnector::from(no_auth_cfg);
        let tcp_no_auth = TcpStream::connect(("127.0.0.1", port)).await.expect("tcp");
        let server_name = ServerName::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST).into());
        let mut no_auth_tls = no_auth_connector
            .connect(server_name, tcp_no_auth)
            .await
            .expect("TLS 1.3 handshake may defer client cert alert until first read");
        let _ = no_auth_tls.write_all(b"GET /_ping").await;
        let mut no_auth_buf = [0u8; 16];
        let read_res = no_auth_tls.read(&mut no_auth_buf).await;
        assert!(read_res.is_err() || matches!(read_res, Ok(0)));
        drop(no_auth_tls);

        // 4. Client from a DIFFERENT ephemeral CA is rejected
        let other_mat = MtlsMaterial::generate().expect("other material");
        let other_endpoint = MtlsRelayEndpoint::new(2, port, other_mat.client_config());
        assert!(other_endpoint.connect().await.is_err());

        server_task.abort();
    }

    #[test]
    fn classify_initial_http_bytes_detects_utf16le_empty_and_preserves_binary_http_body() {
        assert_eq!(
            classify_initial_http_bytes(b""),
            UpstreamHeadVerdict::EmptyEof
        );

        let wsl_err = b"\x00o\x00p\x00e\x00r\x00a\x00t\x00i\x00o\x00n\x00";
        match classify_initial_http_bytes(wsl_err) {
            UpstreamHeadVerdict::CorruptedBanner(msg) => {
                assert!(msg.contains("operation"), "decoded message was: {msg}");
            }
            other => panic!("expected CorruptedBanner, got {other:?}"),
        }

        let mut bom_banner = vec![0xFF, 0xFE];
        bom_banner.extend_from_slice(&encode_utf16le_no_bom("The operation timed out."));
        match classify_initial_http_bytes(&bom_banner) {
            UpstreamHeadVerdict::CorruptedBanner(msg) => {
                assert!(msg.contains("operation timed out"), "got: {msg}");
            }
            other => panic!("expected CorruptedBanner, got {other:?}"),
        }

        let valid_binary = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n\x00\x01\x02\x03";
        assert_eq!(
            classify_initial_http_bytes(valid_binary),
            UpstreamHeadVerdict::ValidHttp(valid_binary.to_vec())
        );
    }

    #[tokio::test]
    async fn http_head_guard_returns_503_json_on_utf16le_banner_and_empty_eof() {
        // Case 1: UTF-16LE banner
        let (mut client_side, pipe_side) = tokio::io::duplex(4096);
        let (mut up_write, up_read) = tokio::io::duplex(4096);
        let (_req_read, req_write) = tokio::io::duplex(4096);

        let banner = encode_utf16le_no_bom("wsl: operation timed out");
        up_write.write_all(&banner).await.expect("write banner");
        drop(up_write);

        let cancel = CancellationToken::new();
        let proxy_task = tokio::spawn(proxy_http_stream_with_head_guard(
            pipe_side,
            up_read,
            req_write,
            cancel,
            Duration::ZERO,
        ));

        client_side
            .write_all(b"GET /_ping HTTP/1.1\r\n\r\n")
            .await
            .expect("write req");
        let mut resp = Vec::new();
        client_side.read_to_end(&mut resp).await.expect("read 503");
        let text = String::from_utf8(resp).expect("utf8");
        assert!(text.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
        assert!(text.contains("operation timed out"), "got: {text}");
        proxy_task.await.expect("proxy finishes");

        // Case 2: Empty EOF
        let (mut client2, pipe2) = tokio::io::duplex(4096);
        let (up_write2, up_read2) = tokio::io::duplex(4096);
        drop(up_write2);
        let (_req_r2, req_w2) = tokio::io::duplex(4096);
        let cancel2 = CancellationToken::new();
        let proxy_task2 = tokio::spawn(proxy_http_stream_with_head_guard(
            pipe2,
            up_read2,
            req_w2,
            cancel2,
            Duration::ZERO,
        ));
        let mut resp2 = Vec::new();
        client2.read_to_end(&mut resp2).await.expect("read 503 eof");
        let text2 = String::from_utf8(resp2).expect("utf8");
        assert!(text2.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
        assert!(text2.contains("exited before sending"));
        proxy_task2.await.expect("proxy2 finishes");
    }

    #[tokio::test]
    async fn bidirectional_proxy_exits_under_500ms_when_client_drops_early() {
        let (client, server_client_end) = tokio::io::duplex(4096);
        let (_upstream_stalled_forever, server_upstream_end) = tokio::io::duplex(4096);
        let cancel = CancellationToken::new();

        let task = tokio::spawn(proxy_bidirectional(
            server_client_end,
            server_upstream_end,
            cancel,
            Duration::ZERO,
        ));

        drop(client);
        tokio::time::timeout(Duration::from_millis(500), task)
            .await
            .expect("proxy must exit in <500ms when client drops")
            .expect("join ok");
    }

    #[test]
    fn relay_scripts_enforce_loopback_chmod_600_verify_1_and_cleanup_trap() {
        let docker_script =
            build_docker_mtls_relay_script("sess123", 45123, "/var/run/docker.sock");
        assert!(docker_script.contains("umask 077"));
        assert!(docker_script.contains("chmod 700"));
        assert!(docker_script.contains("chmod 600"));
        assert!(docker_script.contains("SESSION_DIR=\"$RELAY_DIR/docker-sess123\""));
        assert!(docker_script.contains("rm -rf \"$RELAY_DIR\"/docker-*"));
        assert!(docker_script.contains("exec 3<&0"));
        assert!(docker_script.contains("<&3"));
        assert!(docker_script.contains("3<&-"));
        assert!(docker_script.contains("bind=127.0.0.1"));
        assert!(docker_script.contains("verify=1"));
        assert!(docker_script.contains("trap cleanup EXIT INT TERM HUP"));
        assert!(docker_script.contains("UNIX-CONNECT:/var/run/docker.sock"));
        assert!(!docker_script.contains("BEGIN PRIVATE KEY"));
        assert!(!docker_script.contains('\r'));

        let wrapper = build_single_line_wsl_sh_wrapper(&docker_script);
        assert!(!wrapper.contains('\n'));
        assert!(!wrapper.contains('\r'));
        assert!(wrapper.contains("base64 -d"));

        let db_script = build_db_mtls_relay_script("abc123", 4242, 5432, 45124);
        assert!(db_script.contains("umask 077"));
        assert!(db_script.contains("chmod 600"));
        assert!(db_script.contains("exec 3<&0"));
        assert!(db_script.contains("<&3"));
        assert!(db_script.contains("3<&-"));
        assert!(db_script.contains("nsenter -t 4242 -n"));
        assert!(db_script.contains("mode=600"));
        assert!(db_script.contains("TCP:127.0.0.1:5432"));
        assert!(db_script.contains("bind=127.0.0.1"));
        assert!(db_script.contains("verify=1"));
        assert!(db_script.contains("trap cleanup EXIT INT TERM HUP"));
        assert!(!db_script.contains('\r'));
    }

    #[tokio::test]
    async fn read_and_validate_http_head_captures_chunked_ascii_error_banner() {
        let (mut writer, mut reader) = tokio::io::duplex(4096);
        let write_task = tokio::spawn(async move {
            writer.write_all(b"wsl: ").await.expect("write chunk 1");
            writer.flush().await.expect("flush 1");
            tokio::time::sleep(Duration::from_millis(10)).await;
            writer
                .write_all(b"distro failed to start")
                .await
                .expect("write chunk 2");
            writer.flush().await.expect("flush 2");
        });

        let verdict = read_and_validate_http_head(&mut reader)
            .await
            .expect("read head");
        write_task.await.expect("writer finishes");

        match verdict {
            UpstreamHeadVerdict::CorruptedBanner(msg) => {
                assert!(
                    msg.contains("wsl: distro failed to start"),
                    "expected full ASCII banner, got: {msg}"
                );
            }
            other => panic!("expected CorruptedBanner, got {other:?}"),
        }
    }

    #[test]
    fn relay_manager_recovery_suppression_tracks_backoff_and_clears_on_stop() {
        let mgr = DockerMtlsRelayManager::new();
        assert!(!mgr.is_recovery_suppressed("keel-wsl"));

        if let Ok(mut guard) = mgr.retry_after.lock() {
            *guard = Some(std::time::Instant::now() + MTLS_RECOVERY_BACKOFF);
        }
        assert!(mgr.is_recovery_suppressed("keel-wsl"));

        mgr.stop();
        assert!(!mgr.is_recovery_suppressed("keel-wsl"));

        if let Ok(mut guard) = mgr.openssl_unavailable_distro.lock() {
            *guard = Some("keel-wsl".to_string());
        }
        assert!(mgr.is_recovery_suppressed("keel-wsl"));
        assert!(!mgr.is_recovery_suppressed("other-distro"));

        mgr.stop();
        assert!(!mgr.is_recovery_suppressed("keel-wsl"));
    }

    #[tokio::test]
    #[ignore = "requires local keel-wsl distro"]
    async fn live_keel_wsl_mtls_relay_roundtrip_and_cleanup() {
        use crate::contracts::EngineMode;
        use crate::docker::wsl_bridge::ensure_wsl_dockerd_ready;
        use crate::wsl::supervisor::WslKeepaliveSupervisor;

        let supervisor = WslKeepaliveSupervisor::new();
        supervisor
            .start("keel-wsl")
            .expect("start keepalive for keel-wsl");
        ensure_wsl_dockerd_ready("keel-wsl", EngineMode::KeelIsolated)
            .await
            .expect("keel-wsl dockerd ready");

        let has_openssl = crate::docker::wsl_bridge::probe_socat_openssl_support("keel-wsl");
        assert!(has_openssl, "probe_socat_openssl_support returned false");

        let manager = DockerMtlsRelayManager::new();
        let endpoint = manager
            .ensure_started("keel-wsl")
            .await
            .expect("keel-wsl persistent mTLS relay must start");
        let port = endpoint.port();

        // 1. Plaintext TCP without client cert must be rejected by socat verify=1
        let mut plain = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect plaintext");
        let _ = plain
            .write_all(b"GET /_ping HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await;
        let mut plain_buf = Vec::new();
        let plain_res =
            tokio::time::timeout(Duration::from_secs(2), plain.read_to_end(&mut plain_buf)).await;
        if let Ok(Ok(n)) = plain_res {
            assert!(
                n == 0 || plain_buf.first() == Some(&0x15),
                "socat must reject unauthenticated TCP without HTTP response"
            );
        }
        drop(plain);

        // 2. 20 parallel Docker /_ping requests over single persistent mTLS relay
        let mut tasks = Vec::new();
        for _ in 0..20 {
            let ep = Arc::clone(&endpoint);
            tasks.push(tokio::spawn(async move {
                let mut tls = ep.connect().await.expect("dial mTLS relay");
                tls.write_all(
                    b"GET /_ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                )
                .await
                .expect("write ping");
                tls.flush().await.expect("flush ping");
                let mut resp = Vec::new();
                tls.read_to_end(&mut resp).await.expect("read ping");
                let text = String::from_utf8_lossy(&resp);
                assert!(text.starts_with("HTTP/1.1 200 OK"), "got: {text}");
                assert!(text.contains("OK"));
            }));
        }
        for t in tasks {
            t.await.expect("parallel ping succeeds");
        }

        // 3. Stop relay and verify ephemeral cert cleanup in /run/keel-relay/docker-*
        manager.stop();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut check_cmd = tokio::process::Command::new("wsl.exe");
        check_cmd.args([
            "-d",
            "keel-wsl",
            "-u",
            "root",
            "--",
            "sh",
            "-c",
            "find /run/keel-relay -name '*.key' 2>/dev/null | grep -q . && echo DIRTY || echo CLEAN",
        ]);
        #[cfg(windows)]
        check_cmd.creation_flags(CREATE_NO_WINDOW);
        let out = check_cmd.output().await.expect("check cleanup");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("CLEAN"), "expected CLEAN, got: {stdout}");

        supervisor.stop_and_terminate(Some("keel-wsl")).await;
    }
}
