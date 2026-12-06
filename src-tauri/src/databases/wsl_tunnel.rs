use crate::contracts::{KeelError, KeelResult};
use base64::Engine as _;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Maximum concurrent client connections allowed on a single DB container tunnel.
pub const MAX_CONCURRENT_TUNNEL_CONNECTIONS: usize = 64;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Active Windows-hosted loopback TCP listener that forwards each database connection
/// over hidden `wsl.exe ... nsenter -t <pid> -n` (`socat` preferred, `python3` fallback)
/// into the container's netns.
pub struct DbContainerTunnel {
    pub local_port: u16,
    cancel: CancellationToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelBackend {
    Socat,
    Python3,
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

fn probe_tunnel_backend(distro: &str) -> Option<TunnelBackend> {
    let mut cmd = std::process::Command::new("wsl.exe");
    cmd.args([
        "-d",
        distro,
        "-u",
        "root",
        "--",
        "sh",
        "-c",
        "printf 'socat=%s\\npython3=%s\\n' \"$(command -v socat >/dev/null 2>&1 && echo 1 || echo 0)\" \"$(command -v python3 >/dev/null 2>&1 && echo 1 || echo 0)\"",
    ])
    .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut has_socat = false;
    let mut has_python3 = false;
    for line in stdout.lines() {
        if let Some((k, v)) = line.trim().split_once('=') {
            let present = v.trim() == "1";
            if k.trim() == "socat" {
                has_socat = present;
            } else if k.trim() == "python3" {
                has_python3 = present;
            }
        }
    }
    select_tunnel_backend(has_socat, has_python3)
}

impl DbContainerTunnel {
    pub fn stop(&self) {
        self.cancel.cancel();
    }
}

impl Drop for DbContainerTunnel {
    fn drop(&mut self) {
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

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            warn!(distro = %distro, pid = %pid_str, error = %err, "Failed spawning DB netns tunnel process");
            return;
        }
    };

    let Some(mut child_stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return;
    };
    let Some(mut child_stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return;
    };

    let (mut tcp_read, mut tcp_write) = tcp_stream.into_split();
    let to_wsl_handle = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut tcp_read, &mut child_stdin).await;
        let _ = child_stdin.shutdown().await;
    });

    tokio::select! {
        () = cancel.cancelled() => {}
        _ = tokio::io::copy(&mut child_stdout, &mut tcp_write) => {}
    }
    let _ = tcp_write.shutdown().await;
    to_wsl_handle.abort();
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Binds a loopback listener (`127.0.0.1:0`) on Windows and tunnels accepted DB connections
/// into the running container's Linux network namespace via `nsenter -t <container_pid> -n`.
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
    let backend = tokio::task::spawn_blocking(move || probe_tunnel_backend(&distro_for_probe))
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "DB_TUNNEL_ERROR",
                "WSL2 database tunnel probe failed",
                err.to_string(),
            )
        })?
        .ok_or_else(|| {
            KeelError::with_detail(
                "DB_TUNNEL_UNAVAILABLE",
                format!("No supported DB tunnel relay (socat or python3) found inside '{distro}'"),
                "Install socat (e.g. apk add socat) or re-run Keel Setup Wizard to bootstrap keel-wsl.",
            )
        })?;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|err| {
        KeelError::with_detail(
            "DB_TUNNEL_BIND_FAILED",
            "Failed binding loopback DB tunnel port",
            err.to_string(),
        )
    })?;
    let local_port = listener
        .local_addr()
        .map_err(|err| {
            KeelError::with_detail(
                "DB_TUNNEL_BIND_FAILED",
                "Failed reading DB tunnel local port",
                err.to_string(),
            )
        })?
        .port();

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
                            let conn_distro = loop_distro.clone();
                            let conn_pid = loop_pid.clone();
                            let conn_args = tunnel_args.clone();
                            let conn_cancel = loop_cancel.clone();
                            tokio::spawn(handle_tunnel_connection(
                                stream,
                                conn_distro,
                                conn_pid,
                                conn_args,
                                conn_cancel,
                                permit,
                            ));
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

    info!(distro = %distro, pid = container_pid, container_port, local_port, ?backend, "Started WSL2 DB netns tunnel");
    Ok(DbContainerTunnel { local_port, cancel })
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
}
