use crate::contracts::{DockerDaemonConfig, KeelError, KeelResult};
use crate::docker::wsl_bridge::restart_dockerd;
use crate::state::KEEL_WSL_DISTRO;
use crate::wsl::{decode_windows_output, CREATE_NO_WINDOW};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::{info, warn};

/// Maximum permitted size for a PEM-encoded custom CA certificate (64 KiB).
pub const MAX_CA_CERT_BYTES: usize = 64 * 1024;

/// Maximum length of a registry host string (DNS hostname limit + optional `:port`).
const MAX_REGISTRY_HOST_LEN: usize = 259;

/// Maximum length of a registry mirror URL.
const MAX_MIRROR_URL_LEN: usize = 512;

/// Timeout for WSL file read/write commands.
const WSL_IO_TIMEOUT: Duration = Duration::from_secs(15);

const DAEMON_JSON_PATH: &str = "/etc/docker/daemon.json";
const DAEMON_JSON_TMP_PATH: &str = "/etc/docker/daemon.json.keel.tmp";
const CERTS_DIR_ROOT: &str = "/etc/docker/certs.d";
const PEM_BEGIN_MARKER: &str = "-----BEGIN CERTIFICATE-----";
const PEM_END_MARKER: &str = "-----END CERTIFICATE-----";

/// Controls whether updating `daemon.json` also reloads/restarts `dockerd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonApplyMode {
    SaveOnly,
    SaveAndRestart,
}

impl DaemonApplyMode {
    pub fn from_restart_flag(restart: bool) -> Self {
        if restart {
            Self::SaveAndRestart
        } else {
            Self::SaveOnly
        }
    }
}

/// Validated container registry host (e.g. `192.168.1.50:5000`, `registry.local`, `localhost:5000`).
/// Enforces *parse, don't validate*: guarantees zero path traversal or shell metacharacters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RegistryHost(String);

impl RegistryHost {
    pub fn parse(raw: &str) -> KeelResult<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_REGISTRY_HOST_LEN {
            return Err(KeelError::new(
                "INVALID_REGISTRY_HOST",
                "Registry host must be between 1 and 259 characters",
            ));
        }

        if trimmed.contains("..") {
            return Err(KeelError::new(
                "INVALID_REGISTRY_HOST",
                "Registry host cannot contain '..' sequences",
            ));
        }

        for ch in trimmed.chars() {
            let allowed = ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-');
            if !allowed {
                return Err(KeelError::new(
                    "INVALID_REGISTRY_HOST",
                    format!("Registry host contains disallowed character '{ch}'"),
                ));
            }
        }

