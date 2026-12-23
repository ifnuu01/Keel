pub mod alpine_bootstrap;
pub mod cli_shim;
pub mod config_merge;
pub mod daemon_config;
pub mod elevation;
pub mod hardware;
pub mod idle_sleep;
pub mod provision;
pub mod supervisor;
pub mod vhdx_compact;

use crate::config;
use crate::contracts::{
    AutoMemoryReclaimMode, EngineMode, KeelError, KeelResult, VhdxCompactResult, WslConfigUpdate,
    WslRecommendedProfile, WslStatus,
};
use crate::docker::EngineStatus;
use crate::state::{AppState, KEEL_WSL_DISTRO};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

/// Windows `CREATE_NO_WINDOW` process creation flag to prevent console flash.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Event channel emitted during step-by-step WSL2 provisioning.
pub const WSL_PROVISION_PROGRESS_EVENT: &str = "wsl:provision-progress";

/// Structured command output returned by `CommandRunner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status_code: Option<i32>,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Abstraction over external OS process execution for deterministic unit testing.
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str]) -> KeelResult<CommandOutput>;
}

/// Real OS command runner enforcing `CREATE_NO_WINDOW` (`0x08000000`) on Windows.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

/// Build an external `std::process::Command` with `CREATE_NO_WINDOW` on Windows.
pub fn build_hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Decode Windows process output that may be UTF-16LE (common for `wsl.exe`) or UTF-8.
pub fn decode_windows_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }

    // Explicit UTF-16LE BOM
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        return decode_utf16le(&bytes[2..]);
    }

    // Heuristic for wsl.exe UTF-16LE without BOM: even length with NUL bytes in odd positions
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
        let nul_count = bytes
            .iter()
            .fold(0usize, |acc, &b| acc + usize::from(b == 0));
        if nul_count >= bytes.len() / 4 {
            return decode_utf16le(bytes);
        }
    }

    String::from_utf8_lossy(bytes)
        .trim_start_matches('\u{feff}')
        .to_string()
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    String::from_utf16_lossy(&units)
        .trim_start_matches('\u{feff}')
        .replace('\0', "")
}

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> KeelResult<CommandOutput> {
        let mut cmd = build_hidden_command(program);
        cmd.args(args);

        let output: Output = cmd.output().map_err(|err| {
            let code = if err.kind() == std::io::ErrorKind::NotFound {
                "OS_COMMAND_NOT_FOUND"
            } else {
                "OS_COMMAND_SPAWN_FAILED"
            };
            KeelError::with_detail(
                code,
                format!("Failed to execute '{program}'"),
                err.to_string(),
            )
        })?;

        Ok(CommandOutput {
            status_code: output.status.code(),
            success: output.status.success(),
            stdout: decode_windows_output(&output.stdout),
            stderr: decode_windows_output(&output.stderr),
        })
    }
}

/// Resolve the `%USERPROFILE%\.wslconfig` path safely.
pub fn resolve_wslconfig_path() -> KeelResult<PathBuf> {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed).join(".wslconfig"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed).join(".wslconfig"));
        }
    }
    Err(KeelError::new(
        "WSLCONFIG_PATH_UNAVAILABLE",
        "Could not resolve user home directory for .wslconfig",
    ))
}

/// Resolve the default `keel-wsl` install directory under `%LOCALAPPDATA%\Keel\wsl`.
pub fn resolve_wsl_install_dir(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("wsl")
}

/// Resolve the expected `ext4.vhdx` path for `keel-wsl`.
pub fn resolve_vhdx_path(data_dir: &str) -> PathBuf {
    resolve_wsl_install_dir(data_dir).join("ext4.vhdx")
}

fn default_swap_gb() -> u32 {
    2
}

fn default_true() -> bool {
    true
}

/// Request payload for `provision_keel_wsl` IPC command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisionRequest {
    pub rootfs_path: Option<String>,
    pub memory_limit_gb: u32,
    #[serde(default = "default_swap_gb")]
    pub swap_gb: u32,
    #[serde(default)]
    pub auto_memory_reclaim: AutoMemoryReclaimMode,
    pub sparse_vhd: bool,
    #[serde(default = "default_true")]
    pub dns_tunneling: bool,
    #[serde(default = "default_true")]
    pub auto_proxy: bool,
    #[serde(default)]
    pub gui_applications: bool,
    pub enable_cli_shim: bool,
    #[serde(default)]
    pub engine_mode: Option<EngineMode>,
}

