use crate::contracts::{EngineMode, KeelError, KeelResult};
use crate::docker::mtls_relay::{
    build_single_line_wsl_sh_wrapper, dial_or_recover_mtls, proxy_bidirectional,
    proxy_http_stdio_fallback, DockerMtlsRelayManager,
};
use crate::docker::named_pipe_bridge::format_http_503_json;
use crate::state::KEEL_WSL_DISTRO;
use crate::wsl::{build_hidden_command, decode_windows_output};
use base64::Engine as _;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpListener, TcpStream as AsyncTcpStream};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// Fixed Windows loopback port for Keel's Docker Engine TCP-to-WSL2-stdio bridge.
pub const WSL_BRIDGE_PORT: u16 = 23750;

/// Default loopback HTTP base URL exposed by the Windows-hosted WSL2 Docker bridge.
pub const WSL_BRIDGE_URL: &str = "http://127.0.0.1:23750";

/// Default Docker daemon Unix socket path inside WSL2 distros.
pub const WSL_DOCKER_SOCKET_PATH: &str = "/var/run/docker.sock";

/// Sentinel file inside WSL2 telling the supervised `dockerd` loop to exit cleanly.
pub const WSL_DOCKERD_STOP_SENTINEL: &str = "/run/keel-dockerd.stop";

/// PID file for the lightweight POSIX `sh` loop supervising `dockerd`.
pub const WSL_DOCKERD_SUPERVISOR_PID: &str = "/run/keel-dockerd-supervisor.pid";

/// Timeout for `wsl.exe -l -v` distro discovery calls.
pub const WSL_LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for per-distro capability probe calls.
pub const WSL_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for `dockerd` launch & socket readiness.
pub const WSL_DOCKERD_START_TIMEOUT: Duration = Duration::from_secs(15);

/// Timeout for `wsl.exe --terminate <distro>` recovery/stop calls.
pub const WSL_TERMINATE_TIMEOUT: Duration = Duration::from_secs(10);

/// Upper bound for a clean `dockerd` shutdown (the in-distro script itself waits up to 20 s).
pub const WSL_DOCKERD_STOP_TIMEOUT: Duration = Duration::from_secs(25);

/// Maximum concurrent client connections allowed on the loopback HTTP fallback bridge.
pub const MAX_CONCURRENT_BRIDGE_CONNECTIONS: usize = 64;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Parsed entry from `wsl.exe -l -v`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslDistroInfo {
    pub name: String,
    pub state: String,
    pub version: u32,
    pub is_default: bool,
}

impl WslDistroInfo {
    pub fn is_running(&self) -> bool {
        self.state.eq_ignore_ascii_case("Running")
    }

    pub fn is_wsl2(&self) -> bool {
        self.version == 2
    }
}

/// Relay binary used inside WSL2 to bridge `wsl.exe` stdio to `/var/run/docker.sock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayBackend {
    /// Minimal `socat STDIO UNIX-CONNECT:/var/run/docker.sock` (~400 KB, zero Python dependency).
    Socat,
    /// Legacy Python 3 `AF_UNIX` stdio relay (only permitted as fallback in [`EngineMode::Auto`]).
    Python3,
}

/// Probed runtime binaries inside a WSL2 distro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DistroCapabilities {
    pub has_dockerd: bool,
    pub has_socat: bool,
    pub has_socat_openssl: bool,
    pub has_python3: bool,
}

/// Structured outcome of WSL2 distro discovery so callers never confuse
/// a missing distro with a hung or incomplete distro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistroDiscoveryOutcome {
    Ready(String),
    Unresponsive {
        distro: String,
        reason: String,
    },
    MissingCapabilities {
        distro: String,
        caps: DistroCapabilities,
    },
    NotProvisioned,
    /// `wsl.exe -l -v` itself failed, so nothing is known about the installed distros.
    ListFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CapabilityProbeResult {
    Ready(DistroCapabilities),
    Unresponsive(String),
}

trait WslDiscoveryRunner: Send + Sync {
    fn list_distros<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

    fn probe_distro<'a>(
        &'a self,
        distro: &'a str,
    ) -> Pin<Box<dyn Future<Output = CapabilityProbeResult> + Send + 'a>>;
}

struct RealWslDiscoveryRunner;

impl WslDiscoveryRunner for RealWslDiscoveryRunner {
    fn list_distros<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let mut cmd = tokio::process::Command::new("wsl.exe");
            cmd.args(["-l", "-v"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);

            match tokio::time::timeout(WSL_LIST_TIMEOUT, cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => Ok(decode_wsl_output(&out.stdout)),
                Ok(Ok(out)) => {
                    let stderr = decode_wsl_output(&out.stderr);
                    Err(format!(
                        "wsl.exe -l -v exited with {:?}: {}",
                        out.status.code(),
                        stderr.trim()
                    ))
                }
                Ok(Err(err)) => Err(format!("wsl.exe unavailable: {err}")),
                Err(_) => Err(format!(
                    "wsl.exe -l -v timed out after {}s",
                    WSL_LIST_TIMEOUT.as_secs()
                )),
            }
        })
    }

    fn probe_distro<'a>(
        &'a self,
        distro: &'a str,
    ) -> Pin<Box<dyn Future<Output = CapabilityProbeResult> + Send + 'a>> {
        Box::pin(async move { probe_distro_capabilities_async(distro).await })
    }
}

struct ActiveWslBridge {
    distro: String,
    port: u16,
    url: String,
    backend: RelayBackend,
    cancel: CancellationToken,
    relay: Option<Arc<DockerMtlsRelayManager>>,
}

static BRIDGE_SETUP_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
static ACTIVE_BRIDGE: OnceLock<StdMutex<Option<ActiveWslBridge>>> = OnceLock::new();
static ACTIVE_DOCKERD_DISTRO: OnceLock<StdMutex<Option<String>>> = OnceLock::new();

fn bridge_setup_lock() -> &'static AsyncMutex<()> {
    BRIDGE_SETUP_LOCK.get_or_init(|| AsyncMutex::new(()))
}

fn active_bridge_slot() -> &'static StdMutex<Option<ActiveWslBridge>> {
    ACTIVE_BRIDGE.get_or_init(|| StdMutex::new(None))
}

fn active_dockerd_distro_slot() -> &'static StdMutex<Option<String>> {
    ACTIVE_DOCKERD_DISTRO.get_or_init(|| StdMutex::new(None))
}

/// Decodes `wsl.exe` stdout bytes (UTF-16LE with/without BOM or UTF-8), stripping BOM and NUL bytes.
pub fn decode_wsl_output(bytes: &[u8]) -> String {
    decode_windows_output(bytes)
        .trim_start_matches('\u{feff}')
        .replace('\0', "")
}

/// Parses `wsl.exe -l -v` output into structured [`WslDistroInfo`] rows.
pub fn parse_wsl_list_verbose_distros(stdout: &str) -> Vec<WslDistroInfo> {
    let cleaned_all = stdout.trim_start_matches('\u{feff}').replace('\0', "");
    let mut distros = Vec::new();

    for raw_line in cleaned_all.lines() {
        let trimmed_start = raw_line.trim_start();
        let is_default = trimmed_start.starts_with('*');
        let line = trimmed_start.trim_start_matches('*').trim();
        if line.is_empty() {
            continue;
        }

        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }

        let Some(version) = tokens.last().and_then(|v| v.parse::<u32>().ok()) else {
            // Skips localized header lines such as "NAME STATE VERSION"
            continue;
        };

        let state = tokens[tokens.len() - 2].to_string();
        let name = tokens[..tokens.len() - 2].join(" ");
        if name.is_empty() {
            continue;
        }

        distros.push(WslDistroInfo {
            name,
            state,
            version,
            is_default,
        });
    }

    distros
}

