use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

// ============================================================================
// Core Error, App Info & Configuration
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeelError {
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
}

impl KeelError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(
        code: impl Into<String>,
        message: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            detail: Some(detail.into()),
        }
    }
}

impl fmt::Display for KeelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.detail {
            Some(detail) => write!(f, "[{}] {}: {}", self.code, self.message, detail),
            None => write!(f, "[{}] {}", self.code, self.message),
        }
    }
}

impl std::error::Error for KeelError {}

/// Structured internal error domain mapped cleanly into IPC-safe [`KeelError`].
#[derive(Debug, thiserror::Error)]
pub enum KeelErrorKind {
    #[error("[{code}] {message}")]
    Validation { code: String, message: String },

    #[error("[{code}] {message}")]
    NotFound { code: String, message: String },

    #[error("[{code}] {message}")]
    Io {
        code: String,
        message: String,
        #[source]
        source: std::io::Error,
        path: Option<String>,
    },

    #[error("[{code}] {message}")]
    Serialization {
        code: String,
        message: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("[{code}] {message}")]
    External {
        code: String,
        message: String,
        detail: Option<String>,
    },
}

impl KeelErrorKind {
    pub fn code(&self) -> &str {
        match self {
            Self::Validation { code, .. }
            | Self::NotFound { code, .. }
            | Self::Io { code, .. }
            | Self::Serialization { code, .. }
            | Self::External { code, .. } => code,
        }
    }
}

impl From<KeelErrorKind> for KeelError {
    fn from(kind: KeelErrorKind) -> Self {
        match kind {
            KeelErrorKind::Validation { code, message }
            | KeelErrorKind::NotFound { code, message } => Self::new(code, message),
            KeelErrorKind::Io {
                code,
                message,
                source,
                path,
            } => {
                let detail = match path {
                    Some(p) => format!("{p}: {source}"),
                    None => source.to_string(),
                };
                Self::with_detail(code, message, detail)
            }
            KeelErrorKind::Serialization {
                code,
                message,
                source,
            } => Self::with_detail(code, message, source.to_string()),
            KeelErrorKind::External {
                code,
                message,
                detail,
            } => Self {
                code,
                message,
                detail,
            },
        }
    }
}

pub type KeelResult<T> = Result<T, KeelError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ThemePreference {
    Light,
    Dark,
    #[default]
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum EngineMode {
    /// Dedicated isolated Alpine `keel-wsl` engine only; never touches Docker Desktop pipes or non-Keel distros.
    KeelIsolated,
    /// Compatibility mode: probes Docker Desktop pipes, local `DOCKER_HOST`, and any Docker-capable WSL2 distro.
    #[default]
    Auto,
}

/// Behavior when minimizing/closing the main Keel window to the system tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TrayCloseBehavior {
    /// Hides the `WebView2` window while keeping it resident in memory for instant reopen.
    HideWindow,
    /// Destroys the `WebView2` window on tray minimize (< 15 MB idle RAM) and recreates it on reopen.
    #[default]
    DestroyWebview,
}

/// WSL2 `.wslconfig` `autoMemoryReclaim` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AutoMemoryReclaimMode {
    Disabled,
    #[default]
    Gradual,
    #[serde(alias = "drop-cache", alias = "dropCache")]
    DropCache,
}

impl AutoMemoryReclaimMode {
    pub fn as_wslconfig_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Gradual => "gradual",
            Self::DropCache => "dropcache",
        }
    }

    pub fn parse_wslconfig(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "disabled" => Some(Self::Disabled),
            "gradual" => Some(Self::Gradual),
            "dropcache" | "drop-cache" => Some(Self::DropCache),
            _ => None,
        }
    }
}

impl fmt::Display for AutoMemoryReclaimMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_wslconfig_str())
    }
}