impl Default for ProvisionRequest {
    fn default() -> Self {
        Self {
            rootfs_path: None,
            memory_limit_gb: 4,
            swap_gb: 2,
            auto_memory_reclaim: AutoMemoryReclaimMode::Gradual,
            sparse_vhd: true,
            dns_tunneling: true,
            auto_proxy: true,
            gui_applications: false,
            enable_cli_shim: false,
            engine_mode: None,
        }
    }
}

/// Collect full WSL2 status for `keel-wsl`, `.wslconfig`, VHDX size, and CLI shim.
pub fn collect_wsl_status(
    runner: &dyn CommandRunner,
    data_dir: &str,
    wslconfig_path: &Path,
) -> WslStatus {
    let prereq = provision::check_prerequisites(runner);
    let distro_info = provision::inspect_distro(runner, KEEL_WSL_DISTRO);

    let vhdx_candidate = resolve_vhdx_path(data_dir);
    let (vhdx_path, vhdx_size_bytes) = match std::fs::metadata(&vhdx_candidate) {
        Ok(meta) => (
            Some(vhdx_candidate.to_string_lossy().to_string()),
            Some(meta.len()),
        ),
        Err(_) => (None, None),
    };

    let wslconfig_exists = wslconfig_path.exists();
    let cfg = config_merge::read_wsl_config(wslconfig_path).unwrap_or_default();
    let recommended = Some(hardware::detect_wsl_recommendation(data_dir));

    let shim_status = cli_shim::inspect_cli_shim(runner, Path::new(data_dir));

    WslStatus {
        wsl_installed: prereq.wsl_installed,
        distro_exists: distro_info.exists,
        distro_running: distro_info.running,
        distro_name: KEEL_WSL_DISTRO.to_string(),
        vhdx_path,
        vhdx_size_bytes,
        memory_limit_gb: cfg.memory_limit_gb,
        swap_gb: cfg.swap_gb,
        auto_memory_reclaim: cfg.auto_memory_reclaim,
        sparse_vhd: cfg.sparse_vhd,
        dns_tunneling: cfg.dns_tunneling,
        auto_proxy: cfg.auto_proxy,
        gui_applications: cfg.gui_applications,
        cli_shim_installed: shim_status.installed,
        wslconfig_exists,
        recommended,
    }
}

#[tauri::command]
pub async fn get_wsl_recommended_profile(
    state: State<'_, AppState>,
) -> KeelResult<WslRecommendedProfile> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || hardware::detect_wsl_recommendation(&data_dir))
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_TASK_JOIN_ERROR",
                "Failed to detect host hardware recommendation",
                err.to_string(),
            )
        })
}

// ============================================================================
// Tauri IPC Commands
// ============================================================================

#[tauri::command]
pub async fn get_wsl_status(state: State<'_, AppState>) -> KeelResult<WslStatus> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let wslconfig_path = resolve_wslconfig_path()?;
        let runner = SystemCommandRunner;
        Ok(collect_wsl_status(&runner, &data_dir, &wslconfig_path))
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "WSL status task failed",
            err.to_string(),
        )
    })?
}

#[tauri::command]
pub async fn check_wsl_prerequisites() -> KeelResult<provision::WslPrerequisiteReport> {
    tokio::task::spawn_blocking(|| {
        let runner = SystemCommandRunner;
        Ok(provision::check_prerequisites(&runner))
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "WSL prerequisite check task failed",
            err.to_string(),
        )
    })?
}

