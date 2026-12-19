use crate::docker::named_pipe_bridge::format_http_503_json;
use crate::docker::wsl_bridge::decode_wsl_output;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::process::Child;
use tokio_util::sync::CancellationToken;
use tracing::warn;

/// Bounded wait for child process reaping after `kill()`.
pub const CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(2);

const MAX_HTTP_HEAD_PEEK_BYTES: usize = 4_096;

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
