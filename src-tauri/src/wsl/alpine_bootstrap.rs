use crate::contracts::{KeelError, KeelResult};
use crate::docker::mtls_relay::build_single_line_wsl_sh_wrapper;
use crate::wsl::CommandRunner;
use base64::Engine as _;
use futures_util::{Stream, StreamExt as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::AsyncWriteExt as _;
use tracing::{debug, info, warn};

/// Pinned official Alpine Linux `x86_64` minirootfs version.
pub const ALPINE_MINIROOTFS_VERSION: &str = "3.22.8";

/// Alpine release branch that provides Keel's engine packages (supported until 2027-05-01).
pub const ALPINE_BRANCH: &str = "3.22";

/// Pinned official Alpine Linux `x86_64` minirootfs download URL (~3.6 MiB).
pub const ALPINE_MINIROOTFS_URL: &str =
    "https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/x86_64/alpine-minirootfs-3.22.8-x86_64.tar.gz";

/// Verified SHA-256 digest of `alpine-minirootfs-3.22.8-x86_64.tar.gz`.
pub const ALPINE_MINIROOTFS_SHA256: &str =
    "2d7f46af9b7e86ad64ebeba3fe9b75b62dd5b259e708afb2ab21268f627696e5";

/// Digests of images older Keel releases cached; they must not be reused for a new install.
const SUPERSEDED_MINIROOTFS_SHA256: &[&str] =
    &["1a694899e406ce55d32334c47ac0b2efb6c06d7e878102d1840892ad44cd5239"];

/// Hard upper bound for Alpine minirootfs downloads (32 MiB) to prevent disk/memory exhaustion.
pub const MAX_ROOTFS_DOWNLOAD_BYTES: u64 = 32 * 1024 * 1024;

/// Default filename cached inside `%LOCALAPPDATA%\Keel\rootfs\`.
pub const CACHED_ROOTFS_FILENAME: &str = "keel-wsl-rootfs.tar.gz";

/// Hostname allowing containers inside `keel-wsl` to reach services on the Windows host.
pub const HOST_DOCKER_INTERNAL: &str = "host.docker.internal";

/// Docker `--add-host` flag value mapping `host.docker.internal` to the daemon host gateway.
pub const HOST_GATEWAY_EXTRA_HOST: &str = "host.docker.internal:host-gateway";

#[cfg(test)]
const HOST_GATEWAY_MARKER: &str = "# keel-managed-host-gateway";

const DEFAULT_ROOTFS_FILENAMES: [&str; 2] = [CACHED_ROOTFS_FILENAME, "keel-wsl-rootfs.tar"];
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ROOTFS_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Minimal Alpine packages required for Docker Engine, Compose, Buildx, networking, and `socat` relay.
pub const ALPINE_DOCKER_PACKAGES: &[&str] = &[
    "docker-engine",
    "docker-cli",
    "docker-cli-compose",
    "docker-cli-buildx",
    "socat",
    "iptables",
];

static HTTP_CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn shared_http_client() -> KeelResult<&'static reqwest::Client> {
    let entry = HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .user_agent(concat!("Keel/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| err.to_string())
    });
    match entry {
        Ok(client) => Ok(client),
        Err(detail) => Err(KeelError::with_detail(
            "ALPINE_HTTP_CLIENT_FAILED",
            "Failed to initialize HTTP client for Alpine minirootfs download",
            detail.clone(),
        )),
    }
}

/// Computes a lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_hex_lower(&digest)
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0F)]));
    }
    out
}

/// Generates the standard `/etc/docker/daemon.json` payload for `keel-wsl`.
pub fn build_daemon_json() -> String {
    let payload = serde_json::json!({
        "storage-driver": "overlay2",
        "log-driver": "json-file",
        "log-opts": {
            "max-size": "10m",
            "max-file": "3"
        },
        "features": {
            "buildkit": true
        },
        "builder": {
            "gc": {
                "enabled": true,
                "defaultKeepStorage": "6GB"
            }
        }
    });
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| {
        String::from(
            r#"{"storage-driver":"overlay2","log-driver":"json-file","log-opts":{"max-size":"10m","max-file":"3"},"features":{"buildkit":true},"builder":{"gc":{"enabled":true,"defaultKeepStorage":"6GB"}}}"#,
        )
    })
}

