use crate::contracts::{KeelError, KeelResult};
use crate::docker::mtls_relay::{
    proxy_bidirectional, proxy_raw_stdio_child, start_db_mtls_relay, MtlsRelayEndpoint,
    PersistentMtlsRelayHandle,
};
use crate::docker::wsl_bridge::decode_wsl_output;
use base64::Engine as _;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Maximum concurrent client connections allowed on a single DB container tunnel.
pub const MAX_CONCURRENT_TUNNEL_CONNECTIONS: usize = 64;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Active Windows-hosted loopback TCP listener that forwards database connections
/// into a container's network namespace via a persistent mTLS relay (or hardened `wsl.exe` fallback).
pub struct DbContainerTunnel {
    pub local_port: u16,
    cancel: CancellationToken,
    relay_handle: Option<PersistentMtlsRelayHandle>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelBackend {
    Socat,
    Python3,
}

/// Probed tunnel capabilities inside a WSL2 distro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TunnelCapabilities {
    pub has_socat: bool,
    pub has_socat_openssl: bool,
    pub has_python3: bool,
}

/// Parses `key=1|0` capability lines emitted by the WSL2 DB tunnel capability probe.
pub fn parse_tunnel_capabilities(stdout: &str) -> TunnelCapabilities {
    let mut caps = TunnelCapabilities::default();
    for line in stdout.lines() {
        if let Some((k, v)) = line.trim().split_once('=') {
            let present = v.trim() == "1";
            match k.trim() {
                "socat" => caps.has_socat = present,
                "socat_openssl" => caps.has_socat_openssl = present,
                "python3" => caps.has_python3 = present,
                _ => {}
            }
        }
    }
    caps
}

pub fn select_tunnel_backend(has_socat: bool, has_python3: bool) -> Option<TunnelBackend> {
    if has_socat {
        Some(TunnelBackend::Socat)
    } else if has_python3 {
        Some(TunnelBackend::Python3)
    } else {
        None
    }
}

pub fn build_tunnel_command_args(
    backend: TunnelBackend,
    pid_str: &str,
    container_port: u16,
    python_exec_expr: &str,
) -> Vec<String> {
    let mut args = vec![
        String::from("nsenter"),
        String::from("-t"),
        pid_str.to_string(),
        String::from("-n"),
    ];
    match backend {
        TunnelBackend::Socat => {
            args.push(String::from("socat"));
            args.push(String::from("STDIO"));
            args.push(format!("TCP:127.0.0.1:{container_port}"));
        }
        TunnelBackend::Python3 => {
            args.push(String::from("python3"));
            args.push(String::from("-u"));
            args.push(String::from("-c"));
            args.push(python_exec_expr.to_string());
        }
    }
    args
}

fn probe_tunnel_capabilities(distro: &str) -> TunnelCapabilities {
    let mut cmd = std::process::Command::new("wsl.exe");
    cmd.args([
        "-d",
        distro,
        "-u",
        "root",
        "--",
        "sh",
        "-c",
        concat!(
            "printf 'socat=%s\\n' \"$(command -v socat >/dev/null 2>&1 && echo 1 || echo 0)\"; ",
            "printf 'socat_openssl=%s\\n' \"$( (command -v socat >/dev/null 2>&1 && socat -V 2>/dev/null | grep -q 'WITH_OPENSSL 1') && echo 1 || echo 0 )\"; ",
            "printf 'python3=%s\\n' \"$(command -v python3 >/dev/null 2>&1 && echo 1 || echo 0)\""
        ),
    ])
    .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Ok(output) = cmd.output() else {
        return TunnelCapabilities::default();
    };
    if !output.status.success() {
        return TunnelCapabilities::default();
    }
    let stdout = decode_wsl_output(&output.stdout);
    parse_tunnel_capabilities(&stdout)
}

impl DbContainerTunnel {
    pub fn stop(&self) {
        if let Some(ref relay) = self.relay_handle {
            relay.stop();
        }
        self.cancel.cancel();
    }
}

impl Drop for DbContainerTunnel {
    fn drop(&mut self) {
        if let Some(ref relay) = self.relay_handle {
            relay.stop();
        }
        self.cancel.cancel();
    }
}

/// Fast direct TCP probe against `<host>:<port>` with a tight timeout.
pub async fn is_tcp_directly_reachable(host: &str, port: u16, timeout: Duration) -> bool {
    if port == 0 {
        return false;
    }
    let clean_host = host.trim();
    let target_host = if clean_host.is_empty() || clean_host == "0.0.0.0" {
        "127.0.0.1"
    } else {
        clean_host
    };
    matches!(
        tokio::time::timeout(timeout, TcpStream::connect((target_host, port))).await,
        Ok(Ok(_))
    )
}