        let normalized = trimmed.to_ascii_lowercase();
        let (host_part, port_part) = match normalized.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (normalized.as_str(), None),
        };

        if host_part.is_empty()
            || host_part.starts_with('.')
            || host_part.ends_with('.')
            || host_part.starts_with('-')
            || host_part.ends_with('-')
        {
            return Err(KeelError::new(
                "INVALID_REGISTRY_HOST",
                "Registry host has an invalid hostname or IP segment",
            ));
        }

        if let Some(port_str) = port_part {
            if port_str.contains(':') || port_str.is_empty() {
                return Err(KeelError::new(
                    "INVALID_REGISTRY_HOST",
                    "Registry host port must be a single numeric TCP port (1-65535)",
                ));
            }
            let port: u16 = port_str.parse().map_err(|_| {
                KeelError::new(
                    "INVALID_REGISTRY_HOST",
                    "Registry host port must be a valid TCP port (1-65535)",
                )
            })?;
            if port == 0 {
                return Err(KeelError::new(
                    "INVALID_REGISTRY_HOST",
                    "Registry host port must be greater than 0",
                ));
            }
        }

        Ok(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for RegistryHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for RegistryHost {
    type Error = KeelError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<RegistryHost> for String {
    fn from(value: RegistryHost) -> Self {
        value.0
    }
}

/// Validated registry mirror URL (`http://` or `https://` + valid [`RegistryHost`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RegistryMirrorUrl(String);

impl RegistryMirrorUrl {
    pub fn parse(raw: &str) -> KeelResult<Self> {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() || trimmed.len() > MAX_MIRROR_URL_LEN {
            return Err(KeelError::new(
                "INVALID_REGISTRY_MIRROR",
                "Registry mirror URL cannot be empty or exceed 512 characters",
            ));
        }

        if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(KeelError::new(
                "INVALID_REGISTRY_MIRROR",
                "Registry mirror URL cannot contain whitespace or control characters",
            ));
        }

        let (scheme, rest) = if let Some(after) = trimmed.strip_prefix("https://") {
            ("https://", after)
        } else if let Some(after) = trimmed.strip_prefix("http://") {
            ("http://", after)
        } else {
            return Err(KeelError::new(
                "INVALID_REGISTRY_MIRROR",
                "Registry mirror URL must start with https:// or http://",
            ));
        };

        let (host_raw, path_part) = match rest.split_once('/') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        };

        let host = RegistryHost::parse(host_raw).map_err(|_| {
            KeelError::new(
                "INVALID_REGISTRY_MIRROR",
                "Registry mirror URL contains an invalid host or port",
            )
        })?;

        if let Some(path) = path_part {
            if path.contains("..")
                || !path
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
            {
                return Err(KeelError::new(
                    "INVALID_REGISTRY_MIRROR",
                    "Registry mirror URL path contains disallowed characters",
                ));
            }
            return Ok(Self(format!("{scheme}{host}/{path}")));
        }

        Ok(Self(format!("{scheme}{host}")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RegistryMirrorUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for RegistryMirrorUrl {
    type Error = KeelError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<RegistryMirrorUrl> for String {
    fn from(value: RegistryMirrorUrl) -> Self {
        value.0
    }
}

/// Validated PEM-encoded X.509 CA certificate (bounded to 64 KiB, no NUL bytes).
#[derive(Clone, PartialEq, Eq)]
pub struct CaCertPem(String);

impl fmt::Debug for CaCertPem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaCertPem")
            .field("bytes", &self.0.len())
            .finish()
    }
}

impl CaCertPem {
    pub fn parse(raw: &str) -> KeelResult<Self> {
        if raw.len() > MAX_CA_CERT_BYTES {
            return Err(KeelError::new(
                "INVALID_CA_CERT",
                format!(
                    "CA certificate exceeds maximum allowed size of {} KiB",
                    MAX_CA_CERT_BYTES / 1024
                ),
            ));
        }

        if raw.bytes().any(|b| b == 0) {
            return Err(KeelError::new(
                "INVALID_CA_CERT",
                "CA certificate cannot contain NUL bytes",
            ));
        }

        let normalized = raw.replace("\r\n", "\n").trim().to_string();
        if normalized.is_empty() {
            return Err(KeelError::new(
                "INVALID_CA_CERT",
                "CA certificate content cannot be empty",
            ));
        }

        let Some(begin_idx) = normalized.find(PEM_BEGIN_MARKER) else {
            return Err(KeelError::new(
                "INVALID_CA_CERT",
                "CA certificate must be PEM-encoded (missing BEGIN CERTIFICATE header)",
            ));
        };
        let Some(end_idx) = normalized.find(PEM_END_MARKER) else {
            return Err(KeelError::new(
                "INVALID_CA_CERT",
                "CA certificate must be PEM-encoded (missing END CERTIFICATE footer)",
            ));
        };
        if end_idx <= begin_idx + PEM_BEGIN_MARKER.len() {
            return Err(KeelError::new(
                "INVALID_CA_CERT",
                "CA certificate PEM block is malformed",
            ));
        }

        let body = normalized[begin_idx + PEM_BEGIN_MARKER.len()..end_idx].trim();
        if body.is_empty()
            || !body
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '\n' | '\r'))
        {
            return Err(KeelError::new(
                "INVALID_CA_CERT",
                "CA certificate PEM body contains invalid characters",
            ));
        }

        Ok(Self(format!("{normalized}\n")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// ============================================================================
// Pure Non-Destructive /etc/docker/daemon.json Helpers
// ============================================================================

/// Extracts `insecure-registries` and `registry-mirrors` from raw `daemon.json` text.
/// Missing or empty content returns empty vectors.
pub fn parse_daemon_registry_fields(raw: &str) -> KeelResult<(Vec<String>, Vec<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let parsed: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
        KeelError::with_detail(
            "INVALID_DAEMON_JSON",
            "Existing /etc/docker/daemon.json is not valid JSON",
            err.to_string(),
        )
    })?;

    let Some(obj) = parsed.as_object() else {
        return Err(KeelError::new(
            "INVALID_DAEMON_JSON",
            "Existing /etc/docker/daemon.json must be a JSON object",
        ));
    };

    let extract_str_array = |key: &str| -> Vec<String> {
        obj.get(key)
            .and_then(serde_json::Value::as_array)
            .map_or_default(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
    };

    Ok((
        extract_str_array("insecure-registries"),
        extract_str_array("registry-mirrors"),
    ))
}

/// Minimum permitted `BuildKit` GC `defaultKeepStorage` retention (in GiB).
pub const MIN_BUILDKIT_KEEP_STORAGE_GB: u32 = 2;

/// Maximum permitted `BuildKit` GC `defaultKeepStorage` retention (in GiB).
pub const MAX_BUILDKIT_KEEP_STORAGE_GB: u32 = 32;

/// Default `BuildKit` GC `defaultKeepStorage` retention (in GiB).
pub const DEFAULT_BUILDKIT_KEEP_STORAGE_GB: u32 = 6;

/// Validated `BuildKit` GC `defaultKeepStorage` retention in GiB (`2..=32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildKitKeepStorageGb(u32);

impl BuildKitKeepStorageGb {
    pub fn parse(gb: u32) -> KeelResult<Self> {
        if (MIN_BUILDKIT_KEEP_STORAGE_GB..=MAX_BUILDKIT_KEEP_STORAGE_GB).contains(&gb) {
            Ok(Self(gb))
        } else {
            Err(KeelError::new(
                "INVALID_BUILDKIT_GC_STORAGE",
                format!(
                    "BuildKit GC defaultKeepStorage must be between {MIN_BUILDKIT_KEEP_STORAGE_GB} and {MAX_BUILDKIT_KEEP_STORAGE_GB} GB (got {gb} GB)"
                ),
            ))
        }
    }

    pub const fn as_gb(self) -> u32 {
        self.0
    }

    pub fn to_daemon_value(self) -> String {
        format!("{}GB", self.0)
    }
}

/// Parsed `builder.gc` settings from `/etc/docker/daemon.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildKitGcConfig {
    pub enabled: bool,
    pub keep_storage_gb: Option<u32>,
}

/// Optional update payload for `builder.gc` inside `/etc/docker/daemon.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildKitGcUpdate {
    pub enabled: Option<bool>,
    pub keep_storage_gb: Option<u32>,
}

/// Parses `"2GB"`, `"6GiB"`, `"6G"`, `"6144MB"`, or plain numbers into whole GiB (minimum 1 GiB when > 0).
fn parse_keep_storage_gb(val: &serde_json::Value) -> Option<u32> {
    if let Some(num) = val.as_u64() {
        if num == 0 {
            return None;
        }
        return u32::try_from((num / (1024 * 1024 * 1024)).max(1)).ok();
    }
    let raw = val.as_str()?.trim().to_ascii_lowercase();
    if let Some(gb) = raw
        .strip_suffix("gib")
        .or_else(|| raw.strip_suffix("gb"))
        .or_else(|| raw.strip_suffix('g'))
    {
        return gb.trim().parse::<u32>().ok().filter(|&v| v > 0);
    }
    if let Some(mb) = raw.strip_suffix("mib").or_else(|| raw.strip_suffix("mb")) {
        let m = mb.trim().parse::<u32>().ok()?;
        return Some((m / 1024).max(1));
    }
    raw.parse::<u32>().ok().filter(|&v| v > 0)
}

/// Extracts `builder.gc` settings from raw `daemon.json` text.
pub fn parse_daemon_buildkit_gc(raw: &str) -> KeelResult<BuildKitGcConfig> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(BuildKitGcConfig::default());
    }
    let parsed: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
        KeelError::with_detail(
            "INVALID_DAEMON_JSON",
            "Existing /etc/docker/daemon.json is not valid JSON",
            err.to_string(),
        )
    })?;
    let Some(obj) = parsed.as_object() else {
        return Err(KeelError::new(
            "INVALID_DAEMON_JSON",
            "Existing /etc/docker/daemon.json must be a JSON object",
        ));
    };
    let Some(gc_obj) = obj
        .get("builder")
        .and_then(|b| b.get("gc"))
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(BuildKitGcConfig::default());
    };
    let enabled = gc_obj
        .get("enabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let keep_storage_gb = gc_obj
        .get("defaultKeepStorage")
        .and_then(parse_keep_storage_gb);
    Ok(BuildKitGcConfig {
        enabled,
        keep_storage_gb,
    })
}