#[tauri::command]
pub async fn enable_wsl2_elevated(
    state: State<'_, AppState>,
) -> KeelResult<elevation::WslEnableResult> {
    let task = tauri::async_runtime::spawn_blocking(|| {
        let runner = SystemCommandRunner;
        elevation::enable_wsl2_elevated(&runner)
    });

    let (outcome, prerequisites) = tokio::time::timeout(Duration::from_secs(180), task)
        .await
        .map_err(|_| {
            KeelError::new(
                "WSL_ELEVATION_TIMEOUT",
                "Timed out waiting for elevated WSL2 installation",
            )
        })?
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_TASK_JOIN_ERROR",
                "WSL2 elevation task failed",
                err.to_string(),
            )
        })??;

    let next_resume_pending = match outcome {
        elevation::WslEnableOutcome::AlreadyEnabled => Some(false),
        elevation::WslEnableOutcome::RebootRequired => Some(true),
        elevation::WslEnableOutcome::UserCancelled => None,
    };

    let onboarding_resume_pending = if let Some(pending) = next_resume_pending {
        let updated_cfg = {
            let mut cfg = state.config.write().await;
            cfg.onboarding_resume_pending = pending;
            cfg.clone()
        };
        let data_dir = state.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            config::persist_app_config_atomic(&data_dir, &updated_cfg)
        })
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_TASK_JOIN_ERROR",
                "Failed to persist onboarding resume state",
                err.to_string(),
            )
        })??;
        pending
    } else {
        state.config.read().await.onboarding_resume_pending
    };

    Ok(elevation::WslEnableResult {
        outcome,
        message: elevation::outcome_message(outcome).to_string(),
        onboarding_resume_pending,
        prerequisites,
    })
}

async fn persist_config_snapshot(
    data_dir: String,
    cfg: crate::contracts::AppConfig,
    context_msg: &str,
) -> KeelResult<()> {
    tokio::task::spawn_blocking(move || config::persist_app_config_atomic(&data_dir, &cfg))
        .await
        .map_err(|err| {
            KeelError::with_detail("WSL_TASK_JOIN_ERROR", context_msg, err.to_string())
        })?
}

#[tauri::command]
pub async fn update_wsl_config(
    state: State<'_, AppState>,
    update: WslConfigUpdate,
) -> KeelResult<WslConfigUpdate> {
    let validated = config_merge::validate_wsl_config_update(&update)?;
    let validated_for_task = validated.clone();

    tokio::task::spawn_blocking(move || {
        let wslconfig_path = resolve_wslconfig_path()?;
        config_merge::merge_wslconfig_file(&wslconfig_path, &validated_for_task)?;
        Ok::<(), KeelError>(())
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "Failed to update .wslconfig",
            err.to_string(),
        )
    })??;

    let persisted_cfg = {
        let mut cfg = state.config.write().await;
        cfg.wsl_memory_gb = validated.memory_limit_gb;
        cfg.clone()
    };
    persist_config_snapshot(
        state.data_dir.clone(),
        persisted_cfg,
        "Failed to persist updated WSL memory setting",
    )
    .await?;

    {
        let mut telemetry = state.telemetry.write().await;
        if telemetry.wsl_used_mb == 0.0 {
            telemetry.wsl_limit_mb = f64::from(validated.memory_limit_gb.max(1)) * 1024.0;
        }
    }

    Ok(validated)
}

