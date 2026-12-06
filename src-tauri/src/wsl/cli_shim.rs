use crate::contracts::{KeelError, KeelResult};
use crate::state::KEEL_WSL_DISTRO;
use crate::wsl::vhdx_compact::escape_powershell_single_quoted;
use crate::wsl::CommandRunner;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Standard Windows Docker Engine named pipe alias for `DevContainers` & Testcontainers.
pub const DOCKER_ENGINE_PIPE: &str = r"//./pipe/docker_engine";

/// Zero-collision Docker CLI context name registered by Keel.
pub const KEEL_DOCKER_CONTEXT_NAME: &str = "keel";

/// Docker CLI endpoint URI targeting Keel's native Windows Named Pipe server.
pub const KEEL_DOCKER_CONTEXT_HOST: &str = "npipe:////./pipe/keel_docker_engine";

/// Result of creating/updating the zero-collision `docker context keel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerContextSetupResult {
    pub context_name: String,
    pub host: String,
    pub created: bool,
    pub activated: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliShimStatus {
    pub installed: bool,
    pub shim_dir: String,
    pub in_user_path: bool,
    pub docker_shim_exists: bool,
    pub compose_shim_exists: bool,
    pub pipe_alias: String,
    pub pipe_available: bool,
}

/// Resolve the shim bin directory `%LOCALAPPDATA%\Keel\bin`.
pub fn resolve_shim_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("bin")
}

/// Translates a single Windows absolute path (`C:\Users\dev\app`) or bind mount
/// (`C:\Users\dev\app:/workspace:ro`) into a safe WSL `/mnt/<drive>/...` path.
/// Leaves non-Windows arguments untouched.
pub fn translate_windows_path_arg(arg: &str) -> String {
    let trimmed = arg.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = &trimmed[2..];
        // Handle bind mount syntax `C:\host\dir:/container/dir[:ro]`
        if let Some(colon_idx) = rest.find(':') {
            let host_part = rest[..colon_idx].replace('\\', "/");
            let container_part = &rest[colon_idx..];
            return format!("/mnt/{drive}{host_part}{container_part}");
        }
        let unix_rest = rest.replace('\\', "/");
        return format!("/mnt/{drive}{unix_rest}");
    }
    arg.to_string()
}

/// Translates Windows path arguments in a CLI arg list for safe execution inside `keel-wsl`.
pub fn translate_windows_cli_args_for_wsl(args: &[&str]) -> Vec<String> {
    args.iter()
        .map(|arg| translate_windows_path_arg(arg))
        .collect()
}

/// Configures a zero-collision `docker context keel` pointing to `npipe:////./pipe/keel_docker_engine`.
///
/// Updates the existing `keel` context if present, or creates it otherwise, without touching
/// Docker Desktop's `desktop-linux` or `default` contexts.
pub fn setup_docker_context_keel(
    runner: &dyn CommandRunner,
    activate: bool,
) -> KeelResult<DockerContextSetupResult> {
    let inspect = runner.run("docker", &["context", "inspect", KEEL_DOCKER_CONTEXT_NAME]);
    let exists = match inspect {
        Ok(out) => out.success,
        Err(err) if err.code == "OS_COMMAND_NOT_FOUND" => {
            return Err(KeelError::with_detail(
                "DOCKER_CLI_NOT_FOUND",
                "Docker CLI ('docker') was not found on PATH",
                "Install the Docker CLI or enable Keel's CLI shim before configuring 'docker context keel'.",
            ));
        }
        Err(err) => return Err(err),
    };

    let docker_endpoint_arg = format!("host={KEEL_DOCKER_CONTEXT_HOST}");
    let (subcmd, created) = if exists {
        ("update", false)
    } else {
        ("create", true)
    };

    let out = runner.run(
        "docker",
        &[
            "context",
            subcmd,
            KEEL_DOCKER_CONTEXT_NAME,
            "--description",
            "Keel isolated WSL2 Docker Engine",
            "--docker",
            &docker_endpoint_arg,
        ],
    )?;

    if !out.success {
        return Err(KeelError::with_detail(
            "DOCKER_CONTEXT_SETUP_FAILED",
            format!("Failed to {subcmd} Docker context '{KEEL_DOCKER_CONTEXT_NAME}'"),
            out.stderr.trim().to_string(),
        ));
    }

    let mut activated = false;
    if activate {
        let use_out = runner.run("docker", &["context", "use", KEEL_DOCKER_CONTEXT_NAME])?;
        if !use_out.success {
            return Err(KeelError::with_detail(
                "DOCKER_CONTEXT_USE_FAILED",
                format!(
                    "Context '{KEEL_DOCKER_CONTEXT_NAME}' was configured, but activation failed"
                ),
                use_out.stderr.trim().to_string(),
            ));
        }
        activated = true;
    }

    let verb = if created { "Created" } else { "Updated" };
    let message = if activated {
        format!("{verb} and activated Docker context '{KEEL_DOCKER_CONTEXT_NAME}' ({KEEL_DOCKER_CONTEXT_HOST}).")
    } else {
        format!("{verb} Docker context '{KEEL_DOCKER_CONTEXT_NAME}' ({KEEL_DOCKER_CONTEXT_HOST}). Run 'docker context use {KEEL_DOCKER_CONTEXT_NAME}' to activate.")
    };

    Ok(DockerContextSetupResult {
        context_name: KEEL_DOCKER_CONTEXT_NAME.to_string(),
        host: KEEL_DOCKER_CONTEXT_HOST.to_string(),
        created,
        activated,
        message,
    })
}