/// Non-destructively merges `insecure-registries` and `registry-mirrors` into existing
/// `/etc/docker/daemon.json`, preserving all other keys (`storage-driver`, `log-driver`,
/// `log-opts`, `features`, `builder.gc`, etc.).
pub fn merge_daemon_json(
    existing_raw: &str,
    insecure_registries: &[RegistryHost],
    registry_mirrors: &[RegistryMirrorUrl],
) -> KeelResult<String> {
    merge_daemon_json_with_gc(
        existing_raw,
        insecure_registries,
        registry_mirrors,
        BuildKitGcUpdate::default(),
    )
}

/// Non-destructively merges registry lists and optional `builder.gc` settings into `/etc/docker/daemon.json`.
pub fn merge_daemon_json_with_gc(
    existing_raw: &str,
    insecure_registries: &[RegistryHost],
    registry_mirrors: &[RegistryMirrorUrl],
    gc_update: BuildKitGcUpdate,
) -> KeelResult<String> {
    let trimmed = existing_raw.trim();
    let mut map = if trimmed.is_empty() {
        serde_json::Map::new()
    } else {
        let parsed: serde_json::Value = serde_json::from_str(trimmed).map_err(|err| {
            KeelError::with_detail(
                "INVALID_DAEMON_JSON",
                "Existing /etc/docker/daemon.json is not valid JSON",
                err.to_string(),
            )
        })?;
        match parsed {
            serde_json::Value::Object(obj) => obj,
            _ => {
                return Err(KeelError::new(
                    "INVALID_DAEMON_JSON",
                    "Existing /etc/docker/daemon.json must be a JSON object",
                ));
            }
        }
    };

    let mut seen_insecure = HashSet::new();
    let dedup_insecure: Vec<serde_json::Value> = insecure_registries
        .iter()
        .filter(|h| seen_insecure.insert(h.as_str()))
        .map(|h| serde_json::Value::String(h.as_str().to_string()))
        .collect();

    if dedup_insecure.is_empty() {
        map.remove("insecure-registries");
    } else {
        map.insert(
            "insecure-registries".to_string(),
            serde_json::Value::Array(dedup_insecure),
        );
    }

    let mut seen_mirrors = HashSet::new();
    let dedup_mirrors: Vec<serde_json::Value> = registry_mirrors
        .iter()
        .filter(|m| seen_mirrors.insert(m.as_str()))
        .map(|m| serde_json::Value::String(m.as_str().to_string()))
        .collect();

    if dedup_mirrors.is_empty() {
        map.remove("registry-mirrors");
    } else {
        map.insert(
            "registry-mirrors".to_string(),
            serde_json::Value::Array(dedup_mirrors),
        );
    }

    if gc_update.enabled.is_some() || gc_update.keep_storage_gb.is_some() {
        let mut builder_obj = map
            .get("builder")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut gc_obj = builder_obj
            .get("gc")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();

        if let Some(enabled) = gc_update.enabled {
            gc_obj.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
        }
        if let Some(gb) = gc_update.keep_storage_gb {
            let validated = BuildKitKeepStorageGb::parse(gb)?;
            gc_obj.insert(
                "defaultKeepStorage".to_string(),
                serde_json::Value::String(validated.to_daemon_value()),
            );
        }

        builder_obj.insert("gc".to_string(), serde_json::Value::Object(gc_obj));
        map.insert(
            "builder".to_string(),
            serde_json::Value::Object(builder_obj),
        );
    }

    let rendered =
        serde_json::to_string_pretty(&serde_json::Value::Object(map)).map_err(|err| {
            KeelError::with_detail(
                "DAEMON_JSON_ENCODE_FAILED",
                "Failed to serialize /etc/docker/daemon.json",
                err.to_string(),
            )
        })?;

    Ok(format!("{rendered}\n"))
}