#[tauri::command]
pub async fn provision_keel_wsl(
    app: AppHandle,
    state: State<'_, AppState>,
    request: Option<ProvisionRequest>,
) -> KeelResult<WslStatus> {
    let mut req = request.unwrap_or_default();
    let data_dir = state.data_dir.clone();

    let distro_exists = tokio::task::spawn_blocking(|| {
        let runner = SystemCommandRunner;
        provision::inspect_distro(&runner, KEEL_WSL_DISTRO).exists
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "WSL distro inspection task failed",
            err.to_string(),
        )
    })?;

    if !distro_exists {
        let total_steps: u32 = if req.enable_cli_shim { 5 } else { 4 };
        let _ = app.emit(
            WSL_PROVISION_PROGRESS_EVENT,
            provision::ProvisionProgressEvent {
                step: 2,
                total_steps,
                stage: String::from("download"),
                message: String::from(
                    "Resolving & verifying Alpine Linux x86_64 minirootfs (SHA-256)...",
                ),
                status: provision::ProvisionStageStatus::Running,
                percent: 30,
            },
        );

        let rootfs_path = match alpine_bootstrap::ensure_alpine_rootfs_tarball(
            &data_dir,
            req.rootfs_path.as_deref(),
        )
        .await
        {
            Ok(path) => {
                let _ = app.emit(
                    WSL_PROVISION_PROGRESS_EVENT,
                    provision::ProvisionProgressEvent {
                        step: 2,
                        total_steps,
                        stage: String::from("download"),
                        message: String::from("Alpine minirootfs verified (SHA-256 OK)."),
                        status: provision::ProvisionStageStatus::Completed,
                        percent: 34,
                    },
                );
                path
            }
            Err(err) => {
                let _ = app.emit(
                    WSL_PROVISION_PROGRESS_EVENT,
                    provision::ProvisionProgressEvent {
                        step: 2,
                        total_steps,
                        stage: String::from("download"),
                        message: err.message.clone(),
                        status: provision::ProvisionStageStatus::Failed,
                        percent: 30,
                    },
                );
                return Err(err);
            }
        };
        req.rootfs_path = Some(rootfs_path.to_string_lossy().to_string());
    }

    let requested_engine_mode = req.engine_mode;
    let app_handle = app.clone();
    let data_dir_for_task = data_dir.clone();
    let status = tokio::task::spawn_blocking(move || {
        let wslconfig_path = resolve_wslconfig_path()?;
        let runner = SystemCommandRunner;
        provision::provision_distro(
            &runner,
            &data_dir_for_task,
            &wslconfig_path,
            &req,
            |progress| {
                let _ = app_handle.emit(WSL_PROVISION_PROGRESS_EVENT, progress);
            },
        )?;
        Ok::<WslStatus, KeelError>(collect_wsl_status(
            &runner,
            &data_dir_for_task,
            &wslconfig_path,
        ))
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "WSL provisioning task failed",
            err.to_string(),
        )
    })??;

    // Keep keel-wsl alive with our managed foreground keepalive supervisor.
    if let Err(err) = state.wsl_supervisor.start(KEEL_WSL_DISTRO) {
        tracing::warn!(error = %err, "Failed to start keepalive supervisor after provisioning");
    }

    if requested_engine_mode == Some(EngineMode::KeelIsolated) {
        if let Some(active_distro) = crate::docker::active_wsl_bridge_distro() {
            if !active_distro.eq_ignore_ascii_case(KEEL_WSL_DISTRO) {
                crate::docker::stop_named_pipe_bridge();
                crate::docker::stop_wsl_docker_bridge();
            }
        }
        let mut client_guard = state.docker_client.write().await;
        *client_guard = None;
    }

    let persisted_cfg = {
        let mut cfg = state.config.write().await;
        cfg.wsl_memory_gb = status.memory_limit_gb;
        cfg.cli_shim_enabled = status.cli_shim_installed;
        cfg.onboarding_resume_pending = false;
        if let Some(mode) = requested_engine_mode {
            cfg.engine_mode = mode;
        }
        cfg.clone()
    };

    if let Err(err) = tokio::task::spawn_blocking(move || {
        config::persist_app_config_atomic(&data_dir, &persisted_cfg)
    })
    .await
    .map_err(|e| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "Failed to persist post-provisioning config",
            e.to_string(),
        )
    })? {
        tracing::warn!(error = %err, "Failed to persist config.json after provisioning");
    }

    Ok(status)
}

/// RAII guard that unconditionally invokes its cleanup/resume callback when dropped.
struct PauseGuard<F: FnOnce()> {
    on_drop: Option<F>,
}

impl<F: FnOnce()> PauseGuard<F> {
    fn new(on_drop: F) -> Self {
        Self {
            on_drop: Some(on_drop),
        }
    }
}

impl<F: FnOnce()> Drop for PauseGuard<F> {
    fn drop(&mut self) {
        if let Some(callback) = self.on_drop.take() {
            callback();
        }
    }
}