fn default_wsl_swap_gb() -> u32 {
    2
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub data_dir: String,
    pub wsl_distro: String,
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub theme: ThemePreference,
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub tray_close_behavior: TrayCloseBehavior,
    pub launch_at_login: bool,
    pub cli_shim_enabled: bool,
    pub wsl_memory_gb: u32,
    #[serde(default)]
    pub engine_mode: EngineMode,
    #[serde(default)]
    pub idle_sleep_minutes: Option<u32>,
    #[serde(default)]
    pub onboarding_resume_pending: bool,
    #[serde(default = "default_true_bool")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub include_prereleases: bool,
    #[serde(default)]
    pub last_update_check_epoch_ms: Option<i64>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            minimize_to_tray: true,
            tray_close_behavior: TrayCloseBehavior::DestroyWebview,
            launch_at_login: false,
            cli_shim_enabled: false,
            wsl_memory_gb: 4,
            engine_mode: EngineMode::Auto,
            idle_sleep_minutes: Some(10),
            onboarding_resume_pending: false,
            auto_check_updates: true,
            include_prereleases: false,
            last_update_check_epoch_ms: None,
        }
    }
}

// ============================================================================
// Docker Entities (Containers, Compose, Images, Volumes, Builds, Networks, Registry)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContainerState {
    Running,
    Paused,
    Restarting,
    Exited,
    Created,
    Dead,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortBinding {
    pub host_ip: String,
    pub host_port: Option<u16>,
    pub container_port: u16,
    pub protocol: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MountKind {
    Bind,
    Volume,
    Tmpfs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountEntry {
    pub mount_type: MountKind,
    pub source: String,
    pub destination: String,
    pub read_only: bool,
    pub is_windows_ntfs_path: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvEntry {
    pub key: String,
    pub value: String,
    pub is_secret: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSummary {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: ContainerState,
    pub status: String,
    pub compose_project: Option<String>,
    pub compose_service: Option<String>,
    pub ports: Vec<PortBinding>,
    pub created_at: i64,
    pub cpu_pct: Option<f64>,
    pub memory_mb: Option<f64>,
    pub networks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerDetail {
    pub summary: ContainerSummary,
    pub command: Vec<String>,
    pub restart_policy: String,
    pub env: Vec<EnvEntry>,
    pub mounts: Vec<MountEntry>,
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeStackSummary {
    pub project: String,
    pub working_dir: Option<String>,
    pub total_services: usize,
    pub running_services: usize,
    pub containers: Vec<ContainerSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSummary {
    pub id: String,
    pub repo_tags: Vec<String>,
    pub size_bytes: u64,
    pub created_at: i64,
    pub in_use: bool,
    pub dangling: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeSummary {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub size_bytes: Option<u64>,
    pub in_use: bool,
    pub created_at: Option<String>,
    /// Names of the containers that mount it, running or not.
    #[serde(default)]
    pub used_by: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BuildStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildStep {
    pub index: u32,
    pub command: String,
    pub cached: bool,
    pub duration_ms: u64,
    pub status: BuildStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildRecord {
    pub id: String,
    pub tag: String,
    pub context_path: String,
    pub dockerfile: String,
    pub status: BuildStatus,
    pub started_at: i64,
    pub duration_ms: u64,
    pub steps: Vec<BuildStep>,
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_steps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_steps: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildKitCacheEntry {
    pub id: String,
    pub cache_type: String,
    pub description: String,
    pub size_bytes: u64,
    pub in_use: bool,
    pub last_used_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkEndpoint {
    pub container_id: String,
    pub container_name: String,
    pub ipv4_address: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkSummary {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
    pub subnet: Option<String>,
    pub gateway: Option<String>,
    pub is_built_in: bool,
    pub endpoints: Vec<NetworkEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryProfile {
    pub id: String,
    pub server_address: String,
    pub username: String,
    pub label: String,
    pub has_stored_secret: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDeltaEvent {
    pub entity_type: String,
    pub action: String,
    pub entity_id: String,
    pub timestamp: i64,
}

// ============================================================================
// Telemetry Snapshot
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySnapshot {
    pub engine_online: bool,
    pub keel_ram_mb: f64,
    pub wsl_used_mb: f64,
    pub wsl_limit_mb: f64,
    pub cpu_pct: f64,
    pub disk_used_gb: f64,
    pub reclaimable_mb: f64,
    pub active_alerts: u32,
    pub sampled_at: i64,
    #[serde(default)]
    pub running_containers: u32,
    #[serde(default)]
    pub total_containers: u32,
    #[serde(default)]
    pub active_endpoint: Option<String>,
    #[serde(default)]
    pub wsl_distro: Option<String>,
    #[serde(default)]
    pub containers_ram_mb: f64,
    /// One entry per running container; metrics are `None` until they have been read.
    #[serde(default)]
    pub container_usage: Vec<ContainerUsage>,
}

/// CPU and memory use of one running container.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerUsage {
    pub id: String,
    /// 100 means one full CPU core.
    pub cpu_pct: Option<f64>,
    pub memory_mb: Option<f64>,
    pub memory_limit_mb: Option<f64>,
}

// ============================================================================
// WSL2 Provisioning, Config & VHDX Hygiene
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslRecommendedProfile {
    pub host_ram_gb: u32,
    pub available_disk_gb: Option<u32>,
    pub memory_limit_gb: u32,
    pub swap_gb: u32,
    pub auto_memory_reclaim: AutoMemoryReclaimMode,
    pub gui_applications: bool,
    pub memory_options_gb: Vec<u32>,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslStatus {
    pub wsl_installed: bool,
    pub distro_exists: bool,
    pub distro_running: bool,
    pub distro_name: String,
    pub vhdx_path: Option<String>,
    pub vhdx_size_bytes: Option<u64>,
    pub memory_limit_gb: u32,
    #[serde(default = "default_wsl_swap_gb")]
    pub swap_gb: u32,
    #[serde(default)]
    pub auto_memory_reclaim: AutoMemoryReclaimMode,
    #[serde(default = "default_true")]
    pub sparse_vhd: bool,
    #[serde(default = "default_true")]
    pub dns_tunneling: bool,
    #[serde(default = "default_true")]
    pub auto_proxy: bool,
    #[serde(default)]
    pub gui_applications: bool,
    pub cli_shim_installed: bool,
    #[serde(default)]
    pub wslconfig_exists: bool,
    #[serde(default)]
    pub recommended: Option<WslRecommendedProfile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslConfigUpdate {
    pub memory_limit_gb: u32,
    #[serde(default = "default_wsl_swap_gb")]
    pub swap_gb: u32,
    #[serde(default)]
    pub auto_memory_reclaim: AutoMemoryReclaimMode,
    #[serde(default = "default_true")]
    pub sparse_vhd: bool,
    #[serde(default = "default_true")]
    pub dns_tunneling: bool,
    #[serde(default = "default_true")]
    pub auto_proxy: bool,
    #[serde(default)]
    pub gui_applications: bool,
    #[serde(default)]
    pub host_address_loopback: Option<bool>,
}

impl Default for WslConfigUpdate {
    fn default() -> Self {
        Self {
            memory_limit_gb: 4,
            swap_gb: 2,
            auto_memory_reclaim: AutoMemoryReclaimMode::Gradual,
            sparse_vhd: true,
            dns_tunneling: true,
            auto_proxy: true,
            gui_applications: false,
            host_address_loopback: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VhdxCompactResult {
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub reclaimed_bytes: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDaemonConfig {
    pub insecure_registries: Vec<String>,
    pub registry_mirrors: Vec<String>,
    pub custom_ca_hosts: Vec<String>,
    #[serde(default)]
    pub buildkit_gc_enabled: bool,
    /// `BuildKit` GC `defaultKeepStorage` in GiB (validated to `2..=32 GB` on write).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "buildkitKeepStorageGb"
    )]
    pub buildkit_gc_keep_storage_gb: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDaemonConfigUpdate {
    pub insecure_registries: Vec<String>,
    pub registry_mirrors: Vec<String>,
    pub restart_daemon: bool,
    #[serde(default)]
    pub buildkit_gc_enabled: Option<bool>,
    /// Optional `BuildKit` GC `defaultKeepStorage` update in GiB (validated to `2..=32 GB`).
    #[serde(default, alias = "buildkitKeepStorageGb")]
    pub buildkit_gc_keep_storage_gb: Option<u32>,
}

// ============================================================================
// Dev Radar (Host / WSL2 / Docker Ports, Services & AI/MCP Orphans)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RadarSource {
    Host,
    Wsl2,
    Docker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadarPortEntry {
    pub pid: u32,
    pub process_name: String,
    pub source: RadarSource,
    pub local_address: String,
    pub local_port: u16,
    pub protocol: String,
    pub command: String,
    pub is_web_service: bool,
    pub is_protected: bool,
    pub conflict: bool,
    pub container_id: Option<String>,
    pub process_start_time: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadarServiceEntry {
    pub pid: u32,
    pub name: String,
    pub framework: String,
    pub port: u16,
    pub memory_mb: f64,
    pub url: String,
    pub source: RadarSource,
    pub process_start_time: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadarMcpProcess {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub command: String,
    pub memory_mb: f64,
    pub orphaned: bool,
    pub process_start_time: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevRadarReport {
    pub scanned_at: i64,
    pub wsl_online: bool,
    pub ports: Vec<RadarPortEntry>,
    pub services: Vec<RadarServiceEntry>,
    pub mcp_processes: Vec<RadarMcpProcess>,
    pub conflict_count: u32,
    pub orphan_count: u32,
    pub orphan_ram_mb: f64,
}

// ============================================================================
// Database Studio Schemas
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DbEngine {
    Postgres,
    Mysql,
    Mariadb,
    Redis,
    Sqlite,
    Libsql,
    Mongodb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DbConnectionSource {
    Docker,
    Manual,
}

/// TLS/SSL enforcement mode for database connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", try_from = "String")]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl SslMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
            Self::VerifyCa => "verify-ca",
            Self::VerifyFull => "verify-full",
        }
    }
}

impl std::fmt::Display for SslMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SslMode {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "disable" | "disabled" => Ok(Self::Disable),
            "prefer" | "preferred" => Ok(Self::Prefer),
            "require" | "required" => Ok(Self::Require),
            "verify-ca" | "verify_ca" | "verifyca" => Ok(Self::VerifyCa),
            "verify-full" | "verify_full" | "verifyfull" | "verify-identity"
            | "verify_identity" => Ok(Self::VerifyFull),
            other => Err(format!(
                "invalid sslMode '{other}': expected disable, prefer, require, verify-ca, or verify-full"
            )),
        }
    }
}

impl TryFrom<String> for SslMode {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbConnectionProfile {
    pub id: String,
    pub name: String,
    pub engine: DbEngine,
    pub source: DbConnectionSource,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub container_id: Option<String>,
    pub container_running: bool,
    pub has_password: bool,
    #[serde(default)]
    pub ssl_mode: SslMode,
    #[serde(default)]
    pub ca_cert_path: Option<String>,
    /// Keel refuses every change through this connection.
    #[serde(default)]
    pub read_only: bool,
}

/// Event/status payload emitted when a database pool health check triggers reconnect or fails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbHealthStatus {
    pub connection_id: String,
    pub healthy: bool,
    pub reconnected: bool,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbSchemaTable {
    pub schema: String,
    pub name: String,
    pub row_estimate: Option<i64>,
    pub has_primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbColumnDef {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub default_value: Option<String>,
}

/// Largest integer JavaScript represents exactly (`Number.MAX_SAFE_INTEGER`).
pub const MAX_SAFE_JS_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum DbCellValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
}

impl Serialize for DbCellValue {
    /// Integers JavaScript would round are sent as strings, so a `BIGINT` key shown in the grid is
    /// the key stored in the table.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(b) => serializer.serialize_bool(*b),
            Self::Int(i) if i.unsigned_abs() > MAX_SAFE_JS_INTEGER.unsigned_abs() => {
                serializer.serialize_str(&i.to_string())
            }
            Self::Int(i) => serializer.serialize_i64(*i),
            Self::Float(f) => serializer.serialize_f64(*f),
            Self::String(s) => serializer.serialize_str(s),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbRowPage {
    pub schema: String,
    pub table: String,
    pub columns: Vec<DbColumnDef>,
    pub rows: Vec<HashMap<String, DbCellValue>>,
    pub total_count: u64,
    pub limit: u32,
    pub offset: u32,
    pub has_primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlQueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbCellValue>>,
    pub affected_rows: Option<u64>,
    pub duration_ms: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum ConstraintKind {
    PrimaryKey,
    Unique,
    Check,
    ForeignKey,
    Exclusion,
    Other(String),
}

impl ConstraintKind {
    /// Parses a SQL catalog constraint type or `PostgreSQL` `contype` into a typed variant.
    pub fn from_catalog(raw: &str) -> Self {
        let trimmed = raw.trim();
        match trimmed.to_ascii_uppercase().as_str() {
            "PRIMARY KEY" | "P" => Self::PrimaryKey,
            "UNIQUE" | "U" => Self::Unique,
            "CHECK" | "C" => Self::Check,
            "FOREIGN KEY" | "F" => Self::ForeignKey,
            "EXCLUSION" | "X" => Self::Exclusion,
            _ => Self::Other(trimmed.to_string()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::PrimaryKey => "PRIMARY KEY",
            Self::Unique => "UNIQUE",
            Self::Check => "CHECK",
            Self::ForeignKey => "FOREIGN KEY",
            Self::Exclusion => "EXCLUSION",
            Self::Other(other) => other.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbIndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    pub method: String,
    pub predicate: Option<String>,
    pub definition: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbForeignKeyInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub referenced_schema: String,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
    pub on_delete: String,
    pub on_update: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbConstraintInfo {
    pub name: String,
    pub kind: ConstraintKind,
    pub columns: Vec<String>,
    pub expression: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbTableStructure {
    pub schema: String,
    pub table: String,
    pub engine: DbEngine,
    pub columns: Vec<DbColumnDef>,
    pub indexes: Vec<DbIndexInfo>,
    pub foreign_keys: Vec<DbForeignKeyInfo>,
    pub constraints: Vec<DbConstraintInfo>,
    pub ddl: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum RedisKeyType {
    String,
    List,
    Set,
    Zset,
    Hash,
    Stream,
    None,
    Other(String),
}

impl RedisKeyType {
    /// Parses the string returned by Redis `TYPE <key>`.
    pub fn from_redis_type(raw: &str) -> Self {
        let trimmed = raw.trim();
        match trimmed.to_ascii_lowercase().as_str() {
            "string" => Self::String,
            "list" => Self::List,
            "set" => Self::Set,
            "zset" => Self::Zset,
            "hash" => Self::Hash,
            "stream" => Self::Stream,
            "none" => Self::None,
            _ => Self::Other(trimmed.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::String => "string",
            Self::List => "list",
            Self::Set => "set",
            Self::Zset => "zset",
            Self::Hash => "hash",
            Self::Stream => "stream",
            Self::None => "none",
            Self::Other(other) => other.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisScanRequest {
    pub pattern: Option<String>,
    pub cursor: u64,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisKeyEntry {
    pub key: String,
    pub key_type: RedisKeyType,
    pub value_preview: String,
    pub ttl: i64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisScanPage {
    pub keys: Vec<RedisKeyEntry>,
    pub next_cursor: u64,
    pub has_more: bool,
    pub total_dbsize: Option<u64>,
}

// ============================================================================
// SQL Console History, Saved Snippets & EXPLAIN Contracts (TKT-KEEL-46)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SqlExecutionStatus {
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlHistoryEntry {
    pub id: String,
    pub connection_id: String,
    pub db_name: Option<String>,
    pub sql: String,
    pub sql_truncated: bool,
    pub duration_ms: u64,
    pub status: SqlExecutionStatus,
    pub row_count: Option<u64>,
    pub affected_rows: Option<u64>,
    pub error: Option<String>,
    pub executed_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlSnippet {
    pub id: String,
    pub name: String,
    pub sql: String,
    pub description: Option<String>,
    pub connection_id: Option<String>,
    pub engine: Option<DbEngine>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSqlSnippetInput {
    pub id: Option<String>,
    pub name: String,
    pub sql: String,
    pub description: Option<String>,
    pub connection_id: Option<String>,
    pub engine: Option<DbEngine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExplainMode {
    #[default]
    Plan,
    Analyze,
}

// ============================================================================
// Table & Database DDL Management (TKT-KEEL-49)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum DdlColumnType {
    Text,
    Varchar(u16),
    Integer,
    BigInt,
    Boolean,
    Numeric,
    TimestampTz,
    Uuid,
    Jsonb,
    Blob,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum DdlColumnDefault {
    #[default]
    None,
    Now,
    UuidGen,
    Bool(bool),
    Int(i64),
    Literal(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DdlColumnSpec {
    pub name: String,
    pub column_type: DdlColumnType,
    pub nullable: bool,
    pub is_primary_key: bool,
    #[serde(default)]
    pub default_value: DdlColumnDefault,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTableRequest {
    pub connection_id: String,
    pub schema: Option<String>,
    pub table_name: String,
    pub columns: Vec<DdlColumnSpec>,
    #[serde(default)]
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TruncateTableRequest {
    pub connection_id: String,
    pub schema: String,
    pub table_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropTableRequest {
    pub connection_id: String,
    pub schema: String,
    pub table_name: String,
    pub confirm_name: String,
    #[serde(default)]
    pub cascade: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDatabaseRequest {
    pub connection_id: String,
    pub database_name: String,
    #[serde(default)]
    pub if_not_exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropDatabaseRequest {
    pub connection_id: String,
    pub database_name: String,
    pub confirm_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DdlExecutionResult {
    pub statement: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DropDatabaseResult {
    pub statement: String,
    pub message: String,
    pub next_active_database: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keel_error_serializes_to_camel_case_contract() {
        let err = KeelError::with_detail("IMAGE_IN_USE", "Image is used by container", "pg-dev");
        let value = serde_json::to_value(&err).expect("serialize KeelError");
        assert_eq!(value["code"], "IMAGE_IN_USE");
        assert_eq!(value["message"], "Image is used by container");
        assert_eq!(value["detail"], "pg-dev");
    }

    #[test]
    fn telemetry_snapshot_serializes_camel_case_keys() {
        let snap = TelemetrySnapshot {
            engine_online: true,
            keel_ram_mb: 12.4,
            wsl_used_mb: 512.0,
            wsl_limit_mb: 4096.0,
            cpu_pct: 1.5,
            disk_used_gb: 3.2,
            reclaimable_mb: 240.0,
            active_alerts: 2,
            sampled_at: 1_764_670_000,
            running_containers: 3,
            total_containers: 5,
            active_endpoint: Some("//./pipe/docker_engine".to_string()),
            wsl_distro: Some("keel-wsl".to_string()),
            containers_ram_mb: 192.5,
            container_usage: vec![ContainerUsage {
                id: "abc".to_string(),
                cpu_pct: Some(1.5),
                memory_mb: Some(192.5),
                memory_limit_mb: Some(1024.0),
            }],
        };
        let value = serde_json::to_value(&snap).expect("serialize TelemetrySnapshot");
        assert_eq!(value["engineOnline"], true);
        assert_eq!(value["keelRamMb"], 12.4);
        assert_eq!(value["wslUsedMb"], 512.0);
        assert_eq!(value["wslLimitMb"], 4096.0);
        assert_eq!(value["activeAlerts"], 2);
        assert_eq!(value["runningContainers"], 3);
        assert_eq!(value["totalContainers"], 5);
        assert_eq!(value["activeEndpoint"], "//./pipe/docker_engine");
        assert_eq!(value["wslDistro"], "keel-wsl");
    }

    #[test]
    fn telemetry_snapshot_deserializes_legacy_payload_with_defaults() {
        let legacy_json = r#"{
            "engineOnline": true,
            "keelRamMb": 24.0,
            "wslUsedMb": 1024.0,
            "wslLimitMb": 4096.0,
            "cpuPct": 2.5,
            "diskUsedGb": 4.1,
            "reclaimableMb": 128.0,
            "activeAlerts": 0,
            "sampledAt": 1764670000
        }"#;
        let snap: TelemetrySnapshot =
            serde_json::from_str(legacy_json).expect("deserialize legacy TelemetrySnapshot");
        assert_eq!(snap.running_containers, 0);
        assert_eq!(snap.total_containers, 0);
        assert_eq!(snap.active_endpoint, None);
        assert_eq!(snap.wsl_distro, None);
    }

    #[test]
    fn app_config_defaults_match_spec() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.theme, ThemePreference::System);
        assert!(cfg.minimize_to_tray);
        assert!(!cfg.launch_at_login);
        assert_eq!(cfg.wsl_memory_gb, 4);
        assert_eq!(cfg.engine_mode, EngineMode::Auto);
        assert!(!cfg.onboarding_resume_pending);
    }

    #[test]
    fn engine_mode_serializes_as_kebab_case_and_defaults_to_auto() {
        assert_eq!(
            serde_json::to_value(EngineMode::KeelIsolated).expect("serialize KeelIsolated"),
            "keel-isolated"
        );
        assert_eq!(
            serde_json::to_value(EngineMode::Auto).expect("serialize Auto"),
            "auto"
        );

        let legacy_cfg_json = r#"{
            "theme": "dark",
            "minimizeToTray": true,
            "launchAtLogin": false,
            "cliShimEnabled": false,
            "wslMemoryGb": 4
        }"#;
        let parsed: AppConfig =
            serde_json::from_str(legacy_cfg_json).expect("deserialize legacy AppConfig");
        assert_eq!(parsed.engine_mode, EngineMode::Auto);
    }

    #[test]
    fn keel_error_kind_maps_to_wire_error_preserving_json_shape() {
        let io_kind = KeelErrorKind::Io {
            code: "CONFIG_WRITE_FAILED".to_string(),
            message: "Failed to write file".to_string(),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied"),
            path: Some("C:/keel/config.json".to_string()),
        };
        assert_eq!(io_kind.code(), "CONFIG_WRITE_FAILED");

        let ipc_err: KeelError = io_kind.into();
        let value = serde_json::to_value(&ipc_err).expect("serialize KeelError");
        assert_eq!(value["code"], "CONFIG_WRITE_FAILED");
        assert_eq!(value["message"], "Failed to write file");
        assert_eq!(value["detail"], "C:/keel/config.json: access denied");
    }

    #[test]
    fn ssl_mode_parses_via_try_from_and_legacy_profile_defaults_to_prefer() {
        assert_eq!(
            serde_json::from_str::<SslMode>(r#""disable""#).expect("disable"),
            SslMode::Disable
        );
        assert_eq!(
            serde_json::from_str::<SslMode>(r#""prefer""#).expect("prefer"),
            SslMode::Prefer
        );
        assert_eq!(
            serde_json::from_str::<SslMode>(r#""require""#).expect("require"),
            SslMode::Require
        );
        assert_eq!(
            serde_json::from_str::<SslMode>(r#""verify-ca""#).expect("verify-ca"),
            SslMode::VerifyCa
        );
        assert_eq!(
            serde_json::from_str::<SslMode>(r#""verify-full""#).expect("verify-full"),
            SslMode::VerifyFull
        );
        assert!(serde_json::from_str::<SslMode>(r#""bogus""#).is_err());

        let legacy_profile_json = r#"{
            "id": "manual:legacy-1",
            "name": "legacy-pg",
            "engine": "postgres",
            "source": "manual",
            "host": "127.0.0.1",
            "port": 5432,
            "database": "app",
            "username": "postgres",
            "containerId": null,
            "containerRunning": true,
            "hasPassword": true
        }"#;
        let parsed: DbConnectionProfile =
            serde_json::from_str(legacy_profile_json).expect("deserialize legacy profile");
        assert_eq!(parsed.ssl_mode, SslMode::Prefer);
        assert_eq!(parsed.ca_cert_path, None);
    }
}

#[cfg(test)]
mod cell_value_tests {
    use super::*;

    #[test]
    fn integers_beyond_js_precision_travel_as_strings() {
        let json = |cell: &DbCellValue| serde_json::to_string(cell).unwrap_or_default();
        assert_eq!(
            json(&DbCellValue::Int(9_007_199_254_740_991)),
            "9007199254740991"
        );
        assert_eq!(
            json(&DbCellValue::Int(9_007_199_254_740_993)),
            "\"9007199254740993\""
        );
        assert_eq!(
            json(&DbCellValue::Int(i64::MIN)),
            "\"-9223372036854775808\""
        );
        assert_eq!(json(&DbCellValue::Null), "null");
        assert_eq!(json(&DbCellValue::Float(1.5)), "1.5");
    }
}