/// Parses `find /etc/docker/certs.d -mindepth 2 -maxdepth 2 -name ca.crt` stdout into sorted hosts.
pub fn parse_ca_hosts_listing(stdout: &str) -> Vec<String> {
    let prefix = format!("{CERTS_DIR_ROOT}/");
    let suffix = "/ca.crt";
    let mut hosts = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            if let Some(host_str) = rest.strip_suffix(suffix) {
                if let Ok(valid) = RegistryHost::parse(host_str) {
                    if !hosts.iter().any(|h: &String| h == valid.as_str()) {
                        hosts.push(valid.into_inner());
                    }
                }
            }
        }
    }
    hosts.sort();
    hosts
}

// ============================================================================
// Safe Async WSL2 Process Helpers (Zero Shell Interpolation)
// ============================================================================

fn build_hidden_tokio_wsl(args: &[&str]) -> Command {
    let mut cmd = Command::new("wsl.exe");
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(["-d", KEEL_WSL_DISTRO, "-u", "root", "--"]);
    cmd.args(args);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd
}

async fn run_wsl_command(args: &[&str], timeout: Duration) -> KeelResult<(bool, String, String)> {
    let mut cmd = build_hidden_tokio_wsl(args);
    cmd.stdin(Stdio::null());

    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| {
            KeelError::new(
                "WSL_COMMAND_TIMEOUT",
                format!("WSL command timed out after {}s", timeout.as_secs()),
            )
        })?
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_COMMAND_FAILED",
                "Failed to execute wsl.exe for daemon configuration",
                err.to_string(),
            )
        })?;

    Ok((
        output.status.success(),
        decode_windows_output(&output.stdout),
        decode_windows_output(&output.stderr),
    ))
}