/// Builds a unique sibling `.tmp` path next to `dest_path` for atomic replacement.
fn temp_download_path(dest_path: &Path) -> PathBuf {
    let name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(CACHED_ROOTFS_FILENAME);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_name = format!("{name}.{pid}.{seq}.tmp");
    match dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

/// Streams chunks into a sibling `.tmp` file while enforcing `max_bytes` and verifying `expected_sha256`,
/// then atomically `sync_all` + `rename`s onto `dest_path`. Removes `.tmp` on any failure.
pub async fn write_verified_stream<S, B, E>(
    mut stream: S,
    dest_path: &Path,
    expected_sha256: &str,
    max_bytes: u64,
) -> KeelResult<u64>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
    E: std::fmt::Display,
{
    if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent).await.map_err(|err| {
            KeelError::with_detail(
                "ALPINE_DOWNLOAD_FAILED",
                "Failed to create rootfs cache directory",
                format!("{}: {err}", parent.display()),
            )
        })?;
    }

    let tmp_path = temp_download_path(dest_path);
    let mut file = tokio::fs::File::create(&tmp_path).await.map_err(|err| {
        KeelError::with_detail(
            "ALPINE_DOWNLOAD_FAILED",
            "Failed to create temporary rootfs file",
            format!("{}: {err}", tmp_path.display()),
        )
    })?;

    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(data) => data,
            Err(err) => {
                drop(file);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(KeelError::with_detail(
                    "ALPINE_DOWNLOAD_FAILED",
                    "Alpine minirootfs download stream interrupted",
                    err.to_string(),
                ));
            }
        };

        let bytes = chunk.as_ref();
        let chunk_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        total_bytes = total_bytes.saturating_add(chunk_len);
        if total_bytes > max_bytes {
            drop(file);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(KeelError::with_detail(
                "ALPINE_DOWNLOAD_TOO_LARGE",
                format!("Alpine minirootfs download exceeded the {max_bytes}-byte safety limit"),
                format!("Aborted after {total_bytes} bytes"),
            ));
        }

        if let Err(err) = file.write_all(bytes).await {
            drop(file);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(KeelError::with_detail(
                "ALPINE_DOWNLOAD_FAILED",
                "Failed writing downloaded Alpine minirootfs chunk",
                err.to_string(),
            ));
        }
        hasher.update(bytes);
    }

    if let Err(err) = file.sync_all().await {
        drop(file);
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(KeelError::with_detail(
            "ALPINE_DOWNLOAD_FAILED",
            "Failed flushing downloaded Alpine minirootfs to disk",
            err.to_string(),
        ));
    }
    drop(file);

    let actual_hex = encode_hex_lower(&hasher.finalize());
    let expected_norm = expected_sha256.trim().to_ascii_lowercase();
    if actual_hex != expected_norm {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(KeelError::with_detail(
            "ALPINE_CHECKSUM_MISMATCH",
            "Alpine minirootfs SHA-256 checksum verification failed",
            format!("expected {expected_norm}, got {actual_hex}"),
        ));
    }

    if let Err(err) = tokio::fs::rename(&tmp_path, dest_path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(KeelError::with_detail(
            "ALPINE_DOWNLOAD_FAILED",
            "Failed to atomically move verified Alpine minirootfs into cache",
            format!("{} -> {}: {err}", tmp_path.display(), dest_path.display()),
        ));
    }

    Ok(total_bytes)
}

