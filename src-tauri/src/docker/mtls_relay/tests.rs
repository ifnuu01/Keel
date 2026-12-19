#[cfg(windows)]
use super::daemon::CREATE_NO_WINDOW;
use super::daemon::MTLS_RECOVERY_BACKOFF;
use super::*;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::ServerName;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_util::sync::CancellationToken;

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
    let docker_script = build_docker_mtls_relay_script("sess123", 45123, "/var/run/docker.sock");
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
        *guard = Some(Instant::now() + MTLS_RECOVERY_BACKOFF);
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
            tls.write_all(b"GET /_ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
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