/// Writes `content` to `remote_path` inside `keel-wsl` via `stdin` pipe to `tee` (no `sh -c`).
async fn write_wsl_file_via_stdin(remote_path: &str, content: &[u8]) -> KeelResult<()> {
    let mut cmd = build_hidden_tokio_wsl(&["tee", remote_path]);
    cmd.stdin(Stdio::piped());

    let mut child = cmd.spawn().map_err(|err| {
        KeelError::with_detail(
            "WSL_WRITE_FAILED",
            format!("Failed to spawn WSL writer for '{remote_path}'"),
            err.to_string(),
        )
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(content).await.map_err(|err| {
            KeelError::with_detail(
                "WSL_WRITE_FAILED",
                format!("Failed to pipe content to '{remote_path}'"),
                err.to_string(),
            )
        })?;
        stdin.shutdown().await.map_err(|err| {
            KeelError::with_detail(
                "WSL_WRITE_FAILED",
                format!("Failed to close stdin pipe for '{remote_path}'"),
                err.to_string(),
            )
        })?;
    }

    let output = tokio::time::timeout(WSL_IO_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| {
            KeelError::new(
                "WSL_WRITE_TIMEOUT",
                format!("Timed out writing '{remote_path}' in keel-wsl"),
            )
        })?
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_WRITE_FAILED",
                format!("Failed waiting for WSL write to '{remote_path}'"),
                err.to_string(),
            )
        })?;

    if !output.status.success() {
        let stderr = decode_windows_output(&output.stderr);
        return Err(KeelError::with_detail(
            "WSL_WRITE_FAILED",
            format!("Failed to write '{remote_path}' inside keel-wsl"),
            stderr.trim().to_string(),
        ));
    }

    Ok(())
}

async fn read_daemon_json_raw() -> KeelResult<String> {
    let (ok, stdout, stderr) = run_wsl_command(&["cat", DAEMON_JSON_PATH], WSL_IO_TIMEOUT).await?;
    if ok {
        return Ok(stdout);
    }
    let lowered = stderr.to_ascii_lowercase();
    if lowered.contains("no such file") || lowered.contains("can't open") {
        return Ok(String::new());
    }
    Err(KeelError::with_detail(
        "DAEMON_CONFIG_READ_FAILED",
        "Failed to read /etc/docker/daemon.json from keel-wsl",
        stderr.trim().to_string(),
    ))
}

async fn list_custom_ca_hosts() -> KeelResult<Vec<String>> {
    let (ok, stdout, stderr) = run_wsl_command(
        &[
            "find",
            CERTS_DIR_ROOT,
            "-mindepth",
            "2",
            "-maxdepth",
            "2",
            "-name",
            "ca.crt",
        ],
        WSL_IO_TIMEOUT,
    )
    .await?;

    if ok {
        return Ok(parse_ca_hosts_listing(&stdout));
    }
    let lowered = stderr.to_ascii_lowercase();
    if lowered.contains("no such file") || lowered.contains("not found") {
        return Ok(Vec::new());
    }
    warn!(stderr = %stderr.trim(), "Could not list custom CA certificates in keel-wsl");
    Ok(Vec::new())
}

/// Reads the current Docker daemon registry and `BuildKit` GC configuration (`daemon.json` + custom CA certs).
pub async fn read_daemon_config() -> KeelResult<DockerDaemonConfig> {
    let raw = read_daemon_json_raw().await?;
    let (insecure_registries, registry_mirrors) = parse_daemon_registry_fields(&raw)?;
    let gc = parse_daemon_buildkit_gc(&raw)?;
    let custom_ca_hosts = list_custom_ca_hosts().await?;
    Ok(DockerDaemonConfig {
        insecure_registries,
        registry_mirrors,
        custom_ca_hosts,
        buildkit_gc_enabled: gc.enabled,
        buildkit_gc_keep_storage_gb: gc.keep_storage_gb,
    })
}

/// Validates and non-destructively writes registry lists and `BuildKit` GC settings to
/// `/etc/docker/daemon.json` via `stdin` pipe + atomic `mv`, optionally restarting `dockerd`.
pub async fn update_daemon_config(
    raw_insecure: &[String],
    raw_mirrors: &[String],
    gc_update: BuildKitGcUpdate,
    apply_mode: DaemonApplyMode,
) -> KeelResult<DockerDaemonConfig> {
    let insecure_hosts: Vec<RegistryHost> = raw_insecure
        .iter()
        .map(|s| RegistryHost::parse(s))
        .collect::<KeelResult<Vec<_>>>()?;

    let mirror_urls: Vec<RegistryMirrorUrl> = raw_mirrors
        .iter()
        .map(|s| RegistryMirrorUrl::parse(s))
        .collect::<KeelResult<Vec<_>>>()?;

    let existing_raw = read_daemon_json_raw().await?;
    let merged =
        merge_daemon_json_with_gc(&existing_raw, &insecure_hosts, &mirror_urls, gc_update)?;

    let (mk_ok, _, mk_err) =
        run_wsl_command(&["mkdir", "-p", "/etc/docker"], WSL_IO_TIMEOUT).await?;
    if !mk_ok {
        return Err(KeelError::with_detail(
            "DAEMON_CONFIG_WRITE_FAILED",
            "Failed to ensure /etc/docker directory in keel-wsl",
            mk_err.trim().to_string(),
        ));
    }

    write_wsl_file_via_stdin(DAEMON_JSON_TMP_PATH, merged.as_bytes()).await?;
    validate_daemon_json(DAEMON_JSON_TMP_PATH).await?;
    let (mv_ok, _, mv_err) = run_wsl_command(
        &["mv", DAEMON_JSON_TMP_PATH, DAEMON_JSON_PATH],
        WSL_IO_TIMEOUT,
    )
    .await?;
    if !mv_ok {
        return Err(KeelError::with_detail(
            "DAEMON_CONFIG_WRITE_FAILED",
            "Failed to atomically replace /etc/docker/daemon.json",
            mv_err.trim().to_string(),
        ));
    }

    info!(
        insecure_count = insecure_hosts.len(),
        mirror_count = mirror_urls.len(),
        "Updated /etc/docker/daemon.json in keel-wsl"
    );

    match apply_mode {
        DaemonApplyMode::SaveOnly => {}
        DaemonApplyMode::SaveAndRestart => {
            restart_docker_daemon().await?;
        }
    }

    read_daemon_config().await
}