fn is_excluded_docker_desktop_distro(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "docker-desktop" || lower == "docker-desktop-data"
}

/// Filters to WSL2 distros (excluding `docker-desktop*`) and orders them by preference:
/// `keel-wsl` first, then running distros before stopped ones, then `Ubuntu*`, then others.
pub fn rank_wsl_distros(distros: &[WslDistroInfo]) -> Vec<WslDistroInfo> {
    rank_wsl_distros_for_mode(distros, EngineMode::Auto)
}

/// Filters and orders WSL2 distros according to [`EngineMode`].
/// In [`EngineMode::KeelIsolated`], ONLY `keel-wsl` is permitted; all other distros are excluded.
pub fn rank_wsl_distros_for_mode(
    distros: &[WslDistroInfo],
    mode: EngineMode,
) -> Vec<WslDistroInfo> {
    match mode {
        EngineMode::KeelIsolated => distros
            .iter()
            .filter(|d| d.is_wsl2() && d.name.eq_ignore_ascii_case(KEEL_WSL_DISTRO))
            .cloned()
            .collect(),
        EngineMode::Auto => {
            let mut indexed: Vec<(usize, WslDistroInfo)> = distros
                .iter()
                .filter(|d| d.is_wsl2() && !is_excluded_docker_desktop_distro(&d.name))
                .cloned()
                .enumerate()
                .collect();

            indexed.sort_by_key(|(idx, d)| {
                let lower = d.name.to_ascii_lowercase();
                let is_keel = lower == KEEL_WSL_DISTRO;
                let is_running = d.is_running();
                let is_ubuntu = lower == "ubuntu" || lower.starts_with("ubuntu-");
                (!is_keel, !is_running, !is_ubuntu, *idx)
            });

            indexed.into_iter().map(|(_, d)| d).collect()
        }
    }
}

/// Parses `key=1|0` capability lines emitted by the WSL2 distro capability probe.
pub fn parse_distro_capabilities(stdout: &str) -> DistroCapabilities {
    let mut caps = DistroCapabilities::default();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some((key, val)) = trimmed.split_once('=') {
            let present = val.trim() == "1";
            match key.trim() {
                "dockerd" => caps.has_dockerd = present,
                "socat" => caps.has_socat = present,
                "socat_openssl" => caps.has_socat_openssl = present,
                "python3" => caps.has_python3 = present,
                _ => {}
            }
        }
    }
    caps
}

/// Selects the preferred [`RelayBackend`] for a distro given its capabilities and [`EngineMode`].
/// Prioritizes `socat`; allows `python3` fallback ONLY in [`EngineMode::Auto`].
pub fn select_relay_backend(caps: DistroCapabilities, mode: EngineMode) -> Option<RelayBackend> {
    if !caps.has_dockerd {
        return None;
    }
    match mode {
        EngineMode::KeelIsolated => caps.has_socat.then_some(RelayBackend::Socat),
        EngineMode::Auto => {
            if caps.has_socat {
                Some(RelayBackend::Socat)
            } else if caps.has_python3 {
                Some(RelayBackend::Python3)
            } else {
                None
            }
        }
    }
}

/// Builds the WSL command argument vector for a given [`RelayBackend`].
pub fn build_relay_command_args(
    backend: RelayBackend,
    socket_path: &str,
    python_exec_expr: &str,
) -> Vec<String> {
    match backend {
        RelayBackend::Socat => vec![
            String::from("socat"),
            String::from("STDIO"),
            format!("UNIX-CONNECT:{socket_path}"),
        ],
        RelayBackend::Python3 => vec![
            String::from("python3"),
            String::from("-u"),
            String::from("-c"),
            python_exec_expr.to_string(),
        ],
    }
}

fn build_capability_probe_script() -> &'static str {
    concat!(
        "printf 'dockerd=%s\\n' \"$( (test -x /usr/bin/dockerd || command -v dockerd >/dev/null 2>&1) && echo 1 || echo 0 )\"; ",
        "printf 'socat=%s\\n' \"$( command -v socat >/dev/null 2>&1 && echo 1 || echo 0 )\"; ",
        "printf 'socat_openssl=%s\\n' \"$( (command -v socat >/dev/null 2>&1 && socat -V 2>/dev/null | grep -q 'WITH_OPENSSL 1') && echo 1 || echo 0 )\"; ",
        "printf 'python3=%s\\n' \"$( command -v python3 >/dev/null 2>&1 && echo 1 || echo 0 )\""
    )
}

fn run_sync_command_with_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|err| err.to_string())?;
    let deadline = Instant::now() + timeout;

    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|err| err.to_string()),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("command timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err.to_string());
            }
        }
    }
}

fn probe_distro_capabilities_sync(distro: &str) -> CapabilityProbeResult {
    let wrapper = build_single_line_wsl_sh_wrapper(build_capability_probe_script());
    let mut cmd = build_hidden_command("wsl.exe");
    cmd.args(["-d", distro, "-u", "root", "--exec", "sh", "-c", &wrapper]);

    match run_sync_command_with_timeout(cmd, WSL_PROBE_TIMEOUT) {
        Ok(out) if out.status.success() => {
            let decoded = decode_wsl_output(&out.stdout);
            CapabilityProbeResult::Ready(parse_distro_capabilities(&decoded))
        }
        Ok(out) => {
            let stderr = decode_wsl_output(&out.stderr);
            debug!(
                distro = %distro,
                status = ?out.status.code(),
                stderr = %stderr.trim(),
                "Capability probe returned non-zero"
            );
            CapabilityProbeResult::Unresponsive(format!(
                "capability probe exited with {:?}: {}",
                out.status.code(),
                stderr.trim()
            ))
        }
        Err(reason) => {
            debug!(distro = %distro, reason = %reason, "Failed probing capabilities in WSL2 distro");
            CapabilityProbeResult::Unresponsive(reason)
        }
    }
}

async fn probe_distro_capabilities_async(distro: &str) -> CapabilityProbeResult {
    let wrapper = build_single_line_wsl_sh_wrapper(build_capability_probe_script());
    let mut cmd = build_hidden_tokio_wsl_exec(distro);
    cmd.args(["sh", "-c", &wrapper])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match tokio::time::timeout(WSL_PROBE_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            let decoded = decode_wsl_output(&out.stdout);
            CapabilityProbeResult::Ready(parse_distro_capabilities(&decoded))
        }
        Ok(Ok(out)) => {
            let stderr = decode_wsl_output(&out.stderr);
            debug!(
                distro = %distro,
                status = ?out.status.code(),
                stderr = %stderr.trim(),
                "Capability probe returned non-zero"
            );
            CapabilityProbeResult::Unresponsive(format!(
                "capability probe exited with {:?}: {}",
                out.status.code(),
                stderr.trim()
            ))
        }
        Ok(Err(err)) => {
            debug!(distro = %distro, error = %err, "Failed probing capabilities in WSL2 distro");
            CapabilityProbeResult::Unresponsive(format!("capability probe failed: {err}"))
        }
        Err(_) => {
            debug!(distro = %distro, timeout_s = WSL_PROBE_TIMEOUT.as_secs(), "Capability probe timed out");
            CapabilityProbeResult::Unresponsive(format!(
                "capability probe timed out after {}s",
                WSL_PROBE_TIMEOUT.as_secs()
            ))
        }
    }
}