/// Generate the lightweight `docker.cmd` shim forwarding to `keel-wsl`.
pub fn render_docker_cmd_shim() -> String {
    format!(
        "@echo off\r\nsetlocal\r\nrem Managed by Keel — forwards Windows docker CLI to {KEEL_WSL_DISTRO} (prefers native pipe)\r\nset \"DOCKER_HOST={KEEL_DOCKER_CONTEXT_HOST}\"\r\nwsl.exe -d {KEEL_WSL_DISTRO} -- docker %*\r\nexit /b %ERRORLEVEL%\r\n"
    )
}

/// Generate the lightweight `docker-compose.cmd` shim forwarding to `keel-wsl`.
pub fn render_docker_compose_cmd_shim() -> String {
    format!(
        "@echo off\r\nsetlocal\r\nrem Managed by Keel — forwards Windows docker-compose CLI to {KEEL_WSL_DISTRO}\r\nset \"DOCKER_HOST={KEEL_DOCKER_CONTEXT_HOST}\"\r\nwsl.exe -d {KEEL_WSL_DISTRO} -- docker compose %*\r\nexit /b %ERRORLEVEL%\r\n"
    )
}

/// Generate the `keel-docker-pipe.cmd` helper exposing `//./pipe/docker_engine` compatibility.
pub fn render_pipe_bridge_script() -> String {
    format!(
        "@echo off\r\nsetlocal\r\nrem Managed by Keel — bridges {DOCKER_ENGINE_PIPE} to {KEEL_WSL_DISTRO} /var/run/docker.sock\r\nif exist \"%LOCALAPPDATA%\\Keel\\bin\\npiperelay.exe\" (\r\n  \"%LOCALAPPDATA%\\Keel\\bin\\npiperelay.exe\" -ei -s //./pipe/docker_engine\r\n) else (\r\n  wsl.exe -d {KEEL_WSL_DISTRO} -- socat STDIO UNIX-CONNECT:/var/run/docker.sock\r\n)\r\n"
    )
}

/// Inspect whether the Keel Windows CLI shims and User PATH entry are installed.
pub fn inspect_cli_shim(runner: &dyn CommandRunner, data_dir: &Path) -> CliShimStatus {
    let shim_dir = resolve_shim_dir(data_dir);
    let docker_shim_exists = shim_dir.join("docker.cmd").is_file();
    let compose_shim_exists = shim_dir.join("docker-compose.cmd").is_file();

    let shim_dir_str = shim_dir.to_string_lossy().to_string();
    let in_user_path = read_user_path(runner).is_ok_and(|p| has_path_entry(&p, &shim_dir_str));

    let pipe_available = Path::new(r"\\.\pipe\docker_engine").exists();

    CliShimStatus {
        installed: docker_shim_exists && compose_shim_exists && in_user_path,
        shim_dir: shim_dir_str,
        in_user_path,
        docker_shim_exists,
        compose_shim_exists,
        pipe_alias: DOCKER_ENGINE_PIPE.to_string(),
        pipe_available,
    }
}