/// Validates and writes a custom CA certificate to `/etc/docker/certs.d/<host>/ca.crt` via `stdin`.
pub async fn upload_custom_ca_cert(
    raw_host: &str,
    raw_pem: &str,
) -> KeelResult<DockerDaemonConfig> {
    let host = RegistryHost::parse(raw_host)?;
    let cert = CaCertPem::parse(raw_pem)?;

    let host_dir = format!("{CERTS_DIR_ROOT}/{}", host.as_str());
    let cert_path = format!("{host_dir}/ca.crt");
    let tmp_path = format!("{host_dir}/ca.crt.keel.tmp");

    let (mk_ok, _, mk_err) = run_wsl_command(&["mkdir", "-p", &host_dir], WSL_IO_TIMEOUT).await?;
    if !mk_ok {
        return Err(KeelError::with_detail(
            "CA_CERT_WRITE_FAILED",
            format!("Failed to create certificate directory for '{host}'"),
            mk_err.trim().to_string(),
        ));
    }

    write_wsl_file_via_stdin(&tmp_path, cert.as_str().as_bytes()).await?;
    let (mv_ok, _, mv_err) =
        run_wsl_command(&["mv", &tmp_path, &cert_path], WSL_IO_TIMEOUT).await?;
    if !mv_ok {
        return Err(KeelError::with_detail(
            "CA_CERT_WRITE_FAILED",
            format!("Failed to install CA certificate for '{host}'"),
            mv_err.trim().to_string(),
        ));
    }

    let _ = run_wsl_command(&["chmod", "0644", &cert_path], WSL_IO_TIMEOUT).await;
    info!(host = %host, "Installed custom registry CA certificate in keel-wsl");
    read_daemon_config().await
}

/// Deletes `/etc/docker/certs.d/<host>/ca.crt` for a validated [`RegistryHost`].
pub async fn delete_custom_ca_cert(raw_host: &str) -> KeelResult<DockerDaemonConfig> {
    let host = RegistryHost::parse(raw_host)?;
    let host_dir = format!("{CERTS_DIR_ROOT}/{}", host.as_str());
    let cert_path = format!("{host_dir}/ca.crt");

    let (rm_ok, _, rm_err) = run_wsl_command(&["rm", "-f", &cert_path], WSL_IO_TIMEOUT).await?;
    if !rm_ok {
        return Err(KeelError::with_detail(
            "CA_CERT_DELETE_FAILED",
            format!("Failed to remove CA certificate for '{host}'"),
            rm_err.trim().to_string(),
        ));
    }

    let _ = run_wsl_command(&["rmdir", &host_dir], WSL_IO_TIMEOUT).await;
    info!(host = %host, "Removed custom registry CA certificate from keel-wsl");
    read_daemon_config().await
}

/// Restarts `dockerd` inside `keel-wsl` and waits until it accepts connections again.
pub async fn restart_docker_daemon() -> KeelResult<()> {
    restart_dockerd(KEEL_WSL_DISTRO).await.map_err(|err| {
        KeelError::with_detail(
            "DAEMON_RESTART_FAILED",
            "Saved daemon.json, but dockerd did not come back up in keel-wsl. Check the settings you just changed, then restart the engine.",
            err.detail.unwrap_or(err.message),
        )
    })
}