/// Returns whether `socat` inside `distro` is compiled with `WITH_OPENSSL 1` for mTLS relays.
pub fn probe_socat_openssl_support(distro: &str) -> bool {
    match probe_distro_capabilities_sync(distro) {
        CapabilityProbeResult::Ready(caps) => caps.has_socat_openssl,
        CapabilityProbeResult::Unresponsive(_) => false,
    }
}

async fn discover_distro_outcome_with_runner(
    runner: &dyn WslDiscoveryRunner,
    mode: EngineMode,
) -> DistroDiscoveryOutcome {
    let decoded = match runner.list_distros().await {
        Ok(stdout) => stdout,
        Err(reason) => {
            warn!(reason = %reason, "wsl.exe -l -v failed");
            return DistroDiscoveryOutcome::ListFailed(reason);
        }
    };

    let parsed = parse_wsl_list_verbose_distros(&decoded);
    let ranked = rank_wsl_distros_for_mode(&parsed, mode);
    if ranked.is_empty() {
        return DistroDiscoveryOutcome::NotProvisioned;
    }

    let mut first_unresponsive: Option<(String, String)> = None;
    let mut first_missing: Option<(String, DistroCapabilities)> = None;

    for candidate in ranked {
        debug!(distro = %candidate.name, state = %candidate.state, ?mode, "Probing WSL2 distro");
        match runner.probe_distro(&candidate.name).await {
            CapabilityProbeResult::Ready(caps) => {
                if let Some(backend) = select_relay_backend(caps, mode) {
                    info!(distro = %candidate.name, ?backend, ?mode, "Discovered Docker-capable WSL2 distro");
                    return DistroDiscoveryOutcome::Ready(candidate.name);
                }
                if first_missing.is_none() {
                    first_missing = Some((candidate.name, caps));
                }
            }
            CapabilityProbeResult::Unresponsive(reason) => {
                warn!(distro = %candidate.name, reason = %reason, "WSL2 distro exists but probe failed");
                if first_unresponsive.is_none() {
                    first_unresponsive = Some((candidate.name, reason));
                }
            }
        }
    }

    if let Some((distro, reason)) = first_unresponsive {
        return DistroDiscoveryOutcome::Unresponsive { distro, reason };
    }
    if let Some((distro, caps)) = first_missing {
        return DistroDiscoveryOutcome::MissingCapabilities { distro, caps };
    }
    DistroDiscoveryOutcome::NotProvisioned
}

/// Discovers a WSL2 distro asynchronously with strict timeouts and structured diagnostics.
/// Never misreports an existing but unresponsive `keel-wsl` as `NotProvisioned`.
pub async fn discover_docker_wsl_distro_outcome_for_mode(
    mode: EngineMode,
) -> DistroDiscoveryOutcome {
    let runner = RealWslDiscoveryRunner;
    discover_distro_outcome_with_runner(&runner, mode).await
}

/// Discovers the highest-priority WSL2 distro on the host that has `dockerd` + a supported relay.
/// Uses [`EngineMode::Auto`] compatibility discovery with bounded timeouts.
pub fn discover_docker_wsl_distro() -> Option<String> {
    discover_docker_wsl_distro_for_mode(EngineMode::Auto)
}

/// Discovers a Docker-capable WSL2 distro honoring [`EngineMode`] with bounded timeouts.
/// In [`EngineMode::KeelIsolated`], ONLY `keel-wsl` with `dockerd` + `socat` is accepted.
pub fn discover_docker_wsl_distro_for_mode(mode: EngineMode) -> Option<String> {
    let mut cmd = build_hidden_command("wsl.exe");
    cmd.args(["-l", "-v"]);

    let output = match run_sync_command_with_timeout(cmd, WSL_LIST_TIMEOUT) {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            let stderr = decode_wsl_output(&out.stderr);
            debug!(status = ?out.status.code(), stderr = %stderr, "wsl.exe -l -v failed");
            return None;
        }
        Err(reason) => {
            debug!(reason = %reason, "wsl.exe unavailable or timed out for distro discovery");
            return None;
        }
    };

    let decoded = decode_wsl_output(&output.stdout);
    let parsed = parse_wsl_list_verbose_distros(&decoded);
    let ranked = rank_wsl_distros_for_mode(&parsed, mode);

    for candidate in ranked {
        debug!(distro = %candidate.name, state = %candidate.state, ?mode, "Probing WSL2 distro");
        if let CapabilityProbeResult::Ready(caps) = probe_distro_capabilities_sync(&candidate.name)
        {
            if let Some(backend) = select_relay_backend(caps, mode) {
                info!(distro = %candidate.name, ?backend, ?mode, "Discovered Docker-capable WSL2 distro");
                return Some(candidate.name);
            }
        }
    }

    None
}