/// Downloads the pinned Alpine minirootfs tarball with explicit timeout, size limit,
/// SHA-256 verification, and atomic temp+rename write.
pub async fn download_alpine_minirootfs(
    url: &str,
    expected_sha256: &str,
    dest_path: &Path,
) -> KeelResult<u64> {
    let client = shared_http_client()?;
    info!(url = %url, dest = %dest_path.display(), "Downloading Alpine x86_64 minirootfs");

    let download_fut = async {
        let response = client.get(url).send().await.map_err(|err| {
            KeelError::with_detail(
                "ALPINE_DOWNLOAD_FAILED",
                "Failed to connect to Alpine minirootfs mirror",
                err.to_string(),
            )
        })?;

        if !response.status().is_success() {
            return Err(KeelError::with_detail(
                "ALPINE_DOWNLOAD_FAILED",
                format!(
                    "Alpine minirootfs mirror returned HTTP {}",
                    response.status().as_u16()
                ),
                url.to_string(),
            ));
        }

        if let Some(content_len) = response.content_length() {
            if content_len > MAX_ROOTFS_DOWNLOAD_BYTES {
                return Err(KeelError::with_detail(
                    "ALPINE_DOWNLOAD_TOO_LARGE",
                    format!(
                        "Alpine minirootfs Content-Length ({content_len} bytes) exceeds limit ({MAX_ROOTFS_DOWNLOAD_BYTES} bytes)"
                    ),
                    url.to_string(),
                ));
            }
        }

        write_verified_stream(
            response.bytes_stream(),
            dest_path,
            expected_sha256,
            MAX_ROOTFS_DOWNLOAD_BYTES,
        )
        .await
    };

    match tokio::time::timeout(ROOTFS_DOWNLOAD_TIMEOUT, download_fut).await {
        Ok(res) => res,
        Err(_) => Err(KeelError::with_detail(
            "ALPINE_DOWNLOAD_TIMEOUT",
            "Timed out downloading Alpine minirootfs",
            format!(
                "Exceeded {}s timeout for {url}",
                ROOTFS_DOWNLOAD_TIMEOUT.as_secs()
            ),
        )),
    }
}

/// Returns `true` when `path` is an outdated image an older Keel release downloaded.
async fn is_superseded_rootfs(path: &Path) -> bool {
    let small_enough = tokio::fs::metadata(path)
        .await
        .is_ok_and(|m| m.len() <= MAX_ROOTFS_DOWNLOAD_BYTES);
    if !small_enough {
        return false;
    }
    tokio::fs::read(path)
        .await
        .is_ok_and(|bytes| SUPERSEDED_MINIROOTFS_SHA256.contains(&sha256_hex(&bytes).as_str()))
}

/// Resolves an explicit tarball override or cached local rootfs; if none exists,
/// downloads the pinned Alpine `x86_64` minirootfs into `{data_dir}/rootfs/keel-wsl-rootfs.tar.gz`.
pub async fn ensure_alpine_rootfs_tarball(
    data_dir: &str,
    explicit_override: Option<&str>,
) -> KeelResult<PathBuf> {
    if let Some(raw) = explicit_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            let exists = tokio::fs::metadata(&candidate)
                .await
                .is_ok_and(|m| m.is_file());
            if exists {
                return Ok(candidate);
            }
            return Err(KeelError::with_detail(
                "WSL_ROOTFS_NOT_FOUND",
                "Specified keel-wsl rootfs archive does not exist",
                candidate.to_string_lossy().to_string(),
            ));
        }
    }

    let mut search_dirs = vec![PathBuf::from(data_dir).join("rootfs")];
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            search_dirs.push(exe_dir.join("resources"));
            search_dirs.push(exe_dir.to_path_buf());
        }
    }

    for dir in &search_dirs {
        for filename in DEFAULT_ROOTFS_FILENAMES {
            let candidate = dir.join(filename);
            if tokio::fs::metadata(&candidate)
                .await
                .is_ok_and(|m| m.is_file())
                && !is_superseded_rootfs(&candidate).await
            {
                debug!(path = %candidate.display(), "Using existing local keel-wsl rootfs tarball");
                return Ok(candidate);
            }
        }
    }

    let dest_path = PathBuf::from(data_dir)
        .join("rootfs")
        .join(CACHED_ROOTFS_FILENAME);
    let downloaded =
        download_alpine_minirootfs(ALPINE_MINIROOTFS_URL, ALPINE_MINIROOTFS_SHA256, &dest_path)
            .await?;
    info!(
        bytes = downloaded,
        path = %dest_path.display(),
        version = ALPINE_MINIROOTFS_VERSION,
        "Verified and cached Alpine minirootfs"
    );
    Ok(dest_path)
}

/// Returns the argument slice used for `wsl.exe` to install minimal Docker + `socat` packages in Alpine.
pub fn build_apk_install_args(distro: &str) -> Vec<&str> {
    let mut args = vec!["-d", distro, "-u", "root", "--", "apk", "add", "--no-cache"];
    args.extend_from_slice(ALPINE_DOCKER_PACKAGES);
    args
}

/// Versions of the engine components installed inside `keel-wsl`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnginePackageVersions {
    pub alpine: String,
    pub docker: String,
    pub containerd: String,
    pub runc: String,
    /// `true` when `keel-wsl` runs an older Alpine branch than this Keel release ships.
    pub update_available: bool,
}

