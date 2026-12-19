use super::{
    ActivePortForwardHandle, BindForwardOutcome, DirectProbeOutcome, ForwardTarget,
    PortReachabilityProbe, PortRelayFactory, PublishedTcpPort,
};
use crate::docker::mtls_relay::{
    proxy_bidirectional, proxy_raw_stdio_child, start_db_mtls_relay, MtlsRelayEndpoint,
    PersistentMtlsRelayHandle,
};
use crate::docker::wsl_bridge::probe_socat_openssl_support;
use crate::wsl::{config_merge, resolve_wslconfig_path};
use std::future::Future;
use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// Maximum concurrent client connections allowed per forwarded container port.
pub const MAX_CONCURRENT_PORT_FORWARD_CONNECTIONS: usize = 64;

const DIRECT_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Real loopback TCP probe used to skip forwarding when Windows already reaches the container port.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemPortReachabilityProbe;

impl PortReachabilityProbe for SystemPortReachabilityProbe {
    fn probe_loopback_tcp<'a>(
        &'a self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = DirectProbeOutcome> + Send + 'a>> {
        Box::pin(async move {
            let res = tokio::time::timeout(
                DIRECT_PROBE_TIMEOUT,
                TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
            )
            .await;
            if matches!(res, Ok(Ok(_))) {
                DirectProbeOutcome::DirectlyReachable
            } else {
                DirectProbeOutcome::Unreachable
            }
        })
    }
}

/// Builds the direct `wsl.exe --exec` argument vector for relaying a container TCP port via `socat`.
///
/// Uses `--exec` so WSL2 never invokes an intermediate login shell or expands user strings.
pub fn build_wsl_port_relay_exec_args(distro: &str, target: ForwardTarget) -> Vec<String> {
    let mut args = vec![
        String::from("-d"),
        distro.to_string(),
        String::from("-u"),
        String::from("root"),
        String::from("--exec"),
    ];
    match target {
        ForwardTarget::WslHostLoopback { host_port } => {
            args.extend([
                String::from("socat"),
                String::from("STDIO"),
                format!("TCP:127.0.0.1:{host_port}"),
            ]);
        }
        ForwardTarget::ContainerNetns {
            pid,
            container_port,
        } => {
            args.extend([
                String::from("nsenter"),
                String::from("-t"),
                pid.to_string(),
                String::from("-n"),
                String::from("socat"),
                String::from("STDIO"),
                format!("TCP:127.0.0.1:{container_port}"),
            ]);
        }
    }
    args
}

/// Live relay factory preferring `TKT-KEEL-87` persistent mTLS when Windows loopback can dial
/// WSL2 directly, and falling back immediately to `wsl.exe --exec socat STDIO` in `mirrored`
/// mode without `hostAddressLoopback=true`.
#[derive(Debug, Default)]
pub struct WslPortRelayFactory {
    mtls_loopback_ok: StdMutex<Option<bool>>,
}

impl WslPortRelayFactory {
    pub fn new() -> Self {
        Self {
            mtls_loopback_ok: StdMutex::new(None),
        }
    }

    fn mirrored_missing_loopback_on_host() -> bool {
        let Ok(path) = resolve_wslconfig_path() else {
            return false;
        };
        let Ok(content) = std::fs::read_to_string(path) else {
            return false;
        };
        config_merge::inspect_wslconfig_networking(&content).mirrored_missing_loopback()
    }

