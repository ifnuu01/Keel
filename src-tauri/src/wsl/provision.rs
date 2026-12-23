use crate::contracts::{KeelError, KeelResult, WslConfigUpdate};
use crate::docker::mtls_relay::build_single_line_wsl_sh_wrapper;
use crate::docker::wsl_bridge::build_start_dockerd_script;
use crate::state::KEEL_WSL_DISTRO;
use crate::wsl::alpine_bootstrap;
use crate::wsl::cli_shim;
use crate::wsl::config_merge;
use crate::wsl::{resolve_wsl_install_dir, CommandRunner, ProvisionRequest};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_ROOTFS_FILENAMES: [&str; 2] = ["keel-wsl-rootfs.tar.gz", "keel-wsl-rootfs.tar"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrerequisiteIssue {
    pub code: String,
    pub title: String,
    pub description: String,
    pub fix_hint: String,
    pub fix_command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslPrerequisiteReport {
    pub wsl_installed: bool,
    pub wsl2_ready: bool,
    pub virtualization_enabled: bool,
    pub kernel_ready: bool,
    pub distro_exists: bool,
    pub distro_running: bool,
    pub issues: Vec<PrerequisiteIssue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProvisionStageStatus {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisionProgressEvent {
    pub step: u32,
    pub total_steps: u32,
    pub stage: String,
    pub message: String,
    pub status: ProvisionStageStatus,
    pub percent: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DistroInspection {
    pub exists: bool,
    pub running: bool,
}

/// Inspect `wsl.exe --list --verbose` to determine if `distro_name` exists and is running.
pub fn inspect_distro(runner: &dyn CommandRunner, distro_name: &str) -> DistroInspection {
    let Ok(output) = runner.run("wsl.exe", &["--list", "--verbose"]) else {
        return DistroInspection {
            exists: false,
            running: false,
        };
    };

    if !output.success {
        return DistroInspection {
            exists: false,
            running: false,
        };
    }

    parse_wsl_list_verbose(&output.stdout, distro_name)
}

/// Parse `wsl --list --verbose` output cleanly.
pub fn parse_wsl_list_verbose(stdout: &str, distro_name: &str) -> DistroInspection {
    let target = distro_name.trim().to_ascii_lowercase();

    for line in stdout.lines() {
        let cleaned = line.trim().trim_start_matches('*').trim();
        if cleaned.is_empty() {
            continue;
        }
        let mut parts = cleaned.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        if name.eq_ignore_ascii_case("NAME") {
            continue;
        }
        if name.to_ascii_lowercase() == target {
            let state = parts.next().unwrap_or_default();
            return DistroInspection {
                exists: true,
                running: state.eq_ignore_ascii_case("Running"),
            };
        }
    }

    DistroInspection {
        exists: false,
        running: false,
    }
}

/// Check WSL2 installation, virtualization, kernel readiness, and `keel-wsl` distro presence.
pub fn check_prerequisites(runner: &dyn CommandRunner) -> WslPrerequisiteReport {
    let mut issues = Vec::new();
    let mut wsl_installed = true;
    let mut virtualization_enabled = true;
    let mut kernel_ready = true;

    let status_out = match runner.run("wsl.exe", &["--status"]) {
        Ok(out) => out,
        Err(err) => {
            wsl_installed = false;
            virtualization_enabled = false;
            kernel_ready = false;
            issues.push(PrerequisiteIssue {
                code: String::from("WSL_NOT_INSTALLED"),
                title: String::from("WSL2 is not installed"),
                description: format!(
                    "Windows Subsystem for Linux (wsl.exe) could not be launched ({}).",
                    err.message
                ),
                fix_hint: String::from(
                    "Open an elevated PowerShell window, run the command below, and restart Windows if prompted.",
                ),
                fix_command: Some(String::from("wsl --install --no-distribution")),
            });
            return WslPrerequisiteReport {
                wsl_installed,
                wsl2_ready: false,
                virtualization_enabled,
                kernel_ready,
                distro_exists: false,
                distro_running: false,
                issues,
            };
        }
    };

    let combined = format!("{}\n{}", status_out.stdout, status_out.stderr);
    let lower = combined.to_ascii_lowercase();

    if lower.contains("0x80370102")
        || lower.contains("hcs_e_hyperv_not_installed")
        || lower.contains("virtual machine platform")
        || lower.contains("enable virtualization")
        || lower.contains("bios")
    {
        virtualization_enabled = false;
        issues.push(PrerequisiteIssue {
            code: String::from("WSL_VIRTUALIZATION_DISABLED"),
            title: String::from("Virtualization / Virtual Machine Platform disabled"),
            description: String::from(
                "WSL2 requires hardware virtualization (Intel VT-x / AMD-V) in BIOS/UEFI and the Windows Virtual Machine Platform feature.",
            ),
            fix_hint: String::from(
                "Enable Virtual Machine Platform via elevated PowerShell and verify virtualization is enabled in BIOS/UEFI.",
            ),
            fix_command: Some(String::from(
                "dism.exe /online /enable-feature /featurename:VirtualMachinePlatform /all /norestart",
            )),
        });
    }

    if lower.contains("0x800701bc")
        || lower.contains("kernel component")
        || lower.contains("wsl2 requires an update")
        || lower.contains("kernel version") && !status_out.success
    {
        kernel_ready = false;
        issues.push(PrerequisiteIssue {
            code: String::from("WSL_KERNEL_UPDATE_REQUIRED"),
            title: String::from("WSL2 Linux kernel update required"),
            description: String::from(
                "The installed WSL2 kernel is missing or outdated and must be updated before importing keel-wsl.",
            ),
            fix_hint: String::from("Run `wsl --update` in an elevated terminal to install the latest WSL2 kernel."),
            fix_command: Some(String::from("wsl --update")),
        });
    }

    if lower.contains("default version: 1") {
        issues.push(PrerequisiteIssue {
            code: String::from("WSL_DEFAULT_VERSION_1"),
            title: String::from("WSL default version is set to WSL 1"),
            description: String::from(
                "Keel uses WSL 2 for Docker Engine isolation and sparse VHDX support.",
            ),
            fix_hint: String::from(
                "Set WSL 2 as the default version so imported distros run on the WSL2 kernel.",
            ),
            fix_command: Some(String::from("wsl --set-default-version 2")),
        });
    }

    if !status_out.success && issues.is_empty() {
        issues.push(PrerequisiteIssue {
            code: String::from("WSL_STATUS_CHECK_FAILED"),
            title: String::from("WSL2 subsystem reported an error"),
            description: combined.trim().to_string(),
            fix_hint: String::from(
                "Ensure Windows Subsystem for Linux is installed and updated via `wsl --update`.",
            ),
            fix_command: Some(String::from("wsl --update")),
        });
    }

    let distro = inspect_distro(runner, KEEL_WSL_DISTRO);
    let wsl2_ready = wsl_installed && virtualization_enabled && kernel_ready && issues.is_empty();

    WslPrerequisiteReport {
        wsl_installed,
        wsl2_ready,
        virtualization_enabled,
        kernel_ready,
        distro_exists: distro.exists,
        distro_running: distro.running,
        issues,
    }
}

fn is_unc_or_device_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.contains('\0') {
        return true;
    }
    if trimmed.starts_with(r"\??\") || trimmed.starts_with("/??/") {
        return true;
    }
    matches!(trimmed.as_bytes(), [b'\\' | b'/', b'\\' | b'/', ..])
}

/// Locate the minimal Alpine/Engine rootfs tarball for `wsl --import`.
pub fn resolve_rootfs_tarball(data_dir: &str, explicit_path: Option<&str>) -> KeelResult<PathBuf> {
    if let Some(raw) = explicit_path {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if is_unc_or_device_path(trimmed) {
                return Err(KeelError::new(
                    "WSL_INVALID_ROOTFS_PATH",
                    "UNC and Windows device paths are not allowed for keel-wsl rootfs archives",
                ));
            }
            let candidate = PathBuf::from(trimmed);
            if candidate.is_file() {
                return Ok(candidate);
            }
            return Err(KeelError::with_detail(
                "WSL_ROOTFS_NOT_FOUND",
                "Specified keel-wsl rootfs archive does not exist",
                candidate.to_string_lossy().to_string(),
            ));
        }
    }

    let mut search_dirs = Vec::new();
    search_dirs.push(PathBuf::from(data_dir).join("rootfs"));
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            search_dirs.push(exe_dir.join("resources"));
            search_dirs.push(exe_dir.to_path_buf());
        }
    }

    for dir in &search_dirs {
        for filename in DEFAULT_ROOTFS_FILENAMES {
            let candidate = dir.join(filename);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(KeelError::with_detail(
        "WSL_ROOTFS_NOT_FOUND",
        "Bundled keel-wsl rootfs archive was not found",
        format!(
            "Place keel-wsl-rootfs.tar.gz in {data_dir}\\rootfs or provide an explicit rootfs path."
        ),
    ))
}

/// Provision `keel-wsl` silently into `%LOCALAPPDATA%\Keel\wsl`, merge `.wslconfig`,
/// start `dockerd`, and optionally install the Windows CLI shim.
pub fn provision_distro<F>(
    runner: &dyn CommandRunner,
    data_dir: &str,
    wslconfig_path: &Path,
    request: &ProvisionRequest,
    mut on_progress: F,
) -> KeelResult<()>
where
    F: FnMut(ProvisionProgressEvent),
{
    let total_steps: u32 = if request.enable_cli_shim { 5 } else { 4 };

    // Step 1: Verify WSL2 prerequisites
    on_progress(ProvisionProgressEvent {
        step: 1,
        total_steps,
        stage: String::from("prerequisites"),
        message: String::from("Checking WSL2 virtualization and kernel prerequisites..."),
        status: ProvisionStageStatus::Running,
        percent: 10,
    });

    let prereq = check_prerequisites(runner);
    if !prereq.wsl2_ready {
        let first_hint = prereq.issues.first().map_or_else(
            || String::from("WSL2 prerequisites are not satisfied."),
            |i| format!("{}: {}", i.title, i.fix_hint),
        );

        on_progress(ProvisionProgressEvent {
            step: 1,
            total_steps,
            stage: String::from("prerequisites"),
            message: first_hint.clone(),
            status: ProvisionStageStatus::Failed,
            percent: 10,
        });

        return Err(KeelError::with_detail(
            "WSL_PREREQUISITES_FAILED",
            "WSL2 prerequisites are not met",
            first_hint,
        ));
    }

    on_progress(ProvisionProgressEvent {
        step: 1,
        total_steps,
        stage: String::from("prerequisites"),
        message: String::from("WSL2 prerequisites verified."),
        status: ProvisionStageStatus::Completed,
        percent: 25,
    });

    // Step 2: Import keel-wsl if missing
    if prereq.distro_exists {
        on_progress(ProvisionProgressEvent {
            step: 2,
            total_steps,
            stage: String::from("import"),
            message: String::from("keel-wsl distro already provisioned."),
            status: ProvisionStageStatus::Completed,
            percent: 55,
        });
    } else {
        on_progress(ProvisionProgressEvent {
            step: 2,
            total_steps,
            stage: String::from("import"),
            message: String::from("Importing minimal keel-wsl Alpine/Engine rootfs..."),
            status: ProvisionStageStatus::Running,
            percent: 35,
        });

        let rootfs_path = match resolve_rootfs_tarball(data_dir, request.rootfs_path.as_deref()) {
            Ok(p) => p,
            Err(err) => {
                on_progress(ProvisionProgressEvent {
                    step: 2,
                    total_steps,
                    stage: String::from("import"),
                    message: err.message.clone(),
                    status: ProvisionStageStatus::Failed,
                    percent: 35,
                });
                return Err(err);
            }
        };

        let install_dir = resolve_wsl_install_dir(data_dir);
        let dir_existed_before = install_dir.exists();
        if let Err(err) = fs::create_dir_all(&install_dir) {
            on_progress(ProvisionProgressEvent {
                step: 2,
                total_steps,
                stage: String::from("import"),
                message: String::from("Failed to create keel-wsl install directory."),
                status: ProvisionStageStatus::Failed,
                percent: 35,
            });
            return Err(KeelError::with_detail(
                "WSL_INSTALL_DIR_FAILED",
                "Could not create keel-wsl install directory",
                err.to_string(),
            ));
        }

        let install_dir_str = install_dir.to_string_lossy().to_string();
        let rootfs_str = rootfs_path.to_string_lossy().to_string();

        let import_res = runner.run(
            "wsl.exe",
            &[
                "--import",
                KEEL_WSL_DISTRO,
                &install_dir_str,
                &rootfs_str,
                "--version",
                "2",
            ],
        );

        match import_res {
            Ok(out) if out.success => {
                on_progress(ProvisionProgressEvent {
                    step: 2,
                    total_steps,
                    stage: String::from("import"),
                    message: String::from(
                        "Installing minimal Docker Engine, socat & daemon.json in Alpine...",
                    ),
                    status: ProvisionStageStatus::Running,
                    percent: 48,
                });

                if let Err(err) = alpine_bootstrap::bootstrap_alpine_docker(runner, KEEL_WSL_DISTRO)
                {
                    cleanup_partial_import(runner, &install_dir, dir_existed_before);
                    on_progress(ProvisionProgressEvent {
                        step: 2,
                        total_steps,
                        stage: String::from("import"),
                        message: String::from(
                            "Alpine package bootstrap failed; cleaned up partial artifacts.",
                        ),
                        status: ProvisionStageStatus::Failed,
                        percent: 48,
                    });
                    return Err(err);
                }

                on_progress(ProvisionProgressEvent {
                    step: 2,
                    total_steps,
                    stage: String::from("import"),
                    message: String::from("Imported and bootstrapped Alpine keel-wsl cleanly."),
                    status: ProvisionStageStatus::Completed,
                    percent: 55,
                });
            }
            Ok(out) => {
                cleanup_partial_import(runner, &install_dir, dir_existed_before);
                let detail = if out.stderr.trim().is_empty() {
                    out.stdout.trim().to_string()
                } else {
                    out.stderr.trim().to_string()
                };
                on_progress(ProvisionProgressEvent {
                    step: 2,
                    total_steps,
                    stage: String::from("import"),
                    message: String::from("WSL import failed; cleaned up partial artifacts."),
                    status: ProvisionStageStatus::Failed,
                    percent: 55,
                });
                return Err(KeelError::with_detail(
                    "WSL_IMPORT_FAILED",
                    "Failed to import keel-wsl rootfs",
                    detail,
                ));
            }
            Err(err) => {
                cleanup_partial_import(runner, &install_dir, dir_existed_before);
                on_progress(ProvisionProgressEvent {
                    step: 2,
                    total_steps,
                    stage: String::from("import"),
                    message: String::from("WSL import aborted; cleaned up partial artifacts."),
                    status: ProvisionStageStatus::Failed,
                    percent: 55,
                });
                return Err(err);
            }
        }
    }

    // Step 3: Non-destructive .wslconfig merge
    on_progress(ProvisionProgressEvent {
        step: 3,
        total_steps,
        stage: String::from("wslconfig"),
        message: format!(
            "Applying non-destructive .wslconfig ({} GB RAM, autoMemoryReclaim={}, sparseVhd={})...",
            request.memory_limit_gb, request.auto_memory_reclaim, request.sparse_vhd
        ),
        status: ProvisionStageStatus::Running,
        percent: 65,
    });

    let cfg_update = WslConfigUpdate {
        memory_limit_gb: request.memory_limit_gb,
        swap_gb: request.swap_gb,
        auto_memory_reclaim: request.auto_memory_reclaim,
        sparse_vhd: request.sparse_vhd,
        dns_tunneling: request.dns_tunneling,
        auto_proxy: request.auto_proxy,
        gui_applications: request.gui_applications,
        ..WslConfigUpdate::default()
    };

    if let Err(err) = config_merge::merge_wslconfig_file(wslconfig_path, &cfg_update) {
        on_progress(ProvisionProgressEvent {
            step: 3,
            total_steps,
            stage: String::from("wslconfig"),
            message: err.message.clone(),
            status: ProvisionStageStatus::Failed,
            percent: 65,
        });
        return Err(err);
    }

    on_progress(ProvisionProgressEvent {
        step: 3,
        total_steps,
        stage: String::from("wslconfig"),
        message: String::from(".wslconfig updated atomically."),
        status: ProvisionStageStatus::Completed,
        percent: 75,
    });

    // Step 4: Start keel-wsl and dockerd
    on_progress(ProvisionProgressEvent {
        step: 4,
        total_steps,
        stage: String::from("engine"),
        message: String::from("Starting keel-wsl and Docker Engine daemon..."),
        status: ProvisionStageStatus::Running,
        percent: 85,
    });

    if let Err(err) = start_keel_engine(runner) {
        on_progress(ProvisionProgressEvent {
            step: 4,
            total_steps,
            stage: String::from("engine"),
            message: err.message.clone(),
            status: ProvisionStageStatus::Failed,
            percent: 85,
        });
        return Err(err);
    }

    let after_engine_pct = if request.enable_cli_shim { 90 } else { 100 };
    on_progress(ProvisionProgressEvent {
        step: 4,
        total_steps,
        stage: String::from("engine"),
        message: String::from("Docker Engine is online inside keel-wsl."),
        status: ProvisionStageStatus::Completed,
        percent: after_engine_pct,
    });

    // Step 5 (Optional): Install Windows CLI & Pipe Compatibility shim
    if request.enable_cli_shim {
        on_progress(ProvisionProgressEvent {
            step: 5,
            total_steps,
            stage: String::from("cli_shim"),
            message: String::from("Installing Windows docker CLI shim and pipe compatibility..."),
            status: ProvisionStageStatus::Running,
            percent: 95,
        });

        if let Err(err) = cli_shim::install_cli_shim(runner, Path::new(data_dir)) {
            on_progress(ProvisionProgressEvent {
                step: 5,
                total_steps,
                stage: String::from("cli_shim"),
                message: err.message.clone(),
                status: ProvisionStageStatus::Failed,
                percent: 95,
            });
            return Err(err);
        }

        on_progress(ProvisionProgressEvent {
            step: 5,
            total_steps,
            stage: String::from("cli_shim"),
            message: String::from("Windows docker CLI shim configured."),
            status: ProvisionStageStatus::Completed,
            percent: 100,
        });
    }

    Ok(())
}

/// Start `keel-wsl` and ensure `dockerd` is running cleanly inside it.
pub fn start_keel_engine(runner: &dyn CommandRunner) -> KeelResult<()> {
    // Same supervised start as the running app, so a crash or restart later is recovered too.
    let bootstrap_cmd = build_single_line_wsl_sh_wrapper(build_start_dockerd_script());
    let out = runner.run(
        "wsl.exe",
        &[
            "-d",
            KEEL_WSL_DISTRO,
            "-u",
            "root",
            "--exec",
            "sh",
            "-c",
            &bootstrap_cmd,
        ],
    )?;
    if !out.success {
        return Err(KeelError::with_detail(
            "WSL_ENGINE_START_FAILED",
            "Failed to start keel-wsl Docker Engine",
            if out.stderr.trim().is_empty() {
                out.stdout.trim().to_string()
            } else {
                out.stderr.trim().to_string()
            },
        ));
    }
    Ok(())
}

/// Clean up partial directory artifacts and unregister a partially imported distro.
fn cleanup_partial_import(
    runner: &dyn CommandRunner,
    install_dir: &Path,
    dir_existed_before: bool,
) {
    let _ = runner.run("wsl.exe", &["--unregister", KEEL_WSL_DISTRO]);
    if dir_existed_before {
        let partial_vhdx = install_dir.join("ext4.vhdx");
        if partial_vhdx.exists() {
            let _ = fs::remove_file(partial_vhdx);
        }
    } else {
        let _ = fs::remove_dir_all(install_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wsl::CommandOutput;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    type CommandResponder = Box<dyn Fn(&str, &[&str]) -> KeelResult<CommandOutput> + Send + Sync>;

    struct MockRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        responder: CommandResponder,
    }

    impl MockRunner {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&str, &[&str]) -> KeelResult<CommandOutput> + Send + Sync + 'static,
        {
            Self {
                calls: Mutex::new(Vec::new()),
                responder: Box::new(f),
            }
        }

        fn recorded_calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls.lock().map_or_else(|_| Vec::new(), |g| g.clone())
        }
    }

    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[&str]) -> KeelResult<CommandOutput> {
            if let Ok(mut guard) = self.calls.lock() {
                guard.push((
                    program.to_string(),
                    args.iter().map(ToString::to_string).collect(),
                ));
            }
            (self.responder)(program, args)
        }
    }

    #[allow(
        clippy::unnecessary_wraps,
        reason = "test helper returning MockRunner closure Result directly"
    )]
    fn ok_out(stdout: &str) -> KeelResult<CommandOutput> {
        Ok(CommandOutput {
            status_code: Some(0),
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
        })
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("keel_prov_test_{label}_{nanos}"))
    }

    #[test]
    fn parse_wsl_list_verbose_detects_running_stopped_and_missing() {
        let sample = "\
  NAME            STATE           VERSION
* Ubuntu          Stopped         2
  keel-wsl        Running         2
";
        let keel = parse_wsl_list_verbose(sample, "keel-wsl");
        assert!(keel.exists);
        assert!(keel.running);

        let ubuntu = parse_wsl_list_verbose(sample, "Ubuntu");
        assert!(ubuntu.exists);
        assert!(!ubuntu.running);

        let absent = parse_wsl_list_verbose(sample, "other");
        assert!(!absent.exists);
        assert!(!absent.running);
    }

    #[test]
    fn check_prerequisites_surfaces_virtualization_and_kernel_hints() {
        let virt_runner = MockRunner::new(|_, args| {
            if args == ["--status"] {
                Ok(CommandOutput {
                    status_code: Some(1),
                    success: false,
                    stdout: String::new(),
                    stderr: String::from(
                        "Please enable the Virtual Machine Platform Windows feature and ensure virtualization is enabled in the BIOS. Error code: 0x80370102",
                    ),
                })
            } else {
                ok_out("")
            }
        });

        let report = check_prerequisites(&virt_runner);
        assert!(!report.wsl2_ready);
        assert!(!report.virtualization_enabled);
        assert!(report
            .issues
            .iter()
            .any(|i| i.code == "WSL_VIRTUALIZATION_DISABLED"));

        let kernel_runner = MockRunner::new(|_, args| {
            if args == ["--status"] {
                Ok(CommandOutput {
                    status_code: Some(1),
                    success: false,
                    stdout: String::from(
                        "WSL2 requires an update to its kernel component. 0x800701bc",
                    ),
                    stderr: String::new(),
                })
            } else {
                ok_out("")
            }
        });

        let kernel_report = check_prerequisites(&kernel_runner);
        assert!(!kernel_report.kernel_ready);
        assert!(kernel_report
            .issues
            .iter()
            .any(|i| i.code == "WSL_KERNEL_UPDATE_REQUIRED"
                && i.fix_command.as_deref() == Some("wsl --update")));
    }

    #[test]
    fn provision_distro_cleans_up_partial_import_on_failure() {
        let dir = unique_temp_dir("partial_cleanup");
        let rootfs_dir = dir.join("rootfs");
        fs::create_dir_all(&rootfs_dir).expect("create rootfs dir");
        let rootfs_file = rootfs_dir.join("keel-wsl-rootfs.tar.gz");
        fs::write(&rootfs_file, b"dummy").expect("write dummy rootfs");

        let wslconfig = dir.join(".wslconfig");
        let install_dir = resolve_wsl_install_dir(&dir.to_string_lossy());

        let runner = MockRunner::new(|_, args| {
            if args == ["--status"] {
                return ok_out("Default Version: 2\nWSL version: 2.3.24.0");
            }
            if args == ["--list", "--verbose"] {
                return ok_out("  NAME   STATE   VERSION\n");
            }
            if args.first() == Some(&"--import") {
                return Ok(CommandOutput {
                    status_code: Some(1),
                    success: false,
                    stdout: String::new(),
                    stderr: String::from("Simulated import cancellation"),
                });
            }
            ok_out("")
        });

        let mut events = Vec::new();
        let res = provision_distro(
            &runner,
            &dir.to_string_lossy(),
            &wslconfig,
            &ProvisionRequest::default(),
            |ev| events.push(ev),
        );

        assert!(res.is_err());
        assert!(
            !install_dir.exists(),
            "partial install dir must be cleaned up"
        );
        assert!(runner
            .recorded_calls()
            .iter()
            .any(|(prog, args)| prog == "wsl.exe" && args == &["--unregister", "keel-wsl"]));
        assert!(events
            .iter()
            .any(|e| e.stage == "import" && e.status == ProvisionStageStatus::Failed));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn provision_distro_happy_path_emits_progress_and_writes_wslconfig() {
        let dir = unique_temp_dir("happy path ü");
        let rootfs_dir = dir.join("rootfs");
        fs::create_dir_all(&rootfs_dir).expect("create rootfs dir");
        let rootfs_file = rootfs_dir.join("keel-wsl-rootfs.tar.gz");
        fs::write(&rootfs_file, b"dummy").expect("write dummy rootfs");
        let wslconfig = dir.join(".wslconfig");

        let runner = MockRunner::new(|_, args| {
            if args == ["--status"] {
                return ok_out("Default Version: 2\nWSL version: 2.3.24.0");
            }
            if args == ["--list", "--verbose"] {
                return ok_out("  NAME   STATE   VERSION\n");
            }
            ok_out("")
        });

        let mut events = Vec::new();
        let req = ProvisionRequest {
            rootfs_path: None,
            memory_limit_gb: 6,
            swap_gb: 2,
            auto_memory_reclaim: crate::contracts::AutoMemoryReclaimMode::Gradual,
            sparse_vhd: true,
            dns_tunneling: true,
            auto_proxy: true,
            gui_applications: false,
            enable_cli_shim: false,
            engine_mode: None,
        };

        provision_distro(&runner, &dir.to_string_lossy(), &wslconfig, &req, |ev| {
            events.push(ev);
        })
        .expect("provisioning should succeed");

        assert!(wslconfig.exists());
        let cfg_text = fs::read_to_string(&wslconfig).expect("read .wslconfig");
        assert!(cfg_text.contains("memory=6GB"));
        assert_eq!(events.last().map(|e| e.percent), Some(100));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn provision_distro_cleans_up_on_apk_bootstrap_failure() {
        let dir = unique_temp_dir("apk_fail");
        let rootfs_dir = dir.join("rootfs");
        fs::create_dir_all(&rootfs_dir).expect("create rootfs dir");
        let rootfs_file = rootfs_dir.join("keel-wsl-rootfs.tar.gz");
        fs::write(&rootfs_file, b"dummy").expect("write dummy rootfs");
        let wslconfig = dir.join(".wslconfig");
        let install_dir = resolve_wsl_install_dir(&dir.to_string_lossy());

        let runner = MockRunner::new(|_, args| {
            if args == ["--status"] {
                return ok_out("Default Version: 2\nWSL version: 2.3.24.0");
            }
            if args == ["--list", "--verbose"] {
                return ok_out("  NAME   STATE   VERSION\n");
            }
            if args.contains(&"apk") {
                return Ok(CommandOutput {
                    status_code: Some(1),
                    success: false,
                    stdout: String::new(),
                    stderr: String::from("ERROR: unable to fetch apk index"),
                });
            }
            ok_out("")
        });

        let err = provision_distro(
            &runner,
            &dir.to_string_lossy(),
            &wslconfig,
            &ProvisionRequest::default(),
            |_| {},
        )
        .expect_err("apk failure must abort provisioning");

        assert_eq!(err.code, "ALPINE_APK_INSTALL_FAILED");
        assert!(!install_dir.exists(), "partial install dir must be removed");
        assert!(runner
            .recorded_calls()
            .iter()
            .any(|(prog, args)| prog == "wsl.exe" && args == &["--unregister", "keel-wsl"]));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_rootfs_tarball_rejects_unc_and_device_paths() {
        for bad in [
            r"\\attacker.example\share\rootfs.tar.gz",
            "//attacker.example/share/rootfs.tar.gz",
            r"\\?\C:\rootfs.tar.gz",
            r"\\.\pipe\rootfs",
        ] {
            let err = resolve_rootfs_tarball("C:\\Temp", Some(bad))
                .expect_err("UNC/device explicit rootfs path must fail");
            assert_eq!(err.code, "WSL_INVALID_ROOTFS_PATH");
        }
    }
}