const ENGINE_VERSIONS_SCRIPT: &str = concat!(
    "printf 'alpine=%s\\n' \"$(cat /etc/alpine-release 2>/dev/null)\"; ",
    "for p in docker-engine containerd runc; do ",
    "  printf '%s=%s\\n' \"$p\" \"$(apk list -I \"$p\" 2>/dev/null | head -n 1 | cut -d' ' -f1 | sed \"s/^$p-//\")\"; ",
    "done"
);

/// Compares `major.minor` of an Alpine release with the branch this Keel release ships.
fn is_older_alpine_branch(installed: &str) -> bool {
    let parse = |raw: &str| -> Option<(u32, u32)> {
        let mut parts = raw.trim().split('.');
        Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
    };
    match (parse(installed), parse(ALPINE_BRANCH)) {
        (Some(current), Some(shipped)) => current < shipped,
        _ => false,
    }
}

/// Parses `key=value` lines printed by [`ENGINE_VERSIONS_SCRIPT`].
pub fn parse_engine_package_versions(stdout: &str) -> EnginePackageVersions {
    let mut versions = EnginePackageVersions::default();
    for line in stdout.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        match key {
            "alpine" => versions.alpine = value.to_string(),
            "docker-engine" => versions.docker = value.to_string(),
            "containerd" => versions.containerd = value.to_string(),
            "runc" => versions.runc = value.to_string(),
            _ => {}
        }
    }
    versions.update_available = is_older_alpine_branch(&versions.alpine);
    versions
}

/// Reads the engine component versions installed in `distro`.
pub fn read_engine_package_versions(
    runner: &dyn CommandRunner,
    distro: &str,
) -> KeelResult<EnginePackageVersions> {
    let wrapper = build_single_line_wsl_sh_wrapper(ENGINE_VERSIONS_SCRIPT);
    let out = runner.run(
        "wsl.exe",
        &["-d", distro, "-u", "root", "--exec", "sh", "-c", &wrapper],
    )?;
    if !out.success {
        return Err(KeelError::with_detail(
            "ENGINE_VERSIONS_FAILED",
            format!("Failed to read engine package versions from '{distro}'"),
            out.stderr.trim().to_string(),
        ));
    }
    Ok(parse_engine_package_versions(&out.stdout))
}

/// Builds the script that moves an existing distro to [`ALPINE_BRANCH`] and upgrades its packages.
///
/// The repository list is only switched when the new index can be fetched, and is restored when
/// anything before the actual upgrade fails, so an offline machine is left exactly as it was.
pub fn build_engine_upgrade_script() -> String {
    format!(
        concat!(
            "set -u; R=/etc/apk/repositories; B=$R.keel-backup; ",
            "cp $R $B || exit 1; ",
            "sed -i -E 's#/v[0-9]+\\.[0-9]+/#/v{branch}/#' $R; ",
            "if ! apk update || ! apk add --no-interactive --upgrade apk-tools || ",
            "! apk upgrade --no-interactive --available --simulate; then ",
            "  mv -f $B $R; echo 'nothing was upgraded' >&2; exit 1; ",
            "fi; ",
            "apk upgrade --no-interactive --available || exit 1; ",
            "rm -f $B; command -v dockerd >/dev/null && command -v socat >/dev/null"
        ),
        branch = ALPINE_BRANCH
    )
}

/// Upgrades Alpine and the engine packages inside `distro`. `dockerd` must be restarted afterwards.
pub fn upgrade_engine_packages(runner: &dyn CommandRunner, distro: &str) -> KeelResult<()> {
    let wrapper = build_single_line_wsl_sh_wrapper(&build_engine_upgrade_script());
    let out = runner.run(
        "wsl.exe",
        &["-d", distro, "-u", "root", "--exec", "sh", "-c", &wrapper],
    )?;
    if out.success {
        return Ok(());
    }
    let detail = if out.stderr.trim().is_empty() {
        out.stdout.trim()
    } else {
        out.stderr.trim()
    };
    Err(KeelError::with_detail(
        "ENGINE_UPGRADE_FAILED",
        "Failed to update the engine packages inside keel-wsl",
        detail.to_string(),
    ))
}

