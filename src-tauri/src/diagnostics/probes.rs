use crate::contracts::{AutoMemoryReclaimMode, KeelResult};
use crate::docker::client::{BackoffPolicy, DockerClient};
use crate::docker::mtls_relay::build_single_line_wsl_sh_wrapper;
use crate::state::{AppState, KEEL_WSL_DISTRO};
use crate::wsl::alpine_bootstrap::{
    build_host_gateway_readiness_probe_script, parse_host_gateway_ip,
};
use crate::wsl::config_merge::{self, WslNetworkingMode};
use crate::wsl::hardware::find_available_disk_bytes;
use crate::wsl::{
    build_hidden_command, decode_windows_output, resolve_vhdx_path, resolve_wslconfig_path,
    CommandOutput, CommandRunner, SystemCommandRunner,
};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};

const BYTES_PER_MIB: u64 = 1024 * 1024;
const DOCKER_HOST_PING_TIMEOUT_MS: u64 = 2_000;
const PIPE_PING_TIMEOUT_MS: u64 = 2_000;

/// Registry location and value where `DOCKER_HOST` may be persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryDockerHost {
    pub source: String,
    pub raw_value: String,
}

/// Running competing container engine process (e.g., Docker Desktop).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherEngineProcess {
    pub name: String,
    pub ram_mb: u64,
}

/// Parsed snapshot of `%USERPROFILE%\.wslconfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslConfigSnapshot {
    pub exists: bool,
    pub path: String,
    pub has_memory_cap: bool,
    pub memory_limit_gb: u32,
    pub has_auto_memory_reclaim: bool,
    pub auto_memory_reclaim: AutoMemoryReclaimMode,
    pub networking_mode: WslNetworkingMode,
    pub host_address_loopback: Option<bool>,
}

/// Read-only readiness probe for `host.docker.internal` inside `keel-wsl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostGatewayProbe {
    pub hosts_entry_present: bool,
    pub host_gateway_ip: Option<String>,
}

/// Disk size and free space around `keel-wsl`'s `ext4.vhdx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInspection {
    pub data_dir: String,
    pub vhdx_path: String,
    pub vhdx_size_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

/// Read-only OS/WSL/Docker probes abstracted behind a trait for deterministic unit tests.
pub trait DiagnosticsProbe: Send + Sync {
    fn run_wsl_status(&self) -> KeelResult<CommandOutput>;
    fn run_wsl_list_verbose(&self) -> KeelResult<CommandOutput>;
    fn ping_keel_wsl_dockerd(&self) -> KeelResult<String>;
    fn ping_endpoint<'a>(
        &'a self,
        endpoint: &'a str,
        timeout_ms: u64,
    ) -> Pin<Box<dyn Future<Output = KeelResult<()>> + Send + 'a>>;
    fn run_docker_context_show(&self) -> KeelResult<CommandOutput>;
    fn env_docker_host(&self) -> Option<String>;
    fn registry_docker_hosts(&self) -> Vec<RegistryDockerHost>;
    fn running_other_engines(&self) -> Vec<OtherEngineProcess>;
    fn inspect_wsl_config(&self) -> WslConfigSnapshot;
    fn inspect_host_gateway(&self) -> KeelResult<HostGatewayProbe>;
    fn inspect_disk_status(&self) -> DiskInspection;
    fn is_keel_sleeping(&self) -> bool;
}

/// Live system implementation of [`DiagnosticsProbe`].
#[derive(Debug, Clone)]
pub struct SystemDiagnosticsProbe {
    data_dir: String,
}

impl SystemDiagnosticsProbe {
    pub fn new(data_dir: impl Into<String>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    pub fn from_default_env() -> Self {
        Self::new(AppState::resolve_default_data_dir())
    }
}

impl DiagnosticsProbe for SystemDiagnosticsProbe {
    fn run_wsl_status(&self) -> KeelResult<CommandOutput> {
        SystemCommandRunner.run("wsl.exe", &["--status"])
    }

    fn run_wsl_list_verbose(&self) -> KeelResult<CommandOutput> {
        SystemCommandRunner.run("wsl.exe", &["--list", "--verbose"])
    }