/// Install Windows `docker` / `docker-compose` shims + `//./pipe/docker_engine` helper
/// and register `%LOCALAPPDATA%\Keel\bin` in the User `PATH`.
pub fn install_cli_shim(runner: &dyn CommandRunner, data_dir: &Path) -> KeelResult<CliShimStatus> {
    let shim_dir = resolve_shim_dir(data_dir);
    fs::create_dir_all(&shim_dir).map_err(|err| {
        KeelError::with_detail(
            "CLI_SHIM_DIR_CREATE_FAILED",
            "Failed to create Keel CLI shim directory",
            err.to_string(),
        )
    })?;

    fs::write(shim_dir.join("docker.cmd"), render_docker_cmd_shim()).map_err(|err| {
        KeelError::with_detail(
            "CLI_SHIM_WRITE_FAILED",
            "Failed to write docker.cmd shim",
            err.to_string(),
        )
    })?;

    fs::write(
        shim_dir.join("docker-compose.cmd"),
        render_docker_compose_cmd_shim(),
    )
    .map_err(|err| {
        KeelError::with_detail(
            "CLI_SHIM_WRITE_FAILED",
            "Failed to write docker-compose.cmd shim",
            err.to_string(),
        )
    })?;

    fs::write(
        shim_dir.join("keel-docker-pipe.cmd"),
        render_pipe_bridge_script(),
    )
    .map_err(|err| {
        KeelError::with_detail(
            "CLI_SHIM_WRITE_FAILED",
            "Failed to write keel-docker-pipe.cmd helper",
            err.to_string(),
        )
    })?;

    let shim_dir_str = shim_dir.to_string_lossy().to_string();
    let current_path = read_user_path(runner)?;
    let updated_path = add_path_entry(&current_path, &shim_dir_str);
    if updated_path != current_path {
        write_user_path(runner, &updated_path)?;
    }

    Ok(CliShimStatus {
        installed: true,
        shim_dir: shim_dir_str,
        in_user_path: true,
        docker_shim_exists: true,
        compose_shim_exists: true,
        pipe_alias: DOCKER_ENGINE_PIPE.to_string(),
        pipe_available: Path::new(r"\\.\pipe\docker_engine").exists(),
    })
}

/// Remove Keel's `docker` / `docker-compose` shims and strip `%LOCALAPPDATA%\Keel\bin` from User `PATH`.
pub fn uninstall_cli_shim(
    runner: &dyn CommandRunner,
    data_dir: &Path,
) -> KeelResult<CliShimStatus> {
    let shim_dir = resolve_shim_dir(data_dir);
    for file in ["docker.cmd", "docker-compose.cmd", "keel-docker-pipe.cmd"] {
        let target = shim_dir.join(file);
        if target.exists() {
            fs::remove_file(&target).map_err(|err| {
                KeelError::with_detail(
                    "CLI_SHIM_REMOVE_FAILED",
                    format!("Failed to remove {file}"),
                    err.to_string(),
                )
            })?;
        }
    }

    let shim_dir_str = shim_dir.to_string_lossy().to_string();
    let current_path = read_user_path(runner)?;
    let updated_path = remove_path_entry(&current_path, &shim_dir_str);
    if updated_path != current_path {
        write_user_path(runner, &updated_path)?;
    }

    Ok(CliShimStatus {
        installed: false,
        shim_dir: shim_dir_str,
        in_user_path: false,
        docker_shim_exists: false,
        compose_shim_exists: false,
        pipe_alias: DOCKER_ENGINE_PIPE.to_string(),
        pipe_available: Path::new(r"\\.\pipe\docker_engine").exists(),
    })
}