/// IDs of the containers that run right now, so a planned engine stop can start them again.
pub(crate) async fn running_container_ids(state: &AppState) -> Vec<String> {
    let Some(client) = state.docker_client.read().await.clone() else {
        return Vec::new();
    };
    crate::docker::list_containers(&client, false)
        .await
        .map_or_else(
            |_| Vec::new(),
            |list| list.into_iter().map(|c| c.id).collect(),
        )
}

/// Starts containers that ran before a planned engine stop and did not come back by themselves.
pub(crate) async fn start_containers_again(state: &AppState, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let Some(client) = state.docker_client.read().await.clone() else {
        tracing::warn!(
            count = ids.len(),
            "Engine is not connected; stopped containers were not started again"
        );
        return;
    };
    for id in ids {
        // Starting a container that is already running is a no-op for dockerd.
        if let Err(err) = crate::docker::start_container(&client, id).await {
            tracing::warn!(container = %id, error = %err, "Could not start container again");
        }
    }
}

/// Reads the engine component versions installed in `keel-wsl`.
#[tauri::command]
pub async fn get_engine_package_versions() -> KeelResult<alpine_bootstrap::EnginePackageVersions> {
    run_engine_package_task(|runner| {
        alpine_bootstrap::read_engine_package_versions(runner, KEEL_WSL_DISTRO)
    })
    .await
}

/// Upgrades the engine packages inside `keel-wsl`, restarts the engine and resumes containers.
#[tauri::command]
pub async fn upgrade_engine_packages(
    app: AppHandle,
    state: State<'_, AppState>,
) -> KeelResult<alpine_bootstrap::EnginePackageVersions> {
    let _task = state.begin_engine_task();
    if state.docker_client.read().await.is_none() {
        state.start_and_connect().await?;
    }
    if !state
        .wsl_supervisor
        .active_distro()
        .is_some_and(|d| d.eq_ignore_ascii_case(KEEL_WSL_DISTRO))
    {
        return Err(KeelError::new(
            "ENGINE_NOT_KEEL_WSL",
            "Engine packages can only be updated while Keel runs its own keel-wsl engine",
        ));
    }

    run_engine_package_task(|runner| {
        alpine_bootstrap::upgrade_engine_packages(runner, KEEL_WSL_DISTRO)
    })
    .await?;

    let status = state.restart_engine().await?;
    state.start_docker_event_bridge(app.clone());
    let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &status);
    get_engine_package_versions().await
}

async fn run_engine_package_task<T: Send + 'static>(
    task: impl FnOnce(&SystemCommandRunner) -> KeelResult<T> + Send + 'static,
) -> KeelResult<T> {
    tokio::task::spawn_blocking(move || task(&SystemCommandRunner))
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_TASK_JOIN_ERROR",
                "Engine package task failed",
                err.to_string(),
            )
        })?
}

#[tauri::command]
pub async fn compact_keel_vhdx(
    app: AppHandle,
    state: State<'_, AppState>,
    force_shutdown_other_distros: Option<bool>,
) -> KeelResult<VhdxCompactResult> {
    let policy = vhdx_compact::OtherDistroShutdownPolicy::from_force_flag(
        force_shutdown_other_distros.unwrap_or(false),
    );

    if policy == vhdx_compact::OtherDistroShutdownPolicy::RefuseIfRunning {
        tokio::task::spawn_blocking(|| {
            let runner = SystemCommandRunner;
            vhdx_compact::ensure_no_other_running_distros(&runner, KEEL_WSL_DISTRO)
        })
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_TASK_JOIN_ERROR",
                "WSL running distro check task failed",
                err.to_string(),
            )
        })??;
    }

    vhdx_compact::ensure_compactable(&state.data_dir)?;
    let running_before = running_container_ids(&state).await;

    // Pause telemetry and idle-sleep probes before stopping/compacting WSL2, and guarantee resume.
    state.telemetry_controller.stop();
    state.idle_sleep_monitor.stop();
    let resume_app = app.clone();
    let _monitor_guard = PauseGuard::new(move || {
        let resume_state = resume_app.state::<AppState>();
        if !resume_state.is_quitting() {
            resume_state.idle_sleep_monitor.start(resume_app.clone());
            if resume_app
                .get_webview_window(crate::tray::MAIN_WINDOW_LABEL)
                .is_some()
            {
                resume_state.telemetry_controller.start(resume_app.clone());
            }
        }
    });

    let stopped_status = state.stop_engine().await;
    let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &stopped_status);

    let data_dir = state.data_dir.clone();
    let compact_result = tokio::task::spawn_blocking(move || {
        let runner = SystemCommandRunner;
        vhdx_compact::compact_keel_vhdx_with_policy(&runner, &data_dir, policy)
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "VHDX compaction task failed",
            err.to_string(),
        )
    })?;

    match state.start_and_connect().await {
        Ok(status) => {
            if status.connected {
                state.start_docker_event_bridge(app.clone());
                start_containers_again(&state, &running_before).await;
            }
            let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &status);
        }
        Err(reconnect_err) => {
            let offline_status = EngineStatus::offline(None, Some(reconnect_err.to_string()));
            let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &offline_status);
            if compact_result.is_ok() {
                return Err(reconnect_err);
            }
        }
    }

    compact_result
}

