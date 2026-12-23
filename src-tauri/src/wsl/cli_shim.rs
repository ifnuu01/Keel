use crate::contracts::{KeelError, KeelResult};
use crate::state::KEEL_WSL_DISTRO;
use crate::wsl::alpine_bootstrap::HOST_GATEWAY_EXTRA_HOST;
use crate::wsl::vhdx_compact::escape_powershell_single_quoted;
use crate::wsl::{CommandRunner, SystemCommandRunner};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read as _, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::warn;

/// Standard Windows Docker Engine named pipe alias for `DevContainers` & Testcontainers.
pub const DOCKER_ENGINE_PIPE: &str = r"//./pipe/docker_engine";

/// Companion console binary the shims call; must match `[[bin]] name` in `Cargo.toml`.
pub const KEEL_CLI_EXE: &str = "keel-cli.exe";

/// Files Keel owns inside the shim directory.
const SHIM_FILES: [&str; 4] = [
    "docker.cmd",
    "docker-compose.cmd",
    "keel-docker-pipe.cmd",
    KEEL_CLI_EXE,
];

/// Marker proving a shim file was written by Keel.
const SHIM_MARKER: &str = "Managed by Keel";

/// How long a CLI call waits for a sleeping engine to wake up.
const SHIM_WAKE_TIMEOUT: Duration = Duration::from_secs(70);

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

/// Command forwarded by Keel's Windows CLI shims into `keel-wsl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShimCommandKind {
    Docker,
    DockerCompose,
}

/// Controls whether `docker run` receives `--add-host=host.docker.internal:host-gateway`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostGatewayInjection {
    Enabled,
    Disabled,
}

const PATH_VALUE_FLAGS: &[&str] = &[
    "--volume=",
    "-v=",
    "--file=",
    "-f=",
    "--env-file=",
    "--project-directory=",
    "--cidfile=",
    "--iidfile=",
    "--output=",
    "--cache-from=",
    "--cache-to=",
];