    async fn try_start_mtls(
        &self,
        distro: &str,
        binding: &PublishedTcpPort,
    ) -> Option<PersistentMtlsRelayHandle> {
        let pid = binding.container_pid.filter(|&p| p > 0)?;
        if Self::mirrored_missing_loopback_on_host() {
            debug!(
                host_port = binding.host_port,
                "Skipping mTLS loopback relay while mirrored mode lacks hostAddressLoopback=true"
            );
            return None;
        }
        if self
            .mtls_loopback_ok
            .lock()
            .is_ok_and(|g| *g == Some(false))
        {
            return None;
        }

        let probe_distro = distro.to_string();
        let has_openssl =
            tokio::task::spawn_blocking(move || probe_socat_openssl_support(&probe_distro))
                .await
                .unwrap_or(false);
        if !has_openssl {
            if let Ok(mut guard) = self.mtls_loopback_ok.lock() {
                *guard = Some(false);
            }
            return None;
        }

        let relay = start_db_mtls_relay(distro, pid, binding.container_port).await;
        if let Ok(mut guard) = self.mtls_loopback_ok.lock() {
            *guard = Some(relay.is_some());
        }
        relay
    }
}

impl PortRelayFactory for WslPortRelayFactory {
    fn bind_forwarder<'a>(
        &'a self,
        distro: &'a str,
        binding: &'a PublishedTcpPort,
    ) -> Pin<Box<dyn Future<Output = BindForwardOutcome> + Send + 'a>> {
        Box::pin(async move {
            let mtls_relay = self.try_start_mtls(distro, binding).await;

            let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, binding.host_port)).await {
                Ok(listener) => listener,
                Err(err) => {
                    if let Some(relay) = mtls_relay {
                        relay.stop();
                    }
                    return match err.kind() {
                        ErrorKind::AddrInUse | ErrorKind::PermissionDenied => {
                            BindForwardOutcome::SkippedPortInUse
                        }
                        _ => BindForwardOutcome::Failed(err.to_string()),
                    };
                }
            };

            let fallback_target = match binding.container_pid.filter(|&p| p > 0) {
                Some(pid) => ForwardTarget::ContainerNetns {
                    pid,
                    container_port: binding.container_port,
                },
                None => ForwardTarget::WslHostLoopback {
                    host_port: binding.host_port,
                },
            };
            let exec_args = build_wsl_port_relay_exec_args(distro, fallback_target);
            let cancel = CancellationToken::new();
            let loop_cancel = cancel.clone();
            let loop_endpoint = mtls_relay.as_ref().map(PersistentMtlsRelayHandle::endpoint);
            let host_port = binding.host_port;
            let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_PORT_FORWARD_CONNECTIONS));

            let accept_task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        () = loop_cancel.cancelled() => break,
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
                                    let conn_args = exec_args.clone();
                                    let conn_ep = loop_endpoint.clone();
                                    tokio::spawn(handle_forwarded_connection(
                                        stream,
                                        conn_ep,
                                        conn_args,
                                        conn_cancel,
                                        permit,
                                    ));
                                }
                                Err(err) => {
                                    warn!(host_port, error = %err, "Port forwarder accept error");
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                }
                            }
                        }
                    }
                }
            });

            BindForwardOutcome::Bound(ActivePortForwardHandle {
                container_id: binding.container_id.clone(),
                host_port: binding.host_port,
                container_port: binding.container_port,
                container_pid: binding.container_pid,
                cancel,
                accept_task,
                mtls_relay,
            })
        })
    }
}

async fn handle_forwarded_connection(
    stream: TcpStream,
    mtls_endpoint: Option<Arc<MtlsRelayEndpoint>>,
    exec_args: Vec<String>,
    cancel: CancellationToken,
    _permit: OwnedSemaphorePermit,
) {
    if cancel.is_cancelled() {
        return;
    }
    let _ = stream.set_nodelay(true);

    if let Some(ep) = mtls_endpoint {
        match ep.connect().await {
            Ok(tls) => {
                proxy_bidirectional(stream, tls, cancel, Duration::ZERO).await;
                return;
            }
            Err(err) => {
                warn!(port = ep.port(), error = %err, "mTLS port forward dial failed; falling back to stdio");
            }
        }
    }

    let mut cmd = tokio::process::Command::new("wsl.exe");
    cmd.args(&exec_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            warn!(error = %err, "Failed spawning wsl.exe port relay process");
            return;
        }
    };

    proxy_raw_stdio_child(stream, child, cancel).await;
}