/// Generates a full-duplex binary Python 3 stdio-to-TCP relay targeting `127.0.0.1:<target_port>`
/// inside the container's network namespace.
pub fn build_stdio_tcp_relay_script(target_port: u16) -> String {
    format!(
        r#"import os, socket, threading

PORT = {target_port}

def write_all(fd, data):
    view = memoryview(data)
    while view:
        written = os.write(fd, view)
        if written <= 0:
            raise OSError("short stdout write")
        view = view[written:]

sock = socket.create_connection(("127.0.0.1", PORT), 5)
sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

def stdin_to_sock():
    try:
        while True:
            chunk = os.read(0, 65536)
            if not chunk:
                break
            sock.sendall(chunk)
    except OSError:
        pass
    finally:
        try:
            sock.shutdown(socket.SHUT_WR)
        except OSError:
            pass

t = threading.Thread(target=stdin_to_sock, daemon=True)
t.start()
try:
    while True:
        chunk = sock.recv(65536)
        if not chunk:
            break
        write_all(1, chunk)
except OSError:
    pass
finally:
    try:
        sock.close()
    except OSError:
        pass
"#
    )
}

fn validate_distro_name(distro: &str) -> KeelResult<&str> {
    let trimmed = distro.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(KeelError::new("INVALID_INPUT", "Invalid WSL2 distro name"));
    }
    Ok(trimmed)
}

async fn handle_mtls_tunnel_connection(
    tcp_stream: TcpStream,
    endpoint: Arc<MtlsRelayEndpoint>,
    fallback: Option<(String, String, Vec<String>)>,
    cancel: CancellationToken,
    permit: OwnedSemaphorePermit,
) {
    if cancel.is_cancelled() {
        return;
    }

    let _ = tcp_stream.set_nodelay(true);
    match endpoint.connect().await {
        Ok(tls_stream) => {
            proxy_bidirectional(tcp_stream, tls_stream, cancel, Duration::ZERO).await;
        }
        Err(err) => {
            warn!(
                port = endpoint.port(),
                error = %err,
                "Failed dialing persistent DB mTLS relay"
            );
            if let Some((distro, pid_str, tunnel_args)) = fallback {
                handle_tunnel_connection(tcp_stream, distro, pid_str, tunnel_args, cancel, permit)
                    .await;
            }
        }
    }
}

async fn handle_tunnel_connection(
    tcp_stream: TcpStream,
    distro: String,
    pid_str: String,
    tunnel_args: Vec<String>,
    cancel: CancellationToken,
    _permit: OwnedSemaphorePermit,
) {
    if cancel.is_cancelled() {
        return;
    }

    let _ = tcp_stream.set_nodelay(true);

    let mut cmd = tokio::process::Command::new("wsl.exe");
    cmd.args(["-d", &distro, "-u", "root", "--"])
        .args(&tunnel_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            warn!(distro = %distro, pid = %pid_str, error = %err, "Failed spawning DB netns tunnel process");
            return;
        }
    };

    proxy_raw_stdio_child(tcp_stream, child, cancel).await;
}