fn is_windows_drive_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn translate_raw_windows_drive_path(trimmed: &str) -> Option<String> {
    if !is_windows_drive_path(trimmed) {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let drive = char::from(bytes[0]).to_ascii_lowercase();
    let rest = &trimmed[2..];
    // Handle bind mount syntax `C:\host\dir:/container/dir[:ro]`
    if let Some(colon_idx) = rest.find(':') {
        let host_part = rest[..colon_idx].replace('\\', "/");
        let container_part = &rest[colon_idx..];
        return Some(format!("/mnt/{drive}{host_part}{container_part}"));
    }
    let unix_rest = rest.replace('\\', "/");
    Some(format!("/mnt/{drive}{unix_rest}"))
}

fn translate_mount_spec(spec: &str) -> String {
    spec.split(',')
        .map(|segment| {
            if let Some((key, val)) = segment.split_once('=') {
                if key.eq_ignore_ascii_case("source") || key.eq_ignore_ascii_case("src") {
                    if let Some(translated) = translate_raw_windows_drive_path(val.trim()) {
                        return format!("{key}={translated}");
                    }
                }
            }
            segment.to_string()
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Translates a single Windows absolute path (`C:\Users\dev\app`), bind mount
/// (`C:\Program Files\My App:/workspace:ro`), `--volume=`/`--file=` flag, or `--mount` CSV spec
/// into a safe WSL `/mnt/<drive>/...` path.
/// Leaves non-path arguments (`nginx:alpine`, `0.0.0.0:8080:80`, named volumes, env vars) untouched.
pub fn translate_windows_path_arg(arg: &str) -> String {
    let trimmed = arg.trim();
    if let Some(translated) = translate_raw_windows_drive_path(trimmed) {
        return translated;
    }

    // Handle attached short volume flag `-vC:\host:/container[:ro]`
    if let Some(rest) = arg.strip_prefix("-v") {
        if let Some(translated) = translate_raw_windows_drive_path(rest.trim()) {
            return format!("-v{translated}");
        }
    }

    // Handle `--mount=type=bind,source=C:\path,target=/app`
    if let Some(spec) = arg.strip_prefix("--mount=") {
        return format!("--mount={}", translate_mount_spec(spec));
    }

    // Handle known path-bearing `--flag=value` options only (never `-e WIN_PATH=C:\foo`).
    for prefix in PATH_VALUE_FLAGS {
        if let Some(value) = arg.strip_prefix(prefix) {
            if let Some(translated) = translate_raw_windows_drive_path(value.trim()) {
                return format!("{prefix}{translated}");
            }
            return arg.to_string();
        }
    }

    arg.to_string()
}

/// Translates Windows path and bind-mount arguments in a CLI arg list for `keel-wsl`.
pub fn translate_windows_cli_args_for_wsl(args: &[&str]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut translate_next_mount = false;
    for arg in args {
        if translate_next_mount {
            out.push(translate_mount_spec(arg));
            translate_next_mount = false;
            continue;
        }
        if *arg == "--mount" {
            out.push((*arg).to_string());
            translate_next_mount = true;
            continue;
        }
        out.push(translate_windows_path_arg(arg));
    }
    out
}

fn find_docker_run_insert_index(args: &[String]) -> Option<usize> {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx].as_str();
        if tok == "--" {
            return None;
        }
        if tok.starts_with('-') {
            // Skip known global docker flags that consume a separate argument value.
            if matches!(
                tok,
                "-H" | "--host"
                    | "-c"
                    | "--context"
                    | "--config"
                    | "-l"
                    | "--log-level"
                    | "--tlscacert"
                    | "--tlscert"
                    | "--tlskey"
            ) {
                idx += 2;
            } else {
                idx += 1;
            }
            continue;
        }
        if tok == "run" {
            return Some(idx + 1);
        }
        if tok == "container" && args.get(idx + 1).map(String::as_str) == Some("run") {
            return Some(idx + 2);
        }
        return None;
    }
    None
}

fn should_skip_host_gateway_injection(args: &[String], insert_idx: usize) -> bool {
    let tail = &args[insert_idx..];
    let mut iter = tail.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg == "--help" || arg == "-h" {
            return true;
        }
        if arg == "--network=host" || arg == "--net=host" {
            return true;
        }
        if (arg == "--network" || arg == "--net") && iter.next().is_some_and(|v| v == "host") {
            return true;
        }
        if let Some(val) = arg.strip_prefix("--add-host=") {
            if val.starts_with("host.docker.internal:") {
                return true;
            }
        } else if arg == "--add-host"
            && iter
                .next()
                .is_some_and(|v| v.starts_with("host.docker.internal:"))
        {
            return true;
        }
    }
    false
}

/// Builds the full `wsl.exe` argv for invoking `docker` or `docker compose` inside `distro`
/// with Windows bind mounts translated and optional `host.docker.internal` injection.
pub fn build_wsl_shim_exec_args(
    distro: &str,
    kind: ShimCommandKind,
    raw_args: &[&str],
    host_gateway: HostGatewayInjection,
) -> Vec<String> {
    let mut translated = translate_windows_cli_args_for_wsl(raw_args);
    if kind == ShimCommandKind::Docker && host_gateway == HostGatewayInjection::Enabled {
        if let Some(insert_idx) = find_docker_run_insert_index(&translated) {
            if !should_skip_host_gateway_injection(&translated, insert_idx) {
                translated.insert(insert_idx, format!("--add-host={HOST_GATEWAY_EXTRA_HOST}"));
            }
        }
    }

    let mut args = vec![
        String::from("-d"),
        distro.to_string(),
        // `--exec` hands the arguments over untouched; `--` would let a Linux shell expand
        // `$VAR`, `|` and `;` that belong to the user's docker command.
        String::from("--exec"),
        String::from("docker"),
    ];
    match kind {
        ShimCommandKind::Docker => {}
        ShimCommandKind::DockerCompose => args.push(String::from("compose")),
    }
    args.extend(translated);
    args
}

/// Outcome of asking the running Keel app for an awake engine before a CLI call.
enum EngineHold {
    /// Engine is awake; keeping the pipe open marks the CLI call as activity for idle sleep.
    Awake(#[allow(dead_code, reason = "held only to keep the pipe connection open")] fs::File),
    /// Keel answered, but could not wake the engine.
    WakeFailed(String),
    /// Keel is not running, so nothing can start the engine.
    KeelNotRunning,
}

/// Pings the engine through Keel's Named Pipe, which wakes it when it is sleeping.
fn hold_engine_awake(pipe: &Path) -> EngineHold {
    let pipe = pipe.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(ping_engine_pipe(&pipe));
    });
    rx.recv_timeout(SHIM_WAKE_TIMEOUT).unwrap_or_else(|_| {
        EngineHold::WakeFailed("timed out waiting for the engine to wake".to_string())
    })
}