#[tauri::command]
pub async fn get_cli_shim_status(
    state: State<'_, AppState>,
) -> KeelResult<cli_shim::CliShimStatus> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let runner = SystemCommandRunner;
        Ok(cli_shim::inspect_cli_shim(&runner, Path::new(&data_dir)))
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "CLI shim status task failed",
            err.to_string(),
        )
    })?
}

#[tauri::command]
pub async fn set_cli_shim_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> KeelResult<cli_shim::CliShimStatus> {
    let data_dir = state.data_dir.clone();
    let status = tokio::task::spawn_blocking(move || {
        let runner = SystemCommandRunner;
        if enabled {
            cli_shim::install_cli_shim(&runner, Path::new(&data_dir))
        } else {
            cli_shim::uninstall_cli_shim(&runner, Path::new(&data_dir))
        }
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "WSL_TASK_JOIN_ERROR",
            "CLI shim toggle task failed",
            err.to_string(),
        )
    })??;

    let persisted_cfg = {
        let mut cfg = state.config.write().await;
        cfg.cli_shim_enabled = status.installed;
        cfg.clone()
    };
    persist_config_snapshot(
        state.data_dir.clone(),
        persisted_cfg,
        "Failed to persist CLI shim configuration",
    )
    .await?;

    Ok(status)
}

#[tauri::command]
pub async fn setup_docker_context_keel(
    activate: Option<bool>,
) -> KeelResult<cli_shim::DockerContextSetupResult> {
    let should_activate = activate.unwrap_or(true);
    let task = tokio::task::spawn_blocking(move || {
        let runner = SystemCommandRunner;
        cli_shim::setup_docker_context_keel(&runner, should_activate)
    });

    tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .map_err(|_| {
            KeelError::new(
                "DOCKER_CONTEXT_TIMEOUT",
                "Timed out configuring 'docker context keel'",
            )
        })?
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_TASK_JOIN_ERROR",
                "Docker context setup task failed",
                err.to_string(),
            )
        })?
}