/// Check if `entry` is already present in a semicolon-separated Windows `PATH` string.
pub fn has_path_entry(path_env: &str, entry: &str) -> bool {
    let normalized_target = normalize_path_entry(entry);
    if normalized_target.is_empty() {
        return false;
    }
    path_env
        .split(';')
        .any(|segment| normalize_path_entry(segment) == normalized_target)
}

/// Append `entry` to a Windows `PATH` string if not already present (case-insensitive).
pub fn add_path_entry(path_env: &str, entry: &str) -> String {
    let trimmed = entry.trim();
    if trimmed.is_empty() || has_path_entry(path_env, trimmed) {
        return path_env.to_string();
    }

    let cleaned = path_env.trim().trim_end_matches(';');
    if cleaned.is_empty() {
        trimmed.to_string()
    } else {
        format!("{cleaned};{trimmed}")
    }
}

/// Remove `entry` from a Windows `PATH` string while preserving all other entries.
pub fn remove_path_entry(path_env: &str, entry: &str) -> String {
    let normalized_target = normalize_path_entry(entry);
    if normalized_target.is_empty() {
        return path_env.to_string();
    }

    let kept: Vec<&str> = path_env
        .split(';')
        .map(str::trim)
        .filter(|segment| !segment.is_empty() && normalize_path_entry(segment) != normalized_target)
        .collect();

    kept.join(";")
}

fn normalize_path_entry(segment: &str) -> String {
    segment
        .trim()
        .trim_matches('"')
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

fn read_user_path(runner: &dyn CommandRunner) -> KeelResult<String> {
    let out = runner.run(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            "[Environment]::GetEnvironmentVariable('Path', 'User')",
        ],
    )?;

    if !out.success {
        return Err(KeelError::with_detail(
            "CLI_SHIM_PATH_READ_FAILED",
            "Failed to read Windows User PATH",
            out.stderr.trim().to_string(),
        ));
    }

    Ok(out.stdout.trim().to_string())
}