/// Bootstraps Docker Engine, `socat`, `iptables`, and `/etc/docker/daemon.json` inside an imported Alpine distro.
pub fn bootstrap_alpine_docker(runner: &dyn CommandRunner, distro: &str) -> KeelResult<()> {
    let apk_args = build_apk_install_args(distro);
    let apk_out = runner.run("wsl.exe", &apk_args)?;
    if !apk_out.success {
        let detail = if apk_out.stderr.trim().is_empty() {
            apk_out.stdout.trim().to_string()
        } else {
            apk_out.stderr.trim().to_string()
        };
        return Err(KeelError::with_detail(
            "ALPINE_APK_INSTALL_FAILED",
            "Failed to install Docker Engine packages inside Alpine keel-wsl",
            detail,
        ));
    }

    // Write /etc/docker/daemon.json atomically via base64 + temp + mv (zero user input interpolation).
    let daemon_json = build_daemon_json();
    let encoded = base64::engine::general_purpose::STANDARD.encode(daemon_json.as_bytes());
    let write_script = format!(
        "mkdir -p /etc/docker && printf '%s' '{encoded}' | base64 -d > /etc/docker/daemon.json.tmp && mv -f /etc/docker/daemon.json.tmp /etc/docker/daemon.json"
    );
    let cfg_out = runner.run(
        "wsl.exe",
        &["-d", distro, "-u", "root", "--", "sh", "-c", &write_script],
    )?;
    if !cfg_out.success {
        let detail = if cfg_out.stderr.trim().is_empty() {
            cfg_out.stdout.trim().to_string()
        } else {
            cfg_out.stderr.trim().to_string()
        };
        return Err(KeelError::with_detail(
            "ALPINE_DAEMON_CONFIG_FAILED",
            "Failed to write /etc/docker/daemon.json inside Alpine keel-wsl",
            detail,
        ));
    }

    // Best-effort check for iptables-legacy fallback on older WSL2 kernels without nftables.
    let probe_script = "if ! iptables -L >/dev/null 2>&1 && command -v iptables-legacy >/dev/null 2>&1; then ln -sf $(command -v iptables-legacy) /usr/sbin/iptables; fi";
    if let Ok(out) = runner.run(
        "wsl.exe",
        &["-d", distro, "-u", "root", "--", "sh", "-c", probe_script],
    ) {
        if !out.success {
            warn!(distro = %distro, "Non-fatal iptables compatibility probe returned non-zero");
        }
    }

    // Best-effort sync of `host.docker.internal` inside `/etc/hosts` so containers can resolve
    // Windows host services out of the box via `--add-host=host.docker.internal:host-gateway`.
    if let Err(err) = ensure_host_gateway_hosts_entry(runner, distro) {
        warn!(distro = %distro, error = %err, "Non-fatal host.docker.internal hosts sync failed");
    }

    Ok(())
}

/// Parses a usable host gateway IPv4 address from script stdout (`host_gateway_ip=<ip>` or bare IP).
/// Rejects unspecified (`0.0.0.0`), loopback (`127.x`), multicast, and broadcast addresses.
pub fn parse_host_gateway_ip(output: &str) -> Option<Ipv4Addr> {
    for line in output.lines() {
        let trimmed = line.trim();
        let candidate = trimmed
            .strip_prefix("host_gateway_ip=")
            .map_or(trimmed, str::trim);
        if let Ok(ip) = candidate.parse::<Ipv4Addr>() {
            if !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast()
            {
                return Some(ip);
            }
        }
    }
    None
}

/// POSIX shell script that detects the WSL2 host gateway IP and atomically updates
/// `/etc/hosts` with a single managed `host.docker.internal` entry.
pub fn build_host_gateway_detect_and_sync_script() -> &'static str {
    concat!(
        "set -eu\n",
        "GW_IP=\"\"\n",
        "if command -v ip >/dev/null 2>&1; then\n",
        "  GW_IP=$(ip route show default 2>/dev/null | awk '/default/ {print $3; exit}' || true)\n",
        "  if [ -z \"$GW_IP\" ]; then\n",
        "    GW_IP=$(ip -4 addr show docker0 2>/dev/null | awk '/inet / {split($2,a,\"/\"); print a[1]; exit}' || true)\n",
        "  fi\n",
        "fi\n",
        "if [ -z \"$GW_IP\" ]; then\n",
        "  GW_IP=\"172.17.0.1\"\n",
        "fi\n",
        "TMP_HOSTS=/etc/hosts.keel.tmp\n",
        "if [ -f /etc/hosts ]; then\n",
        "  grep -v '# keel-managed-host-gateway' /etc/hosts > \"$TMP_HOSTS\" || true\n",
        "else\n",
        "  : > \"$TMP_HOSTS\"\n",
        "fi\n",
        "printf '%s host.docker.internal # keel-managed-host-gateway\\n' \"$GW_IP\" >> \"$TMP_HOSTS\"\n",
        "chmod 644 \"$TMP_HOSTS\"\n",
        "mv -f \"$TMP_HOSTS\" /etc/hosts\n",
        "printf 'host_gateway_ip=%s\\n' \"$GW_IP\"\n"
    )
}