fn open_engine_pipe(pipe: &Path) -> std::io::Result<fs::File> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let mut attempts_left = 20;
    loop {
        match fs::OpenOptions::new().read(true).write(true).open(pipe) {
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts_left > 0 => {
                attempts_left -= 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

fn ping_engine_pipe(pipe: &Path) -> EngineHold {
    let mut file = match open_engine_pipe(pipe) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return EngineHold::KeelNotRunning
        }
        Err(err) => return EngineHold::WakeFailed(err.to_string()),
    };
    let mut buf = [0u8; 1024];
    let read = file
        .write_all(b"GET /_ping HTTP/1.1\r\nHost: docker\r\n\r\n")
        .and_then(|()| file.read(&mut buf));
    match read {
        Ok(n) if buf[..n].starts_with(b"HTTP/1.1 200") => EngineHold::Awake(file),
        Ok(n) => EngineHold::WakeFailed(
            String::from_utf8_lossy(&buf[..n])
                .lines()
                .last()
                .unwrap_or("no response")
                .to_string(),
        ),
        Err(err) => EngineHold::WakeFailed(err.to_string()),
    }
}

/// Dispatches `keel-cli shim-uninstall`, used by the installers to undo the CLI integration.
/// Returns `None` when `args` does not start with `"shim-uninstall"`.
pub fn maybe_handle_shim_uninstall_cli_args(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("shim-uninstall") {
        return None;
    }
    let data_dir = crate::state::AppState::resolve_default_data_dir();
    match uninstall_cli_shim(&SystemCommandRunner, Path::new(&data_dir)) {
        Ok(_) => Some(0),
        Err(uninstall_err) => {
            let mut err = std::io::stderr().lock();
            let _ = writeln!(err, "Failed to remove Keel CLI shims: {uninstall_err}");
            Some(1)
        }
    }
}

/// Dispatches `keel-cli shim-exec <docker|docker-compose> [-- <args...>]`.
/// Returns `None` when `args` does not start with `"shim-exec"`.
pub fn maybe_handle_shim_exec_cli_args(args: &[String]) -> Option<i32> {
    let first = args.first().map(String::as_str)?;
    if first != "shim-exec" {
        return None;
    }

    let kind = match args.get(1).map(String::as_str) {
        Some("docker") => ShimCommandKind::Docker,
        Some("docker-compose") => ShimCommandKind::DockerCompose,
        _ => {
            let mut err = std::io::stderr().lock();
            let _ = writeln!(
                err,
                "Usage: keel-cli shim-exec <docker|docker-compose> [-- <args...>]"
            );
            return Some(2);
        }
    };

    let rest_start = if args.get(2).map(String::as_str) == Some("--") {
        3
    } else {
        2
    };
    let raw_args: Vec<&str> = args[rest_start..].iter().map(String::as_str).collect();
    let wsl_args = build_wsl_shim_exec_args(
        KEEL_WSL_DISTRO,
        kind,
        &raw_args,
        HostGatewayInjection::Enabled,
    );

    let hold = hold_engine_awake(Path::new(crate::docker::KEEL_NAMED_PIPE_WIN));
    if let EngineHold::WakeFailed(reason) = &hold {
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "Keel could not wake the engine: {reason}");
    }

    match std::process::Command::new("wsl.exe")
        .args(&wsl_args)
        .env_remove("DOCKER_HOST")
        .status()
    {
        Ok(status) => {
            if !status.success() && matches!(hold, EngineHold::KeelNotRunning) {
                let mut err = std::io::stderr().lock();
                let _ = writeln!(
                    err,
                    "Note: Keel is not running, so the engine may be off. Start Keel and try again."
                );
            }
            Some(status.code().unwrap_or(1))
        }
        Err(spawn_err) => {
            let mut err = std::io::stderr().lock();
            let _ = writeln!(err, "Failed to invoke wsl.exe for Keel shim: {spawn_err}");
            Some(1)
        }
    }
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

/// Renders one CLI shim that forwards through `keel-cli.exe`, falling back to plain `wsl.exe`.
///
/// Plain `goto` lines instead of `if (...)` blocks: inside a block `%ERRORLEVEL%` is expanded
/// before the command runs, so every failed `docker` call would report success to scripts.
fn render_cmd_shim(shim_command: &str, linux_command: &str) -> String {
    let lines = [
        "@echo off".to_string(),
        "setlocal".to_string(),
        format!("rem Managed by Keel — translates Windows bind mounts and forwards {shim_command} CLI to {KEEL_WSL_DISTRO}"),
        "set \"DOCKER_HOST=\"".to_string(),
        format!("if exist \"%~dp0{KEEL_CLI_EXE}\" goto keel_local"),
        format!("where {KEEL_CLI_EXE} >nul 2>&1"),
        "if not errorlevel 1 goto keel_on_path".to_string(),
        format!("wsl.exe -d {KEEL_WSL_DISTRO} --exec {linux_command} %*"),
        "exit /b %ERRORLEVEL%".to_string(),
        ":keel_local".to_string(),
        format!("\"%~dp0{KEEL_CLI_EXE}\" shim-exec {shim_command} -- %*"),
        "exit /b %ERRORLEVEL%".to_string(),
        ":keel_on_path".to_string(),
        format!("{KEEL_CLI_EXE} shim-exec {shim_command} -- %*"),
        "exit /b %ERRORLEVEL%".to_string(),
    ];
    let mut script = lines.join("\r\n");
    script.push_str("\r\n");
    script
}

/// Generate the lightweight `docker.cmd` shim forwarding to `keel-wsl` via `keel-cli.exe`
/// for Windows bind-mount translation and clean Linux env (no invalid `npipe://` `DOCKER_HOST`).
pub fn render_docker_cmd_shim() -> String {
    render_cmd_shim("docker", "docker")
}

/// Generate the lightweight `docker-compose.cmd` shim forwarding to `keel-wsl` via `keel-cli.exe`
/// for Windows bind-mount translation and clean Linux env (no invalid `npipe://` `DOCKER_HOST`).
pub fn render_docker_compose_cmd_shim() -> String {
    render_cmd_shim("docker-compose", "docker compose")
}

/// Generate the `keel-docker-pipe.cmd` helper exposing `//./pipe/docker_engine` compatibility.
pub fn render_pipe_bridge_script() -> String {
    format!(
        "@echo off\r\nsetlocal\r\nrem Managed by Keel — bridges {DOCKER_ENGINE_PIPE} to {KEEL_WSL_DISTRO} /var/run/docker.sock\r\nif exist \"%LOCALAPPDATA%\\Keel\\bin\\npiperelay.exe\" (\r\n  \"%LOCALAPPDATA%\\Keel\\bin\\npiperelay.exe\" -ei -s //./pipe/docker_engine\r\n) else (\r\n  wsl.exe -d {KEEL_WSL_DISTRO} --exec socat STDIO UNIX-CONNECT:/var/run/docker.sock\r\n)\r\n"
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

/// Writes the shim scripts and copies the sibling `keel-cli.exe` next to them.
fn write_shim_files(shim_dir: &Path) -> KeelResult<()> {
    fs::create_dir_all(shim_dir).map_err(|err| {
        KeelError::with_detail(
            "CLI_SHIM_DIR_CREATE_FAILED",
            "Failed to create Keel CLI shim directory",
            err.to_string(),
        )
    })?;

    let scripts = [
        ("docker.cmd", render_docker_cmd_shim()),
        ("docker-compose.cmd", render_docker_compose_cmd_shim()),
        ("keel-docker-pipe.cmd", render_pipe_bridge_script()),
    ];
    for (file, body) in scripts {
        fs::write(shim_dir.join(file), body).map_err(|err| {
            KeelError::with_detail(
                "CLI_SHIM_WRITE_FAILED",
                format!("Failed to write {file}"),
                err.to_string(),
            )
        })?;
    }

    let Some(sibling_cli) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(KEEL_CLI_EXE)))
        .filter(|cli| cli.is_file())
    else {
        warn!("{KEEL_CLI_EXE} not found next to Keel; shims will call wsl.exe directly");
        return Ok(());
    };
    let dest_cli = shim_dir.join(KEEL_CLI_EXE);
    if sibling_cli != dest_cli {
        if let Err(err) = fs::copy(&sibling_cli, &dest_cli) {
            warn!(error = %err, "Could not copy {KEEL_CLI_EXE} into the shim directory");
        }
    }
    Ok(())
}

/// Rewrites already installed shims after an app update. Does nothing when they are not installed.
pub fn refresh_installed_cli_shim(data_dir: &Path) {
    let shim_dir = resolve_shim_dir(data_dir);
    let managed = fs::read_to_string(shim_dir.join("docker.cmd"))
        .is_ok_and(|body| body.contains(SHIM_MARKER));
    if !managed {
        return;
    }
    if let Err(err) = write_shim_files(&shim_dir) {
        warn!(error = %err, "Could not refresh installed CLI shims");
    }
}

/// Install Windows `docker` / `docker-compose` shims + `//./pipe/docker_engine` helper
/// and register `%LOCALAPPDATA%\Keel\bin` in the User `PATH`.
pub fn install_cli_shim(runner: &dyn CommandRunner, data_dir: &Path) -> KeelResult<CliShimStatus> {
    let shim_dir = resolve_shim_dir(data_dir);
    write_shim_files(&shim_dir)?;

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
    for file in SHIM_FILES {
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

/// Reads the raw User `PATH`, keeping `%VARIABLE%` entries unexpanded and non-ASCII folders intact.
const READ_USER_PATH_PS: &str = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
    (Get-Item 'HKCU:\\Environment').GetValue('Path', '', 'DoNotExpandEnvironmentNames')";

fn read_user_path(runner: &dyn CommandRunner) -> KeelResult<String> {
    let out = runner.run(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            READ_USER_PATH_PS,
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
    // The last line only broadcasts the change to running programs; the variable never exists.
    let ps_cmd = format!(
        "$ErrorActionPreference='Stop'; \
         Set-ItemProperty -Path 'HKCU:\\Environment' -Name 'Path' -Value '{escaped}' -Type ExpandString; \
         [Environment]::SetEnvironmentVariable('KEEL_PATH_REFRESH', $null, 'User')"
    );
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
            if cmd.contains("GetValue('Path'") {
                return Ok(CommandOutput {
                    status_code: Some(0),
                    success: true,
                    stdout: self.current_path(),
                    stderr: String::new(),
                });
            }
            if cmd.contains("Set-ItemProperty") {
                // Extract the single-quoted value: -Value '<val>' -Type
                if let Some(start) = cmd.find("-Value '") {
                    let rest = &cmd[start + 8..];
                    if let Some(end) = rest.rfind("' -Type ExpandString") {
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
        assert!(!docker_cmd.contains("npipe://"));
        assert!(docker_cmd.contains("set \"DOCKER_HOST=\""));
        assert!(docker_cmd.contains("keel-cli.exe\" shim-exec docker -- %*"));
        assert!(docker_cmd.contains("wsl.exe -d keel-wsl --exec docker %*"));
        assert!(
            !docker_cmd.contains("(\r\n"),
            "no blocks: %ERRORLEVEL% would be stale"
        );
        assert!(runner.current_path().contains("user space"));

        let compose_cmd = fs::read_to_string(dir.join("bin").join("docker-compose.cmd"))
            .expect("docker-compose.cmd should exist");
        assert!(!compose_cmd.contains("npipe://"));
        assert!(compose_cmd.contains("set \"DOCKER_HOST=\""));
        assert!(compose_cmd.contains("keel-cli.exe\" shim-exec docker-compose -- %*"));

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
            translate_windows_path_arg(r"C:\Program Files\My App:/workspace:ro"),
            "/mnt/c/Program Files/My App:/workspace:ro"
        );
        assert_eq!(
            translate_windows_path_arg(r"d:\work\proj:/app"),
            "/mnt/d/work/proj:/app"
        );
        assert_eq!(
            translate_windows_path_arg(r"D:\data\pg:/var/lib/postgresql/data:ro"),
            "/mnt/d/data/pg:/var/lib/postgresql/data:ro"
        );
        assert_eq!(
            translate_windows_path_arg(r"--volume=C:\Program Files\My App:/app:ro"),
            "--volume=/mnt/c/Program Files/My App:/app:ro"
        );
        assert_eq!(
            translate_windows_path_arg(r"-vC:\app:/app"),
            "-v/mnt/c/app:/app"
        );
        assert_eq!(
            translate_windows_path_arg(
                r"--mount=type=bind,source=C:\Program Files\My App,target=/app,readonly"
            ),
            "--mount=type=bind,source=/mnt/c/Program Files/My App,target=/app,readonly"
        );

        // Non-path arguments must never be mangled.
        assert_eq!(translate_windows_path_arg("--rm"), "--rm");
        assert_eq!(translate_windows_path_arg("nginx:alpine"), "nginx:alpine");
        assert_eq!(
            translate_windows_path_arg("0.0.0.0:8080:80"),
            "0.0.0.0:8080:80"
        );
        assert_eq!(
            translate_windows_path_arg("127.0.0.1:5432:5432/tcp"),
            "127.0.0.1:5432:5432/tcp"
        );
        assert_eq!(
            translate_windows_path_arg("pgdata:/var/lib/postgresql/data"),
            "pgdata:/var/lib/postgresql/data"
        );
        assert_eq!(
            translate_windows_path_arg(r"WIN_PATH=C:\foo"),
            r"WIN_PATH=C:\foo"
        );

        assert_eq!(
            translate_windows_cli_args_for_wsl(&[
                "run",
                "--rm",
                "-p",
                "0.0.0.0:8080:80",
                "-v",
                r"C:\Program Files\My App:/workspace:ro",
                "--mount",
                r"type=bind,src=d:\work\proj,dst=/app",
                "nginx:alpine",
            ]),
            vec![
                "run",
                "--rm",
                "-p",
                "0.0.0.0:8080:80",
                "-v",
                "/mnt/c/Program Files/My App:/workspace:ro",
                "--mount",
                "type=bind,src=/mnt/d/work/proj,dst=/app",
                "nginx:alpine",
            ]
        );
    }

    #[test]
    fn build_wsl_shim_exec_args_injects_host_gateway_safely() {
        let run_args = build_wsl_shim_exec_args(
            "keel-wsl",
            ShimCommandKind::Docker,
            &["run", "-v", r"C:\app:/app", "nginx:alpine"],
            HostGatewayInjection::Enabled,
        );
        assert_eq!(
            run_args,
            vec![
                "-d",
                "keel-wsl",
                "--exec",
                "docker",
                "run",
                "--add-host=host.docker.internal:host-gateway",
                "-v",
                "/mnt/c/app:/app",
                "nginx:alpine",
            ]
        );

        let custom_host = build_wsl_shim_exec_args(
            "keel-wsl",
            ShimCommandKind::Docker,
            &[
                "run",
                "--add-host=host.docker.internal:10.0.0.1",
                "nginx:alpine",
            ],
            HostGatewayInjection::Enabled,
        );
        assert_eq!(
            custom_host
                .iter()
                .filter(|a| a.contains("host.docker.internal"))
                .count(),
            1
        );

        let host_net = build_wsl_shim_exec_args(
            "keel-wsl",
            ShimCommandKind::Docker,
            &["run", "--network=host", "nginx:alpine"],
            HostGatewayInjection::Enabled,
        );
        assert!(!host_net.iter().any(|a| a.starts_with("--add-host=")));

        let help_cmd = build_wsl_shim_exec_args(
            "keel-wsl",
            ShimCommandKind::Docker,
            &["run", "--help"],
            HostGatewayInjection::Enabled,
        );
        assert!(!help_cmd.iter().any(|a| a.starts_with("--add-host=")));

        let ps_cmd = build_wsl_shim_exec_args(
            "keel-wsl",
            ShimCommandKind::Docker,
            &["ps", "-a"],
            HostGatewayInjection::Enabled,
        );
        assert!(!ps_cmd.iter().any(|a| a.starts_with("--add-host=")));

        let compose_cmd = build_wsl_shim_exec_args(
            "keel-wsl",
            ShimCommandKind::DockerCompose,
            &["-f", r"d:\work\proj\compose.yaml", "up"],
            HostGatewayInjection::Enabled,
        );
        assert_eq!(
            compose_cmd,
            vec![
                "-d",
                "keel-wsl",
                "--exec",
                "docker",
                "compose",
                "-f",
                "/mnt/d/work/proj/compose.yaml",
                "up",
            ]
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