fn write_user_path(runner: &dyn CommandRunner, new_path: &str) -> KeelResult<()> {
    let escaped = escape_powershell_single_quoted(new_path);
    let ps_cmd = format!("[Environment]::SetEnvironmentVariable('Path', '{escaped}', 'User')");
    let out = runner.run(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_cmd,
        ],
    )?;

    if !out.success {
        return Err(KeelError::with_detail(
            "CLI_SHIM_PATH_WRITE_FAILED",
            "Failed to update Windows User PATH",
            out.stderr.trim().to_string(),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wsl::CommandOutput;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct PathMockRunner {
        user_path: Arc<Mutex<String>>,
    }

    impl PathMockRunner {
        fn new(initial_path: &str) -> Self {
            Self {
                user_path: Arc::new(Mutex::new(initial_path.to_string())),
            }
        }

        fn current_path(&self) -> String {
            self.user_path
                .lock()
                .map_or_else(|_| String::new(), |g| g.clone())
        }
    }

    impl CommandRunner for PathMockRunner {
        fn run(&self, _program: &str, args: &[&str]) -> KeelResult<CommandOutput> {
            let cmd = args.last().copied().unwrap_or("");
            if cmd.contains("GetEnvironmentVariable") {
                return Ok(CommandOutput {
                    status_code: Some(0),
                    success: true,
                    stdout: self.current_path(),
                    stderr: String::new(),
                });
            }
            if cmd.contains("SetEnvironmentVariable") {
                // Extract single-quoted second argument: 'Path', '<val>', 'User'
                if let Some(start) = cmd.find("'Path', '") {
                    let rest = &cmd[start + 9..];
                    if let Some(end) = rest.rfind("', 'User'") {
                        let new_val = rest[..end].replace("''", "'");
                        if let Ok(mut guard) = self.user_path.lock() {
                            *guard = new_val;
                        }
                    }
                }
                return Ok(CommandOutput {
                    status_code: Some(0),
                    success: true,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            Ok(CommandOutput {
                status_code: Some(0),
                success: true,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("keel_shim_test_{label}_{nanos}"))
    }

    #[test]
    fn path_helpers_add_deduplicate_and_remove_case_insensitively() {
        let base = r"C:\Users\dev\.cargo\bin;C:\Tools";
        let added = add_path_entry(base, r"C:\Users\dev\AppData\Local\Keel\bin");
        assert_eq!(
            added,
            r"C:\Users\dev\.cargo\bin;C:\Tools;C:\Users\dev\AppData\Local\Keel\bin"
        );

        // Idempotent when already present with different casing/trailing slash
        let dedup = add_path_entry(&added, r"c:\users\dev\appdata\local\keel\bin\");
        assert_eq!(dedup, added);

        // Clean removal preserves other entries
        let removed = remove_path_entry(&added, r"C:\Users\dev\AppData\Local\Keel\bin");
        assert_eq!(removed, base);
    }

    #[test]
    fn install_and_uninstall_cli_shim_manages_files_and_user_path() {
        let dir = unique_temp_dir("user space");
        let runner = PathMockRunner::new(r"C:\Users\dev\.cargo\bin");

        let installed = install_cli_shim(&runner, &dir).expect("install CLI shim");
        assert!(installed.installed);
        assert!(installed.docker_shim_exists);
        assert!(installed.compose_shim_exists);
        assert!(installed.in_user_path);
        assert_eq!(installed.pipe_alias, DOCKER_ENGINE_PIPE);

        let docker_cmd = fs::read_to_string(dir.join("bin").join("docker.cmd"))
            .expect("docker.cmd should exist");
        assert!(docker_cmd.contains("wsl.exe -d keel-wsl -- docker %*"));
        assert!(runner.current_path().contains("user space"));

        let removed = uninstall_cli_shim(&runner, &dir).expect("uninstall CLI shim");
        assert!(!removed.installed);
        assert!(!dir.join("bin").join("docker.cmd").exists());
        assert!(!dir.join("bin").join("docker-compose.cmd").exists());
        assert_eq!(runner.current_path(), r"C:\Users\dev\.cargo\bin");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn translates_windows_paths_and_bind_mounts_safely_for_wsl() {
        assert_eq!(
            translate_windows_path_arg(r"C:\Users\dev\project"),
            "/mnt/c/Users/dev/project"
        );
        assert_eq!(
            translate_windows_path_arg(r"D:\data\pg:/var/lib/postgresql/data:ro"),
            "/mnt/d/data/pg:/var/lib/postgresql/data:ro"
        );
        assert_eq!(translate_windows_path_arg("--rm"), "--rm");
        assert_eq!(
            translate_windows_cli_args_for_wsl(&["run", "-v", r"C:\app:/app", "alpine"]),
            vec!["run", "-v", "/mnt/c/app:/app", "alpine"]
        );
    }

    #[test]
    fn setup_docker_context_keel_creates_and_updates_without_collision() {
        struct ContextMockRunner {
            exists: bool,
            calls: Arc<Mutex<Vec<Vec<String>>>>,
        }

        impl CommandRunner for ContextMockRunner {
            fn run(&self, program: &str, args: &[&str]) -> KeelResult<CommandOutput> {
                if let Ok(mut guard) = self.calls.lock() {
                    let mut entry = vec![program.to_string()];
                    entry.extend(args.iter().map(|s| (*s).to_string()));
                    guard.push(entry);
                }
                let is_inspect = args.first().copied() == Some("context")
                    && args.get(1).copied() == Some("inspect");
                Ok(CommandOutput {
                    status_code: Some(i32::from(is_inspect && !self.exists)),
                    success: !is_inspect || self.exists,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }

        let calls = Arc::new(Mutex::new(Vec::new()));
        let create_runner = ContextMockRunner {
            exists: false,
            calls: Arc::clone(&calls),
        };
        let created = setup_docker_context_keel(&create_runner, true).expect("create context");
        assert!(created.created);
        assert!(created.activated);
        assert_eq!(created.context_name, "keel");
        assert_eq!(created.host, KEEL_DOCKER_CONTEXT_HOST);

        let update_runner = ContextMockRunner {
            exists: true,
            calls: Arc::clone(&calls),
        };
        let updated = setup_docker_context_keel(&update_runner, false).expect("update context");
        assert!(!updated.created);
        assert!(!updated.activated);
    }
}