/// Read-only POSIX shell script probing whether `host.docker.internal` is configured in `/etc/hosts`
/// and reporting the currently detected WSL2 host gateway IP.
pub fn build_host_gateway_readiness_probe_script() -> &'static str {
    concat!(
        "if [ -f /etc/hosts ] && grep -Eq '(^|[[:space:]])host\\.docker\\.internal([[:space:]]|$)' /etc/hosts; then\n",
        "  printf 'hosts_entry=1\\n'\n",
        "else\n",
        "  printf 'hosts_entry=0\\n'\n",
        "fi\n",
        "GW_IP=\"\"\n",
        "if command -v ip >/dev/null 2>&1; then\n",
        "  GW_IP=$(ip route show default 2>/dev/null | awk '/default/ {print $3; exit}' || true)\n",
        "  if [ -z \"$GW_IP\" ]; then\n",
        "    GW_IP=$(ip -4 addr show docker0 2>/dev/null | awk '/inet / {split($2,a,\"/\"); print a[1]; exit}' || true)\n",
        "  fi\n",
        "fi\n",
        "if [ -n \"$GW_IP\" ]; then\n",
        "  printf 'host_gateway_ip=%s\\n' \"$GW_IP\"\n",
        "fi\n"
    )
}

/// Synchronizes `/etc/hosts` inside `distro` so `host.docker.internal` resolves to the host gateway.
pub fn ensure_host_gateway_hosts_entry(
    runner: &dyn CommandRunner,
    distro: &str,
) -> KeelResult<Option<Ipv4Addr>> {
    let wrapper = build_single_line_wsl_sh_wrapper(build_host_gateway_detect_and_sync_script());
    let out = runner.run(
        "wsl.exe",
        &["-d", distro, "-u", "root", "--exec", "sh", "-c", &wrapper],
    )?;
    if !out.success {
        let detail = if out.stderr.trim().is_empty() {
            out.stdout.trim().to_string()
        } else {
            out.stderr.trim().to_string()
        };
        return Err(KeelError::with_detail(
            "ALPINE_HOST_GATEWAY_SYNC_FAILED",
            format!("Failed syncing {HOST_DOCKER_INTERNAL} inside '{distro}'"),
            detail,
        ));
    }
    Ok(parse_host_gateway_ip(&out.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wsl::CommandOutput;
    use futures_util::stream;
    use std::sync::Mutex;

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "keel_alpine_test_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn daemon_json_contains_overlay2_log_rotation_and_buildkit_gc() {
        let raw = build_daemon_json();
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).expect("daemon.json must be valid JSON");
        assert_eq!(parsed["storage-driver"], "overlay2");
        assert_eq!(parsed["log-driver"], "json-file");
        assert_eq!(parsed["log-opts"]["max-size"], "10m");
        assert_eq!(parsed["log-opts"]["max-file"], "3");
        assert_eq!(parsed["features"]["buildkit"], true);
        assert_eq!(parsed["builder"]["gc"]["enabled"], true);
        assert_eq!(parsed["builder"]["gc"]["defaultKeepStorage"], "6GB");
    }

    #[test]
    fn apk_install_args_include_required_minimal_packages_without_shell() {
        let args = build_apk_install_args("keel-wsl");
        assert_eq!(
            args,
            vec![
                "-d",
                "keel-wsl",
                "-u",
                "root",
                "--",
                "apk",
                "add",
                "--no-cache",
                "docker-engine",
                "docker-cli",
                "docker-cli-compose",
                "docker-cli-buildx",
                "socat",
                "iptables",
            ]
        );
    }

    #[test]
    fn engine_versions_parse_and_flag_outdated_alpine_branch() {
        let old = parse_engine_package_versions(
            "alpine=3.21.3\ndocker-engine=27.3.1-r5\ncontainerd=2.0.0-r5\nrunc=1.2.2-r5\n",
        );
        assert_eq!(old.docker, "27.3.1-r5");
        assert_eq!(old.runc, "1.2.2-r5");
        assert!(old.update_available);
        assert!(!parse_engine_package_versions("alpine=3.22.8").update_available);
        assert!(!parse_engine_package_versions("alpine=3.100.0").update_available);
        assert!(!parse_engine_package_versions("").update_available);
    }

    #[tokio::test]
    async fn outdated_cached_rootfs_is_not_reused() {
        let dir = temp_dir("superseded");
        let path = dir.join(CACHED_ROOTFS_FILENAME);
        std::fs::write(&path, b"custom image").expect("write");
        assert!(!is_superseded_rootfs(&path).await);
        assert!(!is_superseded_rootfs(&dir.join("missing")).await);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_verified_stream_succeeds_and_renames_atomically() {
        let dir = temp_dir("sha_ok");
        let dest = dir.join(CACHED_ROOTFS_FILENAME);
        let payload = b"alpine-minirootfs-mock-payload";
        let expected = sha256_hex(payload);

        let chunks = vec![
            Ok::<&[u8], &str>(&payload[..10]),
            Ok::<&[u8], &str>(&payload[10..]),
        ];
        let written = write_verified_stream(stream::iter(chunks), &dest, &expected, 1024)
            .await
            .expect("valid stream should succeed");

        assert_eq!(written, u64::try_from(payload.len()).unwrap_or(0));
        assert_eq!(std::fs::read(&dest).expect("read dest"), payload);

        let stray_tmp = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!stray_tmp, "no .tmp file should remain");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_verified_stream_rejects_checksum_mismatch_and_preserves_existing() {
        let dir = temp_dir("sha_mismatch");
        let dest = dir.join(CACHED_ROOTFS_FILENAME);
        std::fs::write(&dest, b"existing-good-rootfs").expect("seed existing");

        let chunks = vec![Ok::<&[u8], &str>(b"tampered-bytes")];
        let err = write_verified_stream(
            stream::iter(chunks),
            &dest,
            "0000000000000000000000000000000000000000000000000000000000000000",
            1024,
        )
        .await
        .expect_err("mismatch must fail");

        assert_eq!(err.code, "ALPINE_CHECKSUM_MISMATCH");
        assert_eq!(
            std::fs::read(&dest).expect("existing preserved"),
            b"existing-good-rootfs"
        );
        let stray_tmp = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!stray_tmp, "temp file must be deleted on mismatch");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_verified_stream_aborts_when_exceeding_size_limit() {
        let dir = temp_dir("size_limit");
        let dest = dir.join(CACHED_ROOTFS_FILENAME);
        let chunks = vec![
            Ok::<&[u8], &str>(&[1u8; 64][..]),
            Ok::<&[u8], &str>(&[2u8; 64][..]),
        ];

        let err = write_verified_stream(stream::iter(chunks), &dest, "unused", 100)
            .await
            .expect_err("oversized stream must abort");

        assert_eq!(err.code, "ALPINE_DOWNLOAD_TOO_LARGE");
        assert!(!dest.exists());
        let stray_tmp = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!stray_tmp, "temp file must be deleted on size overflow");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_verified_stream_cleans_temp_on_interrupted_stream() {
        let dir = temp_dir("stream_err");
        let dest = dir.join(CACHED_ROOTFS_FILENAME);
        let chunks = vec![
            Ok::<&[u8], &str>(b"partial"),
            Err::<&[u8], &str>("connection reset by peer"),
        ];

        let err = write_verified_stream(stream::iter(chunks), &dest, "unused", 1024)
            .await
            .expect_err("interrupted stream must fail");

        assert_eq!(err.code, "ALPINE_DOWNLOAD_FAILED");
        assert!(!dest.exists());
        let stray_tmp = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!stray_tmp);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ensure_rootfs_prefers_explicit_override_without_network() {
        let dir = temp_dir("override");
        let custom = dir.join("custom-alpine.tar.gz");
        std::fs::write(&custom, b"custom-tar").expect("write custom tar");

        let resolved =
            ensure_alpine_rootfs_tarball(&dir.to_string_lossy(), Some(&custom.to_string_lossy()))
                .await
                .expect("override should resolve locally");
        assert_eq!(resolved, custom);

        let missing_err = ensure_alpine_rootfs_tarball(
            &dir.to_string_lossy(),
            Some(&dir.join("missing.tar.gz").to_string_lossy()),
        )
        .await
        .expect_err("missing override should error");
        assert_eq!(missing_err.code, "WSL_ROOTFS_NOT_FOUND");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bootstrap_alpine_docker_runs_apk_and_writes_daemon_json() {
        struct RecordingRunner {
            calls: Mutex<Vec<Vec<String>>>,
        }

        impl CommandRunner for RecordingRunner {
            fn run(&self, _program: &str, args: &[&str]) -> KeelResult<CommandOutput> {
                if let Ok(mut guard) = self.calls.lock() {
                    guard.push(args.iter().map(ToString::to_string).collect());
                }
                Ok(CommandOutput {
                    status_code: Some(0),
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }

        let runner = RecordingRunner {
            calls: Mutex::new(Vec::new()),
        };
        bootstrap_alpine_docker(&runner, "keel-wsl").expect("bootstrap succeeds");

        let calls = runner.calls.lock().expect("lock calls");
        assert!(calls.len() >= 2);
        assert!(calls[0].contains(&String::from("socat")));
        assert!(calls[0].contains(&String::from("docker-engine")));
        assert!(calls[1]
            .iter()
            .any(|arg| arg.contains("/etc/docker/daemon.json.tmp")));
    }

    #[test]
    fn parse_host_gateway_ip_validates_ipv4_and_rejects_invalid_addresses() {
        assert_eq!(
            parse_host_gateway_ip("host_gateway_ip=172.24.160.1\n"),
            Some(Ipv4Addr::new(172, 24, 160, 1))
        );
        assert_eq!(
            parse_host_gateway_ip("172.17.0.1"),
            Some(Ipv4Addr::new(172, 17, 0, 1))
        );
        assert_eq!(parse_host_gateway_ip("host_gateway_ip=0.0.0.0"), None);
        assert_eq!(parse_host_gateway_ip("host_gateway_ip=127.0.0.1"), None);
        assert_eq!(parse_host_gateway_ip("host_gateway_ip=224.0.0.1"), None);
        assert_eq!(
            parse_host_gateway_ip("host_gateway_ip=255.255.255.255"),
            None
        );
        assert_eq!(parse_host_gateway_ip("host_gateway_ip=not-an-ip"), None);
    }

    #[test]
    fn host_gateway_scripts_are_lf_only_and_atomic() {
        let sync = build_host_gateway_detect_and_sync_script();
        assert!(!sync.contains('\r'));
        assert!(sync.contains(HOST_DOCKER_INTERNAL));
        assert!(sync.contains(HOST_GATEWAY_MARKER));
        assert!(sync.contains("mv -f \"$TMP_HOSTS\" /etc/hosts"));

        let probe = build_host_gateway_readiness_probe_script();
        assert!(!probe.contains('\r'));
        assert!(probe.contains("hosts_entry=1"));
        assert!(probe.contains("host_gateway_ip="));
    }

    #[test]
    fn ensure_host_gateway_hosts_entry_uses_exec_wrapper_and_parses_ip() {
        struct GatewayRunner {
            calls: Mutex<Vec<Vec<String>>>,
        }

        impl CommandRunner for GatewayRunner {
            fn run(&self, _program: &str, args: &[&str]) -> KeelResult<CommandOutput> {
                if let Ok(mut guard) = self.calls.lock() {
                    guard.push(args.iter().map(ToString::to_string).collect());
                }
                Ok(CommandOutput {
                    status_code: Some(0),
                    success: true,
                    stdout: String::from("host_gateway_ip=172.24.96.1\n"),
                    stderr: String::new(),
                })
            }
        }

        let runner = GatewayRunner {
            calls: Mutex::new(Vec::new()),
        };
        let ip = ensure_host_gateway_hosts_entry(&runner, "keel-wsl").expect("sync succeeds");
        assert_eq!(ip, Some(Ipv4Addr::new(172, 24, 96, 1)));

        let calls = runner.calls.lock().expect("lock calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0][0..6],
            ["-d", "keel-wsl", "-u", "root", "--exec", "sh"]
        );
        assert!(calls[0][7].starts_with("eval \"$(printf '%s' '"));
    }
}