/// Generates a full-duplex stdio-to-`AF_UNIX` Python 3 forwarder run inside `wsl.exe`.
///
/// Using raw `os.read(0, ...)` / `write_all(1, ...)` over `wsl.exe` pipes works reliably
/// regardless of WSL2 `networkingMode=mirrored`, Windows Firewall, or VPN settings.
pub fn build_stdio_unix_relay_script(socket_path: &str) -> String {
    format!(
        r#"import os, socket, threading

SOCK = {socket_path:?}

def write_all(fd, data):
    view = memoryview(data)
    while view:
        written = os.write(fd, view)
        if written <= 0:
            raise OSError("short stdout write")
        view = view[written:]

u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
u.connect(SOCK)

def stdin_to_unix():
    try:
        while True:
            chunk = os.read(0, 65536)
            if not chunk:
                break
            u.sendall(chunk)
    except OSError:
        pass
    finally:
        try:
            u.shutdown(socket.SHUT_WR)
        except OSError:
            pass

t = threading.Thread(target=stdin_to_unix, daemon=True)
t.start()
try:
    while True:
        chunk = u.recv(65536)
        if not chunk:
            break
        write_all(1, chunk)
except OSError:
    pass
finally:
    try:
        u.close()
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

fn build_hidden_tokio_wsl_exec(distro: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("wsl.exe");
    // `--exec` bypasses WSL2's outer default shell so `$VAR` and `$(...)` are not pre-expanded.
    cmd.args(["-d", distro, "-u", "root", "--exec"]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.kill_on_drop(true);
    cmd
}

async fn run_wsl_root_sh_timeout(
    distro: &str,
    script: &str,
    timeout: Duration,
) -> KeelResult<std::process::Output> {
    let wrapper = build_single_line_wsl_sh_wrapper(script);
    let mut cmd = build_hidden_tokio_wsl_exec(distro);
    cmd.args(["sh", "-c", &wrapper])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(err)) => Err(KeelError::with_detail(
            "WSL_BRIDGE_ERROR",
            format!("Failed to execute wsl.exe for distro '{distro}'"),
            err.to_string(),
        )),
        Err(_) => Err(KeelError::with_detail(
            "WSL_BRIDGE_TIMEOUT",
            format!(
                "Timed out executing WSL2 command inside '{distro}' after {}s",
                timeout.as_secs()
            ),
            "wsl.exe did not exit before deadline",
        )),
    }
}

/// The last lines `dockerd` wrote inside `distro`.
pub async fn read_dockerd_log_tail(distro: &str) -> KeelResult<String> {
    let script = "tail -n 400 /var/log/keel-dockerd.log";
    let out = run_wsl_root_sh_timeout(distro, script, Duration::from_secs(8)).await?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Touches the `/run/keel-dockerd.stop` sentinel inside `distro` so the supervised `dockerd`
/// loop exits cleanly instead of restarting during sleep/stop/terminate.
pub async fn touch_dockerd_stop_sentinel(distro: &str) {
    let script = format!("mkdir -p /run && touch {WSL_DOCKERD_STOP_SENTINEL}");
    match run_wsl_root_sh_timeout(distro, &script, Duration::from_secs(3)).await {
        Ok(out) if out.status.success() => {
            debug!(distro = %distro, "Touched dockerd stop sentinel");
        }
        Ok(out) => {
            debug!(
                distro = %distro,
                status = ?out.status.code(),
                "dockerd stop sentinel command exited non-zero"
            );
        }
        Err(err) => {
            debug!(distro = %distro, error = %err, "Failed touching dockerd stop sentinel (distro may already be stopped)");
        }
    }
}

/// What should happen after `dockerd` has shut down cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerdStopIntent {
    /// The distro is about to be terminated: `dockerd` must stay down.
    Terminate,
    /// The supervisor loop (or systemd) must bring `dockerd` straight back up.
    Restart,
}

/// Builds the script that asks `dockerd` itself to shut down (`SIGTERM`) and waits for it.
///
/// `dockerd` stops every container with its own stop signal and grace period first, and unlike
/// `docker stop` it does not mark them as manually stopped, so restart policies still apply the
/// next time the engine starts.
pub fn build_graceful_dockerd_stop_script(intent: DockerdStopIntent) -> String {
    let (prepare, systemctl_action) = match intent {
        DockerdStopIntent::Terminate => (
            format!("mkdir -p /run; touch {WSL_DOCKERD_STOP_SENTINEL}; "),
            "stop docker.socket docker.service",
        ),
        DockerdStopIntent::Restart => (String::new(), "restart docker.service"),
    };
    format!(
        concat!(
            "{prepare}",
            "if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet docker 2>/dev/null; then ",
            "  systemctl {action}; exit $?; ",
            "fi; ",
            "PID=$(pgrep -x dockerd | head -n 1); ",
            "if [ -z \"$PID\" ]; then exit 0; fi; ",
            "kill -TERM \"$PID\" 2>/dev/null; ",
            "i=0; ",
            "while kill -0 \"$PID\" 2>/dev/null; do ",
            "  if [ \"$i\" -ge 100 ]; then exit 1; fi; ",
            "  i=$((i + 1)); sleep 0.2; ",
            "done; ",
            "exit 0"
        ),
        prepare = prepare,
        action = systemctl_action
    )
}

/// Asks `dockerd` inside `distro` to shut down cleanly. Returns `true` once it has exited.
pub async fn stop_dockerd_gracefully(distro: &str, intent: DockerdStopIntent) -> bool {
    let script = build_graceful_dockerd_stop_script(intent);
    match run_wsl_root_sh_timeout(distro, &script, WSL_DOCKERD_STOP_TIMEOUT).await {
        Ok(out) if out.status.success() => {
            info!(distro = %distro, ?intent, "dockerd shut down cleanly");
            true
        }
        Ok(out) => {
            warn!(distro = %distro, status = ?out.status.code(), "dockerd did not exit within its grace period");
            false
        }
        Err(err) => {
            warn!(distro = %distro, error = %err, "Failed asking dockerd to shut down");
            false
        }
    }
}

/// Terminates a WSL2 distro asynchronously with a strict timeout.
pub async fn terminate_wsl_distro(distro: &str) -> KeelResult<()> {
    let distro = validate_distro_name(distro)?;
    let mut cmd = tokio::process::Command::new("wsl.exe");
    cmd.args(["--terminate", distro])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    match tokio::time::timeout(WSL_TERMINATE_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            info!(distro = %distro, "Terminated WSL2 distro");
            Ok(())
        }
        Ok(Ok(out)) => {
            let stderr = decode_wsl_output(&out.stderr);
            warn!(distro = %distro, status = ?out.status.code(), stderr = %stderr.trim(), "wsl.exe --terminate returned non-zero");
            Err(KeelError::with_detail(
                "WSL_TERMINATE_FAILED",
                format!("Failed terminating WSL2 distro '{distro}'"),
                stderr.trim().to_string(),
            ))
        }
        Ok(Err(err)) => Err(KeelError::with_detail(
            "WSL_TERMINATE_FAILED",
            format!("Failed running wsl.exe --terminate for '{distro}'"),
            err.to_string(),
        )),
        Err(_) => Err(KeelError::with_detail(
            "WSL_TERMINATE_TIMEOUT",
            format!(
                "Timed out terminating WSL2 distro '{distro}' after {}s",
                WSL_TERMINATE_TIMEOUT.as_secs()
            ),
            "wsl.exe --terminate exceeded deadline",
        )),
    }
}

async fn is_loopback_bridge_reachable(port: u16, timeout: Duration) -> bool {
    matches!(
        tokio::time::timeout(timeout, AsyncTcpStream::connect(("127.0.0.1", port))).await,
        Ok(Ok(_))
    )
}

/// Exit code of [`DOCKER_READY_SCRIPT`] while `dockerd` is up but still loading containers.
const DOCKER_SOCK_NOT_ANSWERING: i32 = 3;

/// `dockerd` creates its socket seconds before it answers on it, so the socket file alone does not
/// mean ready. Distros without `socat` can only be judged by the socket.
const DOCKER_READY_SCRIPT: &str = concat!(
    "test -S /var/run/docker.sock && pgrep -x dockerd >/dev/null 2>&1 || exit 1; ",
    "command -v socat >/dev/null 2>&1 || exit 0; ",
    "printf 'GET /_ping HTTP/1.0\\r\\n\\r\\n' ",
    "| timeout 2 socat -t 2 - UNIX-CONNECT:/var/run/docker.sock 2>/dev/null ",
    "| head -n 1 | grep -q ' 200 ' || exit 3"
);