/// Binds a loopback listener (`127.0.0.1:0`) on Windows and tunnels accepted DB connections
/// into the running container's Linux network namespace via a persistent mTLS relay (preferred)
/// or hardened per-connection `nsenter` fallback.
pub async fn start_container_db_tunnel(
    distro: &str,
    container_pid: u32,
    container_port: u16,
) -> KeelResult<DbContainerTunnel> {
    let distro = validate_distro_name(distro)?.to_string();
    if container_pid == 0 {
        return Err(KeelError::new(
            "INVALID_INPUT",
            "Container PID is 0 (container is not running)",
        ));
    }
    if container_port == 0 {
        return Err(KeelError::new(
            "INVALID_INPUT",
            "Target database container port is 0",
        ));
    }

    let distro_for_probe = distro.clone();
    let caps = tokio::task::spawn_blocking(move || probe_tunnel_capabilities(&distro_for_probe))
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "DB_TUNNEL_ERROR",
                "WSL2 database tunnel probe failed",
                err.to_string(),
            )
        })?;
    let backend = select_tunnel_backend(caps.has_socat, caps.has_python3).ok_or_else(|| {
        KeelError::with_detail(
            "DB_TUNNEL_UNAVAILABLE",
            format!("No supported DB tunnel relay (socat or python3) found inside '{distro}'"),
            "Install socat (e.g. apk add socat) or re-run Keel Setup Wizard to bootstrap keel-wsl.",
        )
    })?;

    let relay_handle = if caps.has_socat_openssl {
        start_db_mtls_relay(&distro, container_pid, container_port).await
    } else {
        None
    };

    let listener = match TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(listener) => listener,
        Err(err) => {
            if let Some(ref relay) = relay_handle {
                relay.stop();
            }
            return Err(KeelError::with_detail(
                "DB_TUNNEL_BIND_FAILED",
                "Failed binding loopback DB tunnel port",
                err.to_string(),
            ));
        }
    };
    let local_port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(err) => {
            if let Some(ref relay) = relay_handle {
                relay.stop();
            }
            return Err(KeelError::with_detail(
                "DB_TUNNEL_BIND_FAILED",
                "Failed reading DB tunnel local port",
                err.to_string(),
            ));
        }
    };

    let python_exec_expr = if backend == TunnelBackend::Python3 {
        let py_script = build_stdio_tcp_relay_script(container_port);
        let py_b64 = base64::engine::general_purpose::STANDARD.encode(py_script.as_bytes());
        format!("import base64;exec(base64.b64decode('{py_b64}'))")
    } else {
        String::new()
    };
    let pid_str = container_pid.to_string();
    let tunnel_args =
        build_tunnel_command_args(backend, &pid_str, container_port, &python_exec_expr);

    let cancel = CancellationToken::new();
    let loop_cancel = cancel.clone();
    let loop_distro = distro.clone();
    let loop_pid = pid_str.clone();
    let loop_endpoint = relay_handle
        .as_ref()
        .map(PersistentMtlsRelayHandle::endpoint);
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_TUNNEL_CONNECTIONS));

    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = loop_cancel.cancelled() => {
                    debug!(distro = %loop_distro, pid = %loop_pid, local_port, "Stopped WSL2 DB container tunnel");
                    break;
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            let permit = tokio::select! {
                                () = loop_cancel.cancelled() => break,
                                acquired = Arc::clone(&semaphore).acquire_owned() => {
                                    match acquired {
                                        Ok(p) => p,
                                        Err(_) => break,
                                    }
                                }
                            };
                            let conn_cancel = loop_cancel.clone();
                            let conn_distro = loop_distro.clone();
                            let conn_pid = loop_pid.clone();
                            let conn_args = tunnel_args.clone();
                            if let Some(ref ep) = loop_endpoint {
                                tokio::spawn(handle_mtls_tunnel_connection(
                                    stream,
                                    Arc::clone(ep),
                                    Some((conn_distro, conn_pid, conn_args)),
                                    conn_cancel,
                                    permit,
                                ));
                            } else {
                                tokio::spawn(handle_tunnel_connection(
                                    stream,
                                    conn_distro,
                                    conn_pid,
                                    conn_args,
                                    conn_cancel,
                                    permit,
                                ));
                            }
                        }
                        Err(err) => {
                            warn!(error = %err, local_port, "DB tunnel accept error");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    });

    let persistent_mtls = relay_handle.is_some();
    info!(
        distro = %distro,
        pid = container_pid,
        container_port,
        local_port,
        ?backend,
        persistent_mtls,
        "Started WSL2 DB netns tunnel"
    );
    Ok(DbContainerTunnel {
        local_port,
        cancel,
        relay_handle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdio_tcp_relay_script_targets_loopback_port_with_write_all() {
        let script = build_stdio_tcp_relay_script(5432);
        assert!(script.contains("PORT = 5432"));
        assert!(script.contains("(\"127.0.0.1\", PORT)"));
        assert!(script.contains("write_all"));
        assert!(script.contains("SHUT_WR"));
        assert!(!script.contains("0.0.0.0"));
    }

    #[tokio::test]
    async fn tunnel_rejects_zero_pid_or_zero_port() {
        let err_pid = start_container_db_tunnel("Ubuntu", 0, 5432)
            .await
            .err()
            .expect("pid 0 should fail");
        assert!(err_pid.message.contains("PID"));

        let err_port = start_container_db_tunnel("Ubuntu", 1234, 0)
            .await
            .err()
            .expect("port 0 should fail");
        assert!(err_port.message.contains("port"));
    }

    #[test]
    fn tunnel_backend_prefers_socat_and_builds_nsenter_args() {
        assert_eq!(
            select_tunnel_backend(true, false),
            Some(TunnelBackend::Socat)
        );
        assert_eq!(
            select_tunnel_backend(true, true),
            Some(TunnelBackend::Socat)
        );
        assert_eq!(
            select_tunnel_backend(false, true),
            Some(TunnelBackend::Python3)
        );
        assert_eq!(select_tunnel_backend(false, false), None);

        assert_eq!(
            build_tunnel_command_args(TunnelBackend::Socat, "3463", 5432, ""),
            vec![
                "nsenter",
                "-t",
                "3463",
                "-n",
                "socat",
                "STDIO",
                "TCP:127.0.0.1:5432"
            ]
        );
        assert_eq!(
            build_tunnel_command_args(TunnelBackend::Python3, "3463", 5432, "print(1)"),
            vec!["nsenter", "-t", "3463", "-n", "python3", "-u", "-c", "print(1)"]
        );
    }

    #[tokio::test]
    async fn tunnel_connection_respects_pre_cancelled_token_and_semaphore_cap() {
        assert_eq!(MAX_CONCURRENT_TUNNEL_CONNECTIONS, 64);

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral test listener");
        let addr = listener.local_addr().expect("listener addr");
        let (accept_res, connect_res) = tokio::join!(listener.accept(), TcpStream::connect(addr));
        let (server_stream, _) = accept_res.expect("accept stream");
        let _client_stream = connect_res.expect("connect stream");

        let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_TUNNEL_CONNECTIONS));
        let permit = semaphore.acquire_owned().await.expect("acquire permit");
        let cancel = CancellationToken::new();
        cancel.cancel();

        tokio::time::timeout(
            Duration::from_secs(1),
            handle_tunnel_connection(
                server_stream,
                "keel-wsl".to_string(),
                "1234".to_string(),
                vec!["nsenter".to_string()],
                cancel,
                permit,
            ),
        )
        .await
        .expect("cancelled tunnel handler must exit immediately");
    }

    #[test]
    fn tunnel_capabilities_parses_socat_openssl_and_prefers_socat() {
        let caps = parse_tunnel_capabilities("socat=1\nsocat_openssl=1\npython3=0\n");
        assert!(caps.has_socat);
        assert!(caps.has_socat_openssl);
        assert!(!caps.has_python3);
        assert_eq!(
            select_tunnel_backend(caps.has_socat, caps.has_python3),
            Some(TunnelBackend::Socat)
        );
    }

    #[tokio::test]
    async fn mtls_db_tunnel_20_concurrent_and_early_disconnect_releases_permits_under_500ms() {
        use crate::docker::mtls_relay::MtlsMaterial;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio_rustls::TlsAcceptor;

        let mat = MtlsMaterial::generate().expect("generate mTLS");
        let acceptor = TlsAcceptor::from(mat.server_config());
        let tls_listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mTLS server");
        let tls_port = tls_listener.local_addr().expect("tls addr").port();

        let tls_server = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = tls_listener.accept().await else {
                    break;
                };
                let acc = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acc.accept(tcp).await {
                        let mut buf = [0u8; 64];
                        while let Ok(n) = tls.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            if &buf[..n] == b"SILENT" {
                                // Stall upstream silently until client disconnects
                                continue;
                            }
                            let _ = tls.write_all(&buf[..n]).await;
                            let _ = tls.flush().await;
                        }
                    }
                });
            }
        });

        let endpoint = Arc::new(MtlsRelayEndpoint::new(1, tls_port, mat.client_config()));
        let local_listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind local DB listener");
        let local_port = local_listener.local_addr().expect("local addr").port();
        let semaphore = Arc::new(Semaphore::new(20));
        let cancel = CancellationToken::new();

        let accept_sem = Arc::clone(&semaphore);
        let accept_cancel = cancel.clone();
        let accept_ep = Arc::clone(&endpoint);
        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = accept_cancel.cancelled() => break,
                    res = local_listener.accept() => {
                        let Ok((stream, _)) = res else {
                            break;
                        };
                        let permit = Arc::clone(&accept_sem).acquire_owned().await.expect("permit");
                        tokio::spawn(handle_mtls_tunnel_connection(
                            stream,
                            Arc::clone(&accept_ep),
                            None,
                            accept_cancel.clone(),
                            permit,
                        ));
                    }
                }
            }
        });

        // 1. 20 concurrent DB tunnel queries
        let mut clients = Vec::new();
        for i in 0..20 {
            clients.push(tokio::spawn(async move {
                let mut stream = TcpStream::connect(("127.0.0.1", local_port))
                    .await
                    .expect("connect local tunnel");
                let msg = format!("SELECT {i}");
                stream.write_all(msg.as_bytes()).await.expect("write");
                let mut buf = vec![0u8; msg.len()];
                stream.read_exact(&mut buf).await.expect("read echo");
                assert_eq!(buf, msg.as_bytes());
            }));
        }
        for c in clients {
            c.await.expect("db client ok");
        }

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(semaphore.available_permits(), 20);

        // 2. Early client disconnect while upstream is silent releases permit in <500ms
        let mut stalled_client = TcpStream::connect(("127.0.0.1", local_port))
            .await
            .expect("connect stalled");
        stalled_client
            .write_all(b"SILENT")
            .await
            .expect("write silent");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(semaphore.available_permits(), 19);

        drop(stalled_client);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while semaphore.available_permits() != 20 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "DB tunnel semaphore permit was not released within 500ms"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        cancel.cancel();
        accept_task.abort();
        tls_server.abort();
    }
}