/// Asks `dockerd` itself whether the pending config is valid, before it replaces the live one.
async fn validate_daemon_json(remote_path: &str) -> KeelResult<()> {
    let (ok, stdout, stderr) = run_wsl_command(
        &["dockerd", "--validate", "--config-file", remote_path],
        WSL_IO_TIMEOUT,
    )
    .await?;
    if ok {
        return Ok(());
    }
    let _ = run_wsl_command(&["rm", "-f", remote_path], WSL_IO_TIMEOUT).await;
    let reason = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    Err(KeelError::with_detail(
        "DAEMON_CONFIG_INVALID",
        "dockerd rejected the new configuration; the current daemon.json was left unchanged",
        reason.trim().to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_host_accepts_valid_lan_ip_port_and_domains() {
        assert_eq!(
            RegistryHost::parse("192.168.1.50:5000")
                .expect("valid ipv4:port")
                .as_str(),
            "192.168.1.50:5000"
        );
        assert_eq!(
            RegistryHost::parse("  Registry.Internal.Local:5000  ")
                .expect("normalizes lowercase")
                .as_str(),
            "registry.internal.local:5000"
        );
        assert_eq!(
            RegistryHost::parse("localhost:5000")
                .expect("localhost")
                .as_str(),
            "localhost:5000"
        );
        assert_eq!(
            RegistryHost::parse("ghcr.io").expect("domain").as_str(),
            "ghcr.io"
        );
    }

    #[test]
    fn registry_host_rejects_path_traversal_and_shell_injection() {
        let invalid_inputs = [
            "",
            "   ",
            "../etc/passwd",
            "192.168.1.1:5000; rm -rf /",
            "192.168.1.1:5000; whoami",
            "host&whoami",
            "host$(id)",
            "host`id`",
            "host/subpath",
            r"host\subpath",
            "host with spaces",
            "host\nnewline",
            "host:0",
            "host:99999",
            "host:abc",
            "host:5000:6000",
            ".leadingdot.com",
            "-leadingdash.com",
        ];

        for bad in invalid_inputs {
            let err = RegistryHost::parse(bad).expect_err(&format!("must reject '{bad}'"));
            assert_eq!(err.code, "INVALID_REGISTRY_HOST", "bad input: {bad}");
        }
    }

    #[test]
    fn ca_cert_pem_validates_format_size_and_nul_bytes() {
        let valid_pem = "-----BEGIN CERTIFICATE-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A\n-----END CERTIFICATE-----\n";
        let parsed = CaCertPem::parse(valid_pem).expect("valid pem");
        assert!(parsed.as_str().contains(PEM_BEGIN_MARKER));
        assert!(parsed.as_str().ends_with('\n'));

        // Oversized (> 64 KiB)
        let oversized = format!(
            "{PEM_BEGIN_MARKER}\n{}\n{PEM_END_MARKER}",
            "A".repeat(MAX_CA_CERT_BYTES + 16)
        );
        let err = CaCertPem::parse(&oversized).expect_err("must reject >64KiB");
        assert_eq!(err.code, "INVALID_CA_CERT");

        // Missing PEM markers / binary garbage
        let err = CaCertPem::parse("not a certificate at all").expect_err("must reject non-PEM");
        assert_eq!(err.code, "INVALID_CA_CERT");

        // NUL byte injection
        let with_nul = format!("{PEM_BEGIN_MARKER}\nMIIB\0test\n{PEM_END_MARKER}");
        let err = CaCertPem::parse(&with_nul).expect_err("must reject NUL byte");
        assert_eq!(err.code, "INVALID_CA_CERT");

        // Reversed markers
        let reversed = format!("{PEM_END_MARKER}\nMIIB\n{PEM_BEGIN_MARKER}");
        let err = CaCertPem::parse(&reversed).expect_err("must reject reversed markers");
        assert_eq!(err.code, "INVALID_CA_CERT");
    }

    #[test]
    fn merge_daemon_json_preserves_existing_keys_and_handles_empty_file() {
        let existing = r#"{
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
      "defaultKeepStorage": "2GB"
    }
  }
}"#;

        let hosts = vec![
            RegistryHost::parse("192.168.1.50:5000").expect("host 1"),
            RegistryHost::parse("192.168.1.50:5000").expect("dup host"),
            RegistryHost::parse("oms-reg.local:5000").expect("host 2"),
        ];
        let mirrors = vec![RegistryMirrorUrl::parse("https://mirror.gcr.io/").expect("mirror")];

        let merged = merge_daemon_json(existing, &hosts, &mirrors).expect("merge ok");
        let parsed: serde_json::Value = serde_json::from_str(&merged).expect("valid json");

        assert_eq!(parsed["storage-driver"], "overlay2");
        assert_eq!(parsed["log-driver"], "json-file");
        assert_eq!(parsed["log-opts"]["max-size"], "10m");
        assert_eq!(parsed["log-opts"]["max-file"], "3");
        assert_eq!(parsed["features"]["buildkit"], true);
        assert_eq!(parsed["builder"]["gc"]["enabled"], true);
        assert_eq!(parsed["builder"]["gc"]["defaultKeepStorage"], "2GB");
        assert_eq!(
            parsed["insecure-registries"],
            serde_json::json!(["192.168.1.50:5000", "oms-reg.local:5000"])
        );
        assert_eq!(
            parsed["registry-mirrors"],
            serde_json::json!(["https://mirror.gcr.io"])
        );

        // Empty file treated as valid {}
        let from_empty = merge_daemon_json("", &hosts[..1], &[]).expect("empty merge ok");
        let empty_parsed: serde_json::Value = serde_json::from_str(&from_empty).expect("json");
        assert_eq!(
            empty_parsed["insecure-registries"],
            serde_json::json!(["192.168.1.50:5000"])
        );
        assert!(empty_parsed.get("registry-mirrors").is_none());
    }

    #[test]
    fn buildkit_keep_storage_gb_validates_2_to_32_range() {
        for valid in [2, 6, 12, 32] {
            let parsed = BuildKitKeepStorageGb::parse(valid).expect("valid retention");
            assert_eq!(parsed.as_gb(), valid);
            assert_eq!(parsed.to_daemon_value(), format!("{valid}GB"));
        }

        for invalid in [0, 1, 33, 500] {
            let err = BuildKitKeepStorageGb::parse(invalid).expect_err("out of range must fail");
            assert_eq!(err.code, "INVALID_BUILDKIT_GC_STORAGE");
        }
    }

    #[test]
    fn merge_buildkit_gc_preserves_registries_mirrors_and_custom_keys() {
        let existing = r#"{
  "storage-driver": "overlay2",
  "log-driver": "json-file",
  "log-opts": {
    "max-size": "10m",
    "max-file": "3"
  },
  "dns": ["1.1.1.1"],
  "live-restore": true,
  "insecure-registries": ["192.168.1.50:5000"],
  "registry-mirrors": ["https://mirror.gcr.io"],
  "builder": {
    "gc": {
      "enabled": true,
      "defaultKeepStorage": "2GB",
      "policy": [{"keepStorage": "10GB"}]
    }
  }
}"#;
        let hosts = vec![RegistryHost::parse("192.168.1.50:5000").expect("host")];
        let mirrors = vec![RegistryMirrorUrl::parse("https://mirror.gcr.io").expect("mirror")];

        let merged = merge_daemon_json_with_gc(
            existing,
            &hosts,
            &mirrors,
            BuildKitGcUpdate {
                enabled: Some(true),
                keep_storage_gb: Some(12),
            },
        )
        .expect("merge ok");

        let val: serde_json::Value = serde_json::from_str(&merged).expect("valid json");
        assert_eq!(val["storage-driver"], "overlay2");
        assert_eq!(val["log-opts"]["max-size"], "10m");
        assert_eq!(val["log-opts"]["max-file"], "3");
        assert_eq!(val["dns"], serde_json::json!(["1.1.1.1"]));
        assert_eq!(val["live-restore"], true);
        assert_eq!(
            val["insecure-registries"],
            serde_json::json!(["192.168.1.50:5000"])
        );
        assert_eq!(
            val["registry-mirrors"],
            serde_json::json!(["https://mirror.gcr.io"])
        );
        assert_eq!(val["builder"]["gc"]["enabled"], true);
        assert_eq!(val["builder"]["gc"]["defaultKeepStorage"], "12GB");
        assert_eq!(
            val["builder"]["gc"]["policy"],
            serde_json::json!([{"keepStorage": "10GB"}])
        );
    }

    #[test]
    fn parse_and_merge_buildkit_gc_preserves_other_daemon_keys() {
        let merged = merge_daemon_json_with_gc(
            r#"{"storage-driver":"overlay2"}"#,
            &[],
            &[],
            BuildKitGcUpdate {
                enabled: Some(true),
                keep_storage_gb: Some(6),
            },
        )
        .expect("merge gc ok");

        let parsed_gc = parse_daemon_buildkit_gc(&merged).expect("parse gc ok");
        assert!(parsed_gc.enabled);
        assert_eq!(parsed_gc.keep_storage_gb, Some(6));
        let val: serde_json::Value = serde_json::from_str(&merged).expect("valid json");
        assert_eq!(val["storage-driver"], "overlay2");
        assert_eq!(val["builder"]["gc"]["defaultKeepStorage"], "6GB");
    }

    #[test]
    fn parse_ca_hosts_listing_extracts_valid_hosts_only() {
        let stdout = "\
/etc/docker/certs.d/192.168.1.50:5000/ca.crt
/etc/docker/certs.d/oms.internal/ca.crt
/etc/docker/certs.d/../bad/ca.crt
/etc/docker/certs.d/bad;host/ca.crt
";
        let hosts = parse_ca_hosts_listing(stdout);
        assert_eq!(hosts, vec!["192.168.1.50:5000", "oms.internal"]);
    }
}