async fn wait_for_docker_sock(distro: &str, max_wait: Duration) -> KeelResult<()> {
    let deadline = tokio::time::Instant::now() + max_wait;
    let mut socket_exists = false;
    loop {
        if let Ok(out) =
            run_wsl_root_sh_timeout(distro, DOCKER_READY_SCRIPT, WSL_PROBE_TIMEOUT).await
        {
            if out.status.success() {
                return Ok(());
            }
            socket_exists = out.status.code() == Some(DOCKER_SOCK_NOT_ANSWERING);
        }

        if tokio::time::Instant::now() >= deadline {
            if socket_exists {
                // Many containers can take longer than this to load; callers retry their own ping.
                warn!(distro = %distro, "dockerd is up but does not answer yet");
                return Ok(());
            }
            let log_tail = run_wsl_root_sh_timeout(
                distro,
                "tail -n 12 /var/log/keel-dockerd.log 2>/dev/null || true",
                Duration::from_secs(3),
            )
            .await
            .ok()
            .map(|o| decode_wsl_output(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty());

            return Err(KeelError::with_detail(
                "WSL_BRIDGE_TIMEOUT",
                format!(
                    "Timed out waiting for /var/run/docker.sock inside WSL2 distro '{distro}'."
                ),
                log_tail
                    .unwrap_or_else(|| "No /var/log/keel-dockerd.log output available".to_string()),
            ));
        }

        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Builds the idempotent shell script used to ensure `dockerd` is running under a lightweight
/// supervisor loop inside a WSL2 distro.
///
/// The loop:
/// - removes `/run/keel-dockerd.stop` on normal startup,
/// - exits cleanly whenever `/run/keel-dockerd.stop` appears (sleep/stop/terminate),
/// - backs off exponentially (`1s` -> `2s` -> `4s` -> `8s` -> `16s`) and stops after 5 crashes
///   so an invalid daemon configuration never spins CPU 100%,
/// - resets `retries` and `delay` after `>= 30s` of stable uptime so sporadic crashes hours apart
///   do not permanently exhaust `max_retries`,
/// - trims `/var/log/keel-dockerd.log` to its last 1 MB once it passes 5 MB, because nothing else
///   ever rotates it,
/// - first keeps Windows -> `127.0.0.1:<published port>` working in WSL2 mirrored mode, where
///   those connections arrive on `loopback0`. Docker's NAT rule would send them straight to the
///   container and the replies get lost; accepting them first leaves them to `docker-proxy`.
///   The interface exists in mirrored mode only, so the rule does nothing elsewhere,
/// - records its PID in `/run/keel-dockerd-supervisor.pid` to avoid duplicate loops.
pub fn build_start_dockerd_script() -> &'static str {
    concat!(
        "rm -f /run/keel-dockerd.stop; ",
        "LO='PREROUTING -i loopback0 -d 127.0.0.0/8 -j ACCEPT'; ",
        "iptables -w 2 -t nat -C $LO 2>/dev/null || iptables -w 2 -t nat -I $LO 2>/dev/null || true; ",
        "if pgrep -x dockerd >/dev/null 2>&1 && test -S /var/run/docker.sock; then exit 0; fi; ",
        "if command -v service >/dev/null 2>&1; then ",
        "  service docker start </dev/null >/var/log/keel-dockerd.log 2>&1 || true; ",
        "fi; ",
        "if pgrep -x dockerd >/dev/null 2>&1 && test -S /var/run/docker.sock; then exit 0; fi; ",
        "if [ -f /run/keel-dockerd-supervisor.pid ]; then ",
        "  OLD_SUP=$(cat /run/keel-dockerd-supervisor.pid 2>/dev/null || true); ",
        "  if [ -n \"$OLD_SUP\" ] && kill -0 \"$OLD_SUP\" 2>/dev/null; then exit 0; fi; ",
        "fi; ",
        "SUP_CMD='echo $$ > /run/keel-dockerd-supervisor.pid; ",
        "retries=0; max_retries=5; delay=1; ",
        "trap \"rm -f /run/keel-dockerd-supervisor.pid; exit 0\" INT TERM HUP EXIT; ",
        "while [ ! -f /run/keel-dockerd.stop ]; do ",
        "  if pgrep -x dockerd >/dev/null 2>&1; then ",
        "    sleep 1; ",
        "    continue; ",
        "  fi; ",
        "  if [ -n \"$(find /var/log/keel-dockerd.log -size +5120k 2>/dev/null)\" ]; then ",
        "    tail -c 1048576 /var/log/keel-dockerd.log >/var/log/keel-dockerd.log.1; ",
        "    mv -f /var/log/keel-dockerd.log.1 /var/log/keel-dockerd.log; ",
        "  fi; ",
        "  start_ts=$(date +%s); ",
        "  dockerd </dev/null >>/var/log/keel-dockerd.log 2>&1; ",
        "  if [ -f /run/keel-dockerd.stop ]; then exit 0; fi; ",
        "  if [ \"$(($(date +%s) - start_ts))\" -ge 30 ]; then retries=0; delay=1; fi; ",
        "  retries=$((retries + 1)); ",
        "  if [ \"$retries\" -ge \"$max_retries\" ]; then exit 1; fi; ",
        "  sleep \"$delay\"; ",
        "  if [ \"$delay\" -lt 16 ]; then delay=$((delay * 2)); fi; ",
        "done'; ",
        "if command -v setsid >/dev/null 2>&1; then ",
        "  setsid sh -c \"$SUP_CMD\" </dev/null >/dev/null 2>&1 & ",
        "else ",
        "  nohup sh -c \"$SUP_CMD\" </dev/null >/dev/null 2>&1 & ",
        "fi; ",
        "sleep 0.2"
    )
}

async fn ensure_dockerd_async(distro: &str) -> KeelResult<()> {
    let start_dockerd_script = build_start_dockerd_script();

    let start_out =
        run_wsl_root_sh_timeout(distro, start_dockerd_script, WSL_DOCKERD_START_TIMEOUT).await?;
    if !start_out.status.success() {
        let stderr = decode_wsl_output(&start_out.stderr);
        warn!(distro = %distro, stderr = %stderr, "dockerd startup command returned non-zero");
    }

    wait_for_docker_sock(distro, WSL_DOCKERD_START_TIMEOUT).await
}

/// Restarts `dockerd` inside `distro` through Keel's own supervisor loop (or systemd) and waits
/// until `/var/run/docker.sock` is ready again.
///
/// The Alpine `keel-wsl` image has no `service`/`rc-service`, so those can never restart it.
pub async fn restart_dockerd(distro: &str) -> KeelResult<()> {
    let distro = validate_distro_name(distro)?;
    if !stop_dockerd_gracefully(distro, DockerdStopIntent::Restart).await {
        return Err(KeelError::new(
            "DAEMON_RESTART_FAILED",
            format!("dockerd inside '{distro}' did not stop in time; the engine was not restarted"),
        ));
    }
    ensure_dockerd_async(distro).await
}

async fn bind_loopback_listener() -> KeelResult<TcpListener> {
    match TcpListener::bind(("127.0.0.1", WSL_BRIDGE_PORT)).await {
        Ok(listener) => Ok(listener),
        Err(first_err) => {
            warn!(
                port = WSL_BRIDGE_PORT,
                error = %first_err,
                "Preferred loopback bridge port busy; falling back to ephemeral 127.0.0.1:0"
            );
            TcpListener::bind(("127.0.0.1", 0)).await.map_err(|err| {
                KeelError::with_detail(
                    "WSL_BRIDGE_BIND_FAILED",
                    "Failed to bind Windows loopback Docker bridge",
                    err.to_string(),
                )
            })
        }
    }
}

async fn handle_bridge_connection(
    mut tcp_stream: AsyncTcpStream,
    distro: String,
    relay_args: Vec<String>,
    relay_manager: Option<Arc<DockerMtlsRelayManager>>,
    cancel: CancellationToken,
    _permit: OwnedSemaphorePermit,
) {
    if cancel.is_cancelled() {
        return;
    }

    let _ = tcp_stream.set_nodelay(true);

    if let Some(ref manager) = relay_manager {
        if let Some(tls_stream) = dial_or_recover_mtls(manager, &distro).await {
            proxy_bidirectional(tcp_stream, tls_stream, cancel, Duration::from_millis(200)).await;
            return;
        }
    }

    let mut cmd = build_hidden_tokio_wsl_exec(&distro);
    cmd.args(&relay_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            warn!(distro = %distro, error = %err, "Failed spawning WSL2 Docker stdio relay");
            let payload = format_http_503_json(&format!("Failed spawning WSL2 relay: {err}"));
            let _ = tcp_stream.write_all(payload.as_bytes()).await;
            let _ = tcp_stream.flush().await;
            let _ = tcp_stream.shutdown().await;
            return;
        }
    };

    proxy_http_stdio_fallback(tcp_stream, child, cancel, Duration::from_millis(200)).await;
}

/// Probes capabilities inside `distro`, ensures `dockerd` is running and `/var/run/docker.sock`
/// is ready, and returns the selected [`RelayBackend`].
pub async fn ensure_wsl_dockerd_ready(distro: &str, mode: EngineMode) -> KeelResult<RelayBackend> {
    let distro = validate_distro_name(distro)?.to_string();
    if mode == EngineMode::KeelIsolated && !distro.eq_ignore_ascii_case(KEEL_WSL_DISTRO) {
        return Err(KeelError::new(
            "WSL_ISOLATION_VIOLATION",
            format!(
                "Keel Isolated mode only permits '{KEEL_WSL_DISTRO}', refusing to bridge '{distro}'"
            ),
        ));
    }

    let caps = match probe_distro_capabilities_async(&distro).await {
        CapabilityProbeResult::Ready(caps) => caps,
        CapabilityProbeResult::Unresponsive(reason) => {
            return Err(KeelError::with_detail(
                "KEEL_WSL_UNRESPONSIVE",
                format!("WSL2 distro '{distro}' is registered but unresponsive during probe"),
                reason,
            ));
        }
    };

    let backend = select_relay_backend(caps, mode).ok_or_else(|| {
        let hint = match mode {
            EngineMode::KeelIsolated => {
                "keel-wsl requires dockerd and socat. Re-run Setup Wizard to bootstrap Alpine packages."
            }
            EngineMode::Auto => {
                "Distro requires dockerd and either socat or python3 to bridge /var/run/docker.sock."
            }
        };
        KeelError::with_detail(
            "WSL_RELAY_UNAVAILABLE",
            format!("No supported Docker socket relay available inside '{distro}'"),
            hint,
        )
    })?;

    ensure_dockerd_async(&distro).await?;

    if let Ok(mut guard) = active_dockerd_distro_slot().lock() {
        *guard = Some(distro);
    }

    Ok(backend)
}

/// Ensures `dockerd` is active inside `distro` and exposes a Windows-hosted loopback TCP listener
/// (`http://127.0.0.1:23750`) using [`EngineMode::Auto`].
pub async fn ensure_wsl_docker_bridge(distro: &str) -> KeelResult<String> {
    ensure_wsl_docker_bridge_for_mode(distro, EngineMode::Auto).await
}

/// Ensures `dockerd` is active inside `distro` and exposes a Windows-hosted loopback TCP listener
/// (`http://127.0.0.1:23750`) preferring `socat` (and allowing `python3` fallback only in [`EngineMode::Auto`]).
pub async fn ensure_wsl_docker_bridge_for_mode(
    distro: &str,
    mode: EngineMode,
) -> KeelResult<String> {
    let distro = validate_distro_name(distro)?.to_string();
    if mode == EngineMode::KeelIsolated && !distro.eq_ignore_ascii_case(KEEL_WSL_DISTRO) {
        return Err(KeelError::new(
            "WSL_ISOLATION_VIOLATION",
            format!(
                "Keel Isolated mode only permits '{KEEL_WSL_DISTRO}', refusing to bridge '{distro}'"
            ),
        ));
    }

    let _setup_guard = bridge_setup_lock().lock().await;

    let existing_candidate = {
        let guard = active_bridge_slot().lock().ok();
        guard
            .as_ref()
            .and_then(|opt| opt.as_ref())
            .and_then(|existing| {
                if existing.distro.eq_ignore_ascii_case(&distro)
                    && !existing.cancel.is_cancelled()
                    && (mode == EngineMode::Auto || existing.backend == RelayBackend::Socat)
                {
                    Some((existing.port, existing.url.clone()))
                } else {
                    None
                }
            })
    };

    if let Some((port, url)) = existing_candidate {
        if is_loopback_bridge_reachable(port, Duration::from_millis(200)).await {
            return Ok(url);
        }
    }

    stop_wsl_docker_bridge();

    let backend = ensure_wsl_dockerd_ready(&distro, mode).await?;

    let listener = bind_loopback_listener().await?;
    let port = listener
        .local_addr()
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_BRIDGE_BIND_FAILED",
                "Failed reading loopback bridge address",
                err.to_string(),
            )
        })?
        .port();
    let url = format!("http://127.0.0.1:{port}");

    let python_exec_expr = if backend == RelayBackend::Python3 {
        let py_script = build_stdio_unix_relay_script(WSL_DOCKER_SOCKET_PATH);
        let py_b64 = base64::engine::general_purpose::STANDARD.encode(py_script.as_bytes());
        format!("import base64;exec(base64.b64decode('{py_b64}'))")
    } else {
        String::new()
    };
    let relay_args = build_relay_command_args(backend, WSL_DOCKER_SOCKET_PATH, &python_exec_expr);
    let relay_manager = if backend == RelayBackend::Socat {
        let mgr = Arc::new(DockerMtlsRelayManager::new());
        let _ = mgr.ensure_started(&distro).await;
        Some(mgr)
    } else {
        None
    };

    let cancel = CancellationToken::new();
    let loop_cancel = cancel.clone();
    let loop_distro = distro.clone();
    let loop_relay = relay_manager.clone();
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_BRIDGE_CONNECTIONS));

    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = loop_cancel.cancelled() => {
                    debug!(distro = %loop_distro, "Stopping Windows-hosted WSL2 Docker bridge");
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
                            let conn_args = relay_args.clone();
                            let conn_relay = loop_relay.clone();
                            let conn_cancel = loop_cancel.clone();
                            tokio::spawn(handle_bridge_connection(
                                stream,
                                conn_distro,
                                conn_args,
                                conn_relay,
                                conn_cancel,
                                permit,
                            ));
                        }
                        Err(err) => {
                            warn!(error = %err, "WSL2 Docker bridge accept error");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    });

    if let Ok(mut guard) = active_bridge_slot().lock() {
        *guard = Some(ActiveWslBridge {
            distro: distro.clone(),
            port,
            url: url.clone(),
            backend,
            cancel,
            relay: relay_manager,
        });
    }

    info!(distro = %distro, url = %url, ?backend, "Windows-hosted WSL2 loopback Docker bridge ready");
    Ok(url)
}