    fn ping_keel_wsl_dockerd(&self) -> KeelResult<String> {
        // socat and dockerd live inside keel-wsl; send an HTTP _ping directly to the Unix socket.
        let script = "if command -v socat >/dev/null 2>&1; then printf 'GET /_ping HTTP/1.0\\r\\n\\r\\n' | socat -t 2 - UNIX-CONNECT:/var/run/docker.sock; elif command -v curl >/dev/null 2>&1; then curl -sf --max-time 2 --unix-socket /var/run/docker.sock http://localhost/_ping; else docker info --format '{{.ServerVersion}}'; fi";
        let out = SystemCommandRunner.run(
            "wsl.exe",
            &["-d", KEEL_WSL_DISTRO, "--", "sh", "-c", script],
        )?;
        if out.success && (out.stdout.contains("OK") || !out.stdout.trim().is_empty()) {
            let line = out
                .stdout
                .lines()
                .last()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("OK")
                .to_string();
            Ok(line)
        } else {
            let detail = if out.stderr.trim().is_empty() {
                out.stdout.trim().to_string()
            } else {
                out.stderr.trim().to_string()
            };
            Err(crate::contracts::KeelError::new(
                "DOCKERD_PING_FAILED",
                if detail.is_empty() {
                    String::from("dockerd inside keel-wsl did not respond to _ping")
                } else {
                    detail
                },
            ))
        }
    }

    fn ping_endpoint<'a>(
        &'a self,
        endpoint: &'a str,
        timeout_ms: u64,
    ) -> Pin<Box<dyn Future<Output = KeelResult<()>> + Send + 'a>> {
        Box::pin(async move {
            let clamped =
                timeout_ms.clamp(250, PIPE_PING_TIMEOUT_MS.max(DOCKER_HOST_PING_TIMEOUT_MS));
            let fut =
                DockerClient::connect_endpoint_and_ping(endpoint, BackoffPolicy::new(1, 100, 200));
            match tokio::time::timeout(Duration::from_millis(clamped), fut).await {
                Ok(Ok(_client)) => Ok(()),
                Ok(Err(err)) => Err(err),
                Err(_) => Err(crate::contracts::KeelError::new(
                    "PING_TIMEOUT",
                    format!("Timed out after {clamped} ms probing endpoint"),
                )),
            }
        })
    }

    fn run_docker_context_show(&self) -> KeelResult<CommandOutput> {
        SystemCommandRunner.run("docker.exe", &["context", "show"])
    }

    fn env_docker_host(&self) -> Option<String> {
        std::env::var("DOCKER_HOST")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    fn registry_docker_hosts(&self) -> Vec<RegistryDockerHost> {
        let mut found = Vec::new();
        let targets = [
            ("HKCU\\Environment", "HKCU\\Environment"),
            (
                "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
                "HKLM\\...\\Environment",
            ),
        ];

        for (full_key, label) in targets {
            let mut cmd = build_hidden_command("reg.exe");
            cmd.args(["query", full_key, "/v", "DOCKER_HOST"]);
            let Ok(output) = cmd.output() else {
                continue;
            };
            if !output.status.success() {
                continue;
            }
            let stdout = decode_windows_output(&output.stdout);
            if let Some(val) = parse_reg_query_value(&stdout, "DOCKER_HOST") {
                found.push(RegistryDockerHost {
                    source: label.to_string(),
                    raw_value: val,
                });
            }
        }
        found
    }

    fn running_other_engines(&self) -> Vec<OtherEngineProcess> {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing().with_memory()),
        );
        sys.refresh_processes(ProcessesToUpdate::All, true);

        let mut results = Vec::new();
        for process in sys.processes().values() {
            let name = process.name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if lower == "com.docker.backend.exe"
                || lower == "docker desktop.exe"
                || lower == "com.docker.build.exe"
                || lower == "com.docker.dev-environments.exe"
                || lower == "podman.exe"
            {
                let ram_mb = process.memory() / BYTES_PER_MIB;
                results.push(OtherEngineProcess { name, ram_mb });
            }
        }
        results
    }

    fn inspect_wsl_config(&self) -> WslConfigSnapshot {
        let Ok(path) = resolve_wslconfig_path() else {
            return WslConfigSnapshot {
                exists: false,
                path: String::from("%USERPROFILE%\\.wslconfig"),
                has_memory_cap: false,
                memory_limit_gb: 0,
                has_auto_memory_reclaim: false,
                auto_memory_reclaim: AutoMemoryReclaimMode::Disabled,
                networking_mode: WslNetworkingMode::Nat,
                host_address_loopback: None,
            };
        };

        let path_str = path.to_string_lossy().to_string();
        if !path.exists() {
            return WslConfigSnapshot {
                exists: false,
                path: path_str,
                has_memory_cap: false,
                memory_limit_gb: 0,
                has_auto_memory_reclaim: false,
                auto_memory_reclaim: AutoMemoryReclaimMode::Disabled,
                networking_mode: WslNetworkingMode::Nat,
                host_address_loopback: None,
            };
        }

        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let (has_memory_cap, has_auto_memory_reclaim) = detect_wslconfig_keys(&content);
        let parsed = config_merge::read_wsl_config(&path).unwrap_or_default();
        let networking = config_merge::inspect_wslconfig_networking(&content);

        WslConfigSnapshot {
            exists: true,
            path: path_str,
            has_memory_cap,
            memory_limit_gb: parsed.memory_limit_gb,
            has_auto_memory_reclaim,
            auto_memory_reclaim: parsed.auto_memory_reclaim,
            networking_mode: networking.networking_mode,
            host_address_loopback: networking.host_address_loopback,
        }
    }

    fn inspect_host_gateway(&self) -> KeelResult<HostGatewayProbe> {
        let wrapper = build_single_line_wsl_sh_wrapper(build_host_gateway_readiness_probe_script());
        let out = SystemCommandRunner.run(
            "wsl.exe",
            &[
                "-d",
                KEEL_WSL_DISTRO,
                "-u",
                "root",
                "--exec",
                "sh",
                "-c",
                &wrapper,
            ],
        )?;
        if !out.success {
            let detail = if out.stderr.trim().is_empty() {
                out.stdout.trim().to_string()
            } else {
                out.stderr.trim().to_string()
            };
            return Err(crate::contracts::KeelError::new(
                "HOST_GATEWAY_PROBE_FAILED",
                if detail.is_empty() {
                    String::from("Failed probing host.docker.internal inside keel-wsl")
                } else {
                    detail
                },
            ));
        }
        Ok(parse_host_gateway_probe(&out.stdout))
    }

    fn inspect_disk_status(&self) -> DiskInspection {
        let vhdx = resolve_vhdx_path(&self.data_dir);
        let vhdx_size_bytes = std::fs::metadata(&vhdx).ok().map(|meta| meta.len());
        let free_probe_target = vhdx
            .parent()
            .filter(|parent| parent.exists())
            .unwrap_or_else(|| Path::new(&self.data_dir));
        let free_bytes = find_available_disk_bytes(free_probe_target);

        DiskInspection {
            data_dir: self.data_dir.clone(),
            vhdx_path: vhdx.to_string_lossy().to_string(),
            vhdx_size_bytes,
            free_bytes,
        }
    }

    fn is_keel_sleeping(&self) -> bool {
        crate::docker::is_named_pipe_sleeping()
    }
}