#[tauri::command]
pub async fn restart_wsl2(
    app: AppHandle,
    state: State<'_, AppState>,
    force_shutdown_other_distros: Option<bool>,
) -> KeelResult<EngineStatus> {
    if !force_shutdown_other_distros.unwrap_or(false) {
        tokio::task::spawn_blocking(|| {
            let runner = SystemCommandRunner;
            vhdx_compact::ensure_no_other_running_distros(&runner, KEEL_WSL_DISTRO)
        })
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_TASK_JOIN_ERROR",
                "WSL running distro check task failed",
                err.to_string(),
            )
        })??;
    }

    let _ = state.stop_engine().await;

    let shutdown_task = tokio::task::spawn_blocking(|| {
        let runner = SystemCommandRunner;
        runner.run("wsl.exe", &["--shutdown"])
    });

    let shutdown_out = tokio::time::timeout(Duration::from_secs(15), shutdown_task)
        .await
        .map_err(|_| KeelError::new("WSL_SHUTDOWN_TIMEOUT", "Timed out running 'wsl --shutdown'"))?
        .map_err(|err| {
            KeelError::with_detail(
                "WSL_TASK_JOIN_ERROR",
                "WSL shutdown task failed",
                err.to_string(),
            )
        })??;

    if !shutdown_out.success {
        return Err(KeelError::with_detail(
            "WSL_SHUTDOWN_FAILED",
            "Failed to restart WSL2 via 'wsl --shutdown'",
            shutdown_out.stderr.trim().to_string(),
        ));
    }

    let status = state.start_and_connect().await?;
    state.start_docker_event_bridge(app.clone());
    let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &status);
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_windows_output_handles_utf16le_with_and_without_bom() {
        let text = "keel-wsl\r\n";
        let mut with_bom = vec![0xFF, 0xFE];
        let mut without_bom = Vec::new();
        for unit in text.encode_utf16() {
            with_bom.extend_from_slice(&unit.to_le_bytes());
            without_bom.extend_from_slice(&unit.to_le_bytes());
        }

        assert_eq!(decode_windows_output(&with_bom), "keel-wsl\r\n");
        assert_eq!(decode_windows_output(&without_bom), "keel-wsl\r\n");
    }

    #[test]
    fn decode_windows_output_handles_utf8_with_bom() {
        let bytes = b"\xEF\xBB\xBFWSL version: 2.3.24.0";
        assert_eq!(decode_windows_output(bytes), "WSL version: 2.3.24.0");
    }

    #[test]
    fn pause_guard_runs_resume_on_ok_and_early_err() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let calls = Arc::new(AtomicUsize::new(0));
        let ok_flow = || -> Result<(), &'static str> {
            let counter = Arc::clone(&calls);
            let _guard = PauseGuard::new(move || {
                counter.fetch_add(1, Ordering::AcqRel);
            });
            Ok(())
        };
        assert!(ok_flow().is_ok());
        assert_eq!(calls.load(Ordering::Acquire), 1);

        let err_flow = || -> Result<(), &'static str> {
            let counter = Arc::clone(&calls);
            let _guard = PauseGuard::new(move || {
                counter.fetch_add(1, Ordering::AcqRel);
            });
            Err("boom")?;
            Ok(())
        };
        assert_eq!(err_flow(), Err("boom"));
        assert_eq!(calls.load(Ordering::Acquire), 2);
    }

    #[test]
    fn installer_bmp_assets_match_24bit_nsis_and_wix_dimensions() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let expected_assets = [
            ("icons/installer-sidebar.bmp", 164_i32, 314_i32),
            ("icons/installer-header.bmp", 150_i32, 57_i32),
            ("icons/wix-banner.bmp", 493_i32, 58_i32),
            ("icons/wix-dialog.bmp", 493_i32, 312_i32),
        ];

        for (rel_path, expected_w, expected_h) in expected_assets {
            let path = manifest_dir.join(rel_path);
            let bytes = std::fs::read(&path).expect("installer BMP asset should exist");
            assert!(
                bytes.len() >= 54,
                "{rel_path} must contain at least 54-byte BMP header"
            );
            assert_eq!(&bytes[0..2], b"BM", "{rel_path} must have BM signature");

            let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
            assert_eq!(dib_size, 40, "{rel_path} must use BITMAPINFOHEADER");

            let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
            let height = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
            assert_eq!(width, expected_w, "{rel_path} width mismatch");
            assert_eq!(height, expected_h, "{rel_path} height mismatch");

            let planes = u16::from_le_bytes([bytes[26], bytes[27]]);
            let bpp = u16::from_le_bytes([bytes[28], bytes[29]]);
            let compression = u32::from_le_bytes([bytes[30], bytes[31], bytes[32], bytes[33]]);
            assert_eq!(planes, 1, "{rel_path} must have 1 color plane");
            assert_eq!(bpp, 24, "{rel_path} must be 24-bit RGB");
            assert_eq!(compression, 0, "{rel_path} must be uncompressed BI_RGB");

            let row_stride = ((usize::try_from(width).expect("positive width") * 3) + 3) & !3;
            let expected_size = 54 + row_stride * usize::try_from(height).expect("positive height");
            assert_eq!(bytes.len(), expected_size, "{rel_path} file size mismatch");
        }
    }
}