/// Cancels any active Windows-hosted WSL2 loopback bridge and its keepalive child cleanly.
pub fn stop_wsl_docker_bridge() {
    if let Ok(mut guard) = active_bridge_slot().lock() {
        if let Some(prev) = guard.take() {
            if let Some(relay) = prev.relay {
                relay.stop();
            }
            prev.cancel.cancel();
        }
    }
}

/// Returns the active loopback HTTP bridge URL, if the TCP fallback bridge is currently running.
pub fn active_wsl_bridge_url() -> Option<String> {
    let guard = active_bridge_slot().lock().ok()?;
    let active = guard.as_ref()?;
    if active.cancel.is_cancelled() {
        return None;
    }
    Some(active.url.clone())
}

/// Returns the active WSL2 distro backing the Docker bridge (HTTP or Named Pipe), if running.
pub fn active_wsl_bridge_distro() -> Option<String> {
    if let Ok(guard) = active_bridge_slot().lock() {
        if let Some(active) = guard.as_ref() {
            if !active.cancel.is_cancelled() {
                return Some(active.distro.clone());
            }
        }
    }
    if crate::docker::named_pipe_bridge::is_named_pipe_bridge_running() {
        if let Ok(guard) = active_dockerd_distro_slot().lock() {
            return guard.clone();
        }
    }
    None
}