/// Parse `reg.exe query <key> /v <value>` stdout to extract the string value.
pub fn parse_reg_query_value(stdout: &str, value_name: &str) -> Option<String> {
    let target = value_name.to_ascii_lowercase();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with(&target) {
            continue;
        }
        // Standard `reg query` format: `<Name>    REG_SZ    <Value>`
        let rest = trimmed[value_name.len()..].trim_start();
        let mut parts = rest.splitn(2, char::is_whitespace);
        let reg_type = parts.next().unwrap_or_default();
        if !reg_type.to_ascii_uppercase().starts_with("REG_") {
            continue;
        }
        let value = parts.next().unwrap_or_default().trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Inspect `.wslconfig` text for explicit `memory` and `autoMemoryReclaim` assignments.
pub fn detect_wslconfig_keys(content: &str) -> (bool, bool) {
    let mut section = String::new();
    let mut has_memory = false;
    let mut has_reclaim = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
            section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((key, _val)) = trimmed.split_once('=') else {
            continue;
        };
        let key_norm = key.trim().to_ascii_lowercase();
        if section == "wsl2" && key_norm == "memory" {
            has_memory = true;
        } else if (section == "wsl2" || section == "experimental")
            && key_norm == "automemoryreclaim"
        {
            has_reclaim = true;
        }
    }
    (has_memory, has_reclaim)
}

/// Parses stdout from [`build_host_gateway_readiness_probe_script`] into a [`HostGatewayProbe`].
pub fn parse_host_gateway_probe(stdout: &str) -> HostGatewayProbe {
    let mut hosts_entry_present = false;
    let mut host_gateway_ip = None;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed == "hosts_entry=1" {
            hosts_entry_present = true;
        } else if let Some(ip) = parse_host_gateway_ip(trimmed) {
            host_gateway_ip = Some(ip.to_string());
        }
    }

    HostGatewayProbe {
        hosts_entry_present,
        host_gateway_ip,
    }
}