/// Checks whether Docker Desktop for Windows is installed on the host.
pub fn docker_desktop_exe_exists() -> bool {
    let mut candidates = vec![std::path::PathBuf::from(
        r"C:\Program Files\Docker\Docker\Docker Desktop.exe",
    )];
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(
            std::path::PathBuf::from(pf)
                .join("Docker")
                .join("Docker")
                .join("Docker Desktop.exe"),
        );
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            std::path::PathBuf::from(local_app_data)
                .join("Programs")
                .join("Docker")
                .join("Docker")
                .join("Docker Desktop.exe"),
        );
    }
    candidates.into_iter().any(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_utf16le_with_bom(text: &str) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn decodes_utf16le_wsl_list_output_and_strips_bom_and_nulls() {
        let raw_text = "  NAME                   STATE           VERSION\r\n* Ubuntu                 Running         2\r\n  docker-desktop         Stopped         2\r\n  keel-wsl               Stopped         2\r\n";
        let utf16_bytes = encode_utf16le_with_bom(raw_text);
        let decoded = decode_wsl_output(&utf16_bytes);
        assert!(!decoded.contains('\0'));
        assert!(!decoded.starts_with('\u{feff}'));

        let parsed = parse_wsl_list_verbose_distros(&decoded);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name, "Ubuntu");
        assert!(parsed[0].is_default);
        assert!(parsed[0].is_running());
        assert_eq!(parsed[0].version, 2);
        assert_eq!(parsed[1].name, "docker-desktop");
        assert_eq!(parsed[2].name, "keel-wsl");
    }

    #[test]
    fn ranks_distros_keel_wsl_then_running_then_ubuntu_skipping_docker_desktop_and_wsl1() {
        let sample = "\
  NAME                   STATE           VERSION
  docker-desktop         Running         2
  docker-desktop-data    Stopped         2
  LegacyDistro           Running         1
  Debian                 Stopped         2
  Ubuntu-24.04           Stopped         2
  Alpine                 Running         2
  keel-wsl               Stopped         2
";
        let parsed = parse_wsl_list_verbose_distros(sample);
        let ranked = rank_wsl_distros(&parsed);
        let names: Vec<&str> = ranked.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["keel-wsl", "Alpine", "Ubuntu-24.04", "Debian"]);
    }

    #[test]
    fn ranks_ubuntu_before_other_distros_when_same_running_state() {
        let sample = "\
  NAME                   STATE           VERSION
  Debian                 Stopped         2
  Ubuntu                 Stopped         2
  Fedora                 Stopped         2
";
        let parsed = parse_wsl_list_verbose_distros(sample);
        let ranked = rank_wsl_distros(&parsed);
        let names: Vec<&str> = ranked.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["Ubuntu", "Debian", "Fedora"]);
    }

    #[test]
    fn stdio_unix_relay_script_targets_docker_sock_with_full_duplex_write_all() {
        let script = build_stdio_unix_relay_script(WSL_DOCKER_SOCKET_PATH);
        assert!(script.contains("/var/run/docker.sock"));
        assert!(script.contains("AF_UNIX"));
        assert!(script.contains("write_all"));
        assert!(script.contains("SHUT_WR"));
        assert!(!script.contains("0.0.0.0"));
    }

    #[test]
    fn keel_isolated_mode_only_accepts_keel_wsl_and_rejects_ubuntu() {
        let sample = "\
  NAME                   STATE           VERSION
* Ubuntu                 Running         2
  Debian                 Running         2
  docker-desktop         Running         2
  keel-wsl               Stopped         2
";
        let parsed = parse_wsl_list_verbose_distros(sample);
        let isolated = rank_wsl_distros_for_mode(&parsed, EngineMode::KeelIsolated);
        let names: Vec<&str> = isolated.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["keel-wsl"]);

        let without_keel = parse_wsl_list_verbose_distros(
            "  NAME STATE VERSION\n* Ubuntu Running 2\n  Debian Running 2\n",
        );
        assert_eq!(
            rank_wsl_distros_for_mode(&without_keel, EngineMode::KeelIsolated),
            Vec::<WslDistroInfo>::new()
        );
    }

    #[test]
    fn relay_backend_prefers_socat_and_restricts_python3_to_auto_mode() {
        let alpine_caps = parse_distro_capabilities("dockerd=1\nsocat=1\npython3=0\n");
        assert_eq!(
            select_relay_backend(alpine_caps, EngineMode::KeelIsolated),
            Some(RelayBackend::Socat)
        );
        assert_eq!(
            select_relay_backend(alpine_caps, EngineMode::Auto),
            Some(RelayBackend::Socat)
        );

        let legacy_ubuntu_caps = parse_distro_capabilities("dockerd=1\nsocat=0\npython3=1\n");
        assert_eq!(
            select_relay_backend(legacy_ubuntu_caps, EngineMode::KeelIsolated),
            None
        );
        assert_eq!(
            select_relay_backend(legacy_ubuntu_caps, EngineMode::Auto),
            Some(RelayBackend::Python3)
        );

        let both_caps = parse_distro_capabilities("dockerd=1\nsocat=1\npython3=1\n");
        assert_eq!(
            select_relay_backend(both_caps, EngineMode::Auto),
            Some(RelayBackend::Socat)
        );

        let no_dockerd = parse_distro_capabilities("dockerd=0\nsocat=1\npython3=1\n");
        assert_eq!(select_relay_backend(no_dockerd, EngineMode::Auto), None);
    }

    #[test]
    fn relay_command_args_build_socat_and_python3_cleanly() {
        let socat_args = build_relay_command_args(RelayBackend::Socat, WSL_DOCKER_SOCKET_PATH, "");
        assert_eq!(
            socat_args,
            vec!["socat", "STDIO", "UNIX-CONNECT:/var/run/docker.sock"]
        );

        let py_args =
            build_relay_command_args(RelayBackend::Python3, WSL_DOCKER_SOCKET_PATH, "print(1)");
        assert_eq!(py_args, vec!["python3", "-u", "-c", "print(1)"]);
    }

    #[test]
    fn start_dockerd_script_uses_sentinel_backoff_and_retry_cap() {
        let script = build_start_dockerd_script();
        assert!(script.contains("rm -f /run/keel-dockerd.stop"));
        assert!(script.contains("[ ! -f /run/keel-dockerd.stop ]"));
        assert!(script.contains("start_ts=$(date +%s)"));
        assert!(script.contains("$(($(date +%s) - start_ts))"));
        assert!(script.contains("-ge 30"));
        assert!(script.contains("retries=0; delay=1"));
        assert!(script.contains("max_retries=5"));
        assert!(script.contains("delay=$((delay * 2))"));
        assert!(script.contains("/run/keel-dockerd-supervisor.pid"));
        assert!(script.contains(">>/var/log/keel-dockerd.log 2>&1"));
        assert!(script.contains("setsid sh -c"));
        assert!(script.contains("nohup sh -c"));
        assert!(script.contains("sleep 0.2"));
    }

    #[test]
    fn docker_ready_script_asks_dockerd_instead_of_trusting_the_socket_file() {
        assert!(DOCKER_READY_SCRIPT.contains(r"GET /_ping HTTP/1.0\r\n\r\n"));
        assert!(DOCKER_READY_SCRIPT.contains("grep -q ' 200 '"));
        assert!(DOCKER_READY_SCRIPT.ends_with(&format!("exit {DOCKER_SOCK_NOT_ANSWERING}")));
    }

    #[test]
    fn start_dockerd_script_lets_windows_reach_published_ports_in_mirrored_mode() {
        let script = build_start_dockerd_script();
        let rule = script
            .find("-i loopback0 -d 127.0.0.0/8 -j ACCEPT")
            .unwrap();
        let already_running = script.find("then exit 0; fi;").unwrap();
        assert!(
            rule < already_running,
            "an engine that is already up needs the rule too"
        );
        assert!(
            script.contains("-t nat -C $LO"),
            "must not add the rule twice"
        );
    }

    struct MockDiscoveryRunner {
        list_result: Result<String, String>,
        probe_result: CapabilityProbeResult,
    }

    impl WslDiscoveryRunner for MockDiscoveryRunner {
        fn list_distros<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            let res = self.list_result.clone();
            Box::pin(async move { res })
        }

        fn probe_distro<'a>(
            &'a self,
            _distro: &'a str,
        ) -> Pin<Box<dyn Future<Output = CapabilityProbeResult> + Send + 'a>> {
            let res = self.probe_result.clone();
            Box::pin(async move { res })
        }
    }

    #[tokio::test]
    async fn discovery_outcome_distinguishes_unresponsive_from_not_provisioned() {
        let runner = MockDiscoveryRunner {
            list_result: Ok(
                "  NAME STATE VERSION\n* keel-wsl Running 2\n  Ubuntu Running 2\n".to_string(),
            ),
            probe_result: CapabilityProbeResult::Unresponsive(
                "capability probe timed out after 5s".to_string(),
            ),
        };
        let outcome = discover_distro_outcome_with_runner(&runner, EngineMode::KeelIsolated).await;
        assert_eq!(
            outcome,
            DistroDiscoveryOutcome::Unresponsive {
                distro: "keel-wsl".to_string(),
                reason: "capability probe timed out after 5s".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn discovery_outcome_reports_missing_capabilities_and_ready_and_not_provisioned() {
        let missing_runner = MockDiscoveryRunner {
            list_result: Ok("  NAME STATE VERSION\n  keel-wsl Stopped 2\n".to_string()),
            probe_result: CapabilityProbeResult::Ready(DistroCapabilities {
                has_dockerd: true,
                has_socat: false,
                has_socat_openssl: false,
                has_python3: false,
            }),
        };
        assert_eq!(
            discover_distro_outcome_with_runner(&missing_runner, EngineMode::KeelIsolated).await,
            DistroDiscoveryOutcome::MissingCapabilities {
                distro: "keel-wsl".to_string(),
                caps: DistroCapabilities {
                    has_dockerd: true,
                    has_socat: false,
                    has_socat_openssl: false,
                    has_python3: false,
                },
            }
        );

        let ready_runner = MockDiscoveryRunner {
            list_result: Ok("  NAME STATE VERSION\n  keel-wsl Running 2\n".to_string()),
            probe_result: CapabilityProbeResult::Ready(DistroCapabilities {
                has_dockerd: true,
                has_socat: true,
                has_socat_openssl: true,
                has_python3: false,
            }),
        };
        assert_eq!(
            discover_distro_outcome_with_runner(&ready_runner, EngineMode::KeelIsolated).await,
            DistroDiscoveryOutcome::Ready("keel-wsl".to_string())
        );

        let empty_runner = MockDiscoveryRunner {
            list_result: Ok("  NAME STATE VERSION\n* Ubuntu Running 2\n".to_string()),
            probe_result: CapabilityProbeResult::Ready(DistroCapabilities {
                has_dockerd: true,
                has_socat: true,
                has_socat_openssl: true,
                has_python3: true,
            }),
        };
        assert_eq!(
            discover_distro_outcome_with_runner(&empty_runner, EngineMode::KeelIsolated).await,
            DistroDiscoveryOutcome::NotProvisioned
        );
    }

    #[test]
    fn parse_distro_capabilities_handles_socat_openssl_present_and_absent() {
        let with_openssl =
            parse_distro_capabilities("dockerd=1\nsocat=1\nsocat_openssl=1\npython3=0\n");
        assert!(with_openssl.has_dockerd);
        assert!(with_openssl.has_socat);
        assert!(with_openssl.has_socat_openssl);
        assert!(!with_openssl.has_python3);

        let without_openssl =
            parse_distro_capabilities("dockerd=1\nsocat=1\nsocat_openssl=0\npython3=0\n");
        assert!(without_openssl.has_socat);
        assert!(!without_openssl.has_socat_openssl);
        assert_eq!(
            select_relay_backend(without_openssl, EngineMode::KeelIsolated),
            Some(RelayBackend::Socat)
        );
    }

    #[tokio::test]
    async fn bridge_connection_respects_pre_cancelled_token_and_semaphore_cap() {
        assert_eq!(MAX_CONCURRENT_BRIDGE_CONNECTIONS, 64);

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind ephemeral test listener");
        let addr = listener.local_addr().expect("listener addr");
        let client_fut = AsyncTcpStream::connect(addr);
        let (accept_res, connect_res) = tokio::join!(listener.accept(), client_fut);
        let (server_stream, _) = accept_res.expect("accept stream");
        let _client_stream = connect_res.expect("connect stream");

        let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_BRIDGE_CONNECTIONS));
        let permit = semaphore.acquire_owned().await.expect("acquire permit");
        let cancel = CancellationToken::new();
        cancel.cancel();

        tokio::time::timeout(
            Duration::from_secs(1),
            handle_bridge_connection(
                server_stream,
                "keel-wsl".to_string(),
                vec!["socat".to_string()],
                None,
                cancel,
                permit,
            ),
        )
        .await
        .expect("cancelled bridge handler must exit immediately");
    }
}
