use crate::contracts::{KeelError, KeelResult, VhdxCompactResult};
use crate::state::KEEL_WSL_DISTRO;
use crate::wsl::elevation::{build_elevated_launcher_ps, WIN32_ERROR_CANCELLED};
use crate::wsl::provision;
use crate::wsl::{resolve_vhdx_path, CommandRunner};
use base64::Engine as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tracing::warn;

/// Policy for handling other running WSL2 distributions before invoking `wsl.exe --shutdown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OtherDistroShutdownPolicy {
    #[default]
    RefuseIfRunning,
    ForceShutdown,
}

impl OtherDistroShutdownPolicy {
    pub const fn from_force_flag(force: bool) -> Self {
        if force {
            Self::ForceShutdown
        } else {
            Self::RefuseIfRunning
        }
    }
}

/// Parse `wsl.exe --list --verbose` output and return all running distributions
/// other than `excluded_distro` (case-insensitive, deduplicated, order-preserved).
pub fn parse_other_running_distros(stdout: &str, excluded_distro: &str) -> Vec<String> {
    let excluded = excluded_distro.trim();
    let mut running = Vec::new();

    for line in stdout.lines() {
        let cleaned = line.trim().trim_start_matches('*').trim();
        if cleaned.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = cleaned.split_whitespace().collect();
        if tokens.len() < 2 {
            continue;
        }
        if tokens[0].eq_ignore_ascii_case("NAME") && tokens[1].eq_ignore_ascii_case("STATE") {
            continue;
        }
        let (name_tokens, state) = if tokens.len() >= 3 {
            (&tokens[..tokens.len() - 2], tokens[tokens.len() - 2])
        } else {
            (&tokens[..1], tokens[1])
        };
        let name = name_tokens.join(" ");
        if name.is_empty()
            || !state.eq_ignore_ascii_case("Running")
            || name.eq_ignore_ascii_case(excluded)
        {
            continue;
        }
        if !running
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&name))
        {
            running.push(name);
        }
    }

    running
}

fn other_distros_running_error(other_running: &[String]) -> KeelError {
    let joined = other_running.join(", ");
    KeelError::with_detail(
        "WSL_OTHER_DISTROS_RUNNING",
        format!(
            "Other WSL2 distro(s) are currently running ({joined}). This needs 'wsl --shutdown', which stops them too."
        ),
        joined,
    )
}

/// Check `wsl.exe --list --verbose` and fail with `WSL_OTHER_DISTROS_RUNNING` if any distro
/// other than `excluded_distro` is currently in the `Running` state.
pub fn ensure_no_other_running_distros(
    runner: &dyn CommandRunner,
    excluded_distro: &str,
) -> KeelResult<()> {
    // Fail closed: without a reliable list, `wsl --shutdown` could kill someone else's work.
    let output = runner.run("wsl.exe", &["--list", "--verbose"])?;
    if !output.success {
        return Err(KeelError::with_detail(
            "WSL_LIST_FAILED",
            "Could not check whether other WSL2 distros are running",
            pick_error_text(&output.stdout, &output.stderr),
        ));
    }
    let other_running = parse_other_running_distros(&output.stdout, excluded_distro);
    if !other_running.is_empty() {
        return Err(other_distros_running_error(&other_running));
    }
    Ok(())
}

/// Escape a Windows path for single-quoted PowerShell literals (`'` -> `''`).
pub fn escape_powershell_single_quoted(value: &str) -> String {
    value.replace('\'', "''")
}

/// Build the `diskpart.exe` script contents for compacting `ext4.vhdx`, safely quoting paths.
pub fn build_diskpart_compact_script(vhdx_path: &Path) -> String {
    let raw = vhdx_path.to_string_lossy();
    let sanitized = raw.replace(['"', '\r', '\n'], "");
    format!(
        "select vdisk file=\"{sanitized}\"\r\nattach vdisk readonly\r\ncompact vdisk\r\ndetach vdisk\r\nexit\r\n"
    )
}

/// Safely compact `keel-wsl`'s `ext4.vhdx`:
/// 1. Verify `keel-wsl` exists and `ext4.vhdx` is present on disk.
/// 2. Refuse compaction with `WSL_OTHER_DISTROS_RUNNING` if another WSL2 distro is running
///    and `policy` is [`OtherDistroShutdownPolicy::RefuseIfRunning`].
/// 3. Measure `before_bytes`.
/// 4. Run `wsl.exe --shutdown` to release VHDX file locks safely.
/// 5. Attempt `Optimize-VHD -Mode Full` via PowerShell; if unavailable, automatically fall back
///    to a temporary `diskpart.exe` script (`compact vdisk`).
/// 6. Measure `after_bytes` and compute `reclaimed_bytes`.
/// 7. Restart `keel-wsl` and `dockerd`.
pub fn compact_keel_vhdx_with_policy(
    runner: &dyn CommandRunner,
    data_dir: &str,
    policy: OtherDistroShutdownPolicy,
) -> KeelResult<VhdxCompactResult> {
    let started = Instant::now();

    let list_out = runner.run("wsl.exe", &["--list", "--verbose"]).ok();
    let list_stdout = list_out
        .as_ref()
        .filter(|out| out.success)
        .map_or("", |out| out.stdout.as_str());

    let distro = provision::parse_wsl_list_verbose(list_stdout, KEEL_WSL_DISTRO);
    if !distro.exists {
        return Err(KeelError::new(
            "WSL_DISTRO_MISSING",
            "keel-wsl is not provisioned yet; nothing to compact",
        ));
    }

    let other_running = parse_other_running_distros(list_stdout, KEEL_WSL_DISTRO);

    let vhdx_path = resolve_vhdx_path(data_dir);
    let before_bytes = fs::metadata(&vhdx_path)
        .map_err(|err| {
            KeelError::with_detail(
                "VHDX_NOT_FOUND",
                "Could not locate keel-wsl ext4.vhdx",
                format!("{}: {}", vhdx_path.to_string_lossy(), err),
            )
        })?
        .len();

    match policy {
        OtherDistroShutdownPolicy::RefuseIfRunning => {
            if !other_running.is_empty() {
                return Err(other_distros_running_error(&other_running));
            }
        }
        OtherDistroShutdownPolicy::ForceShutdown => {}
    }

    // Tell the virtual disk which blocks are free, otherwise compaction has little to reclaim.
    if let Err(err) = runner.run(
        "wsl.exe",
        &["-d", KEEL_WSL_DISTRO, "-u", "root", "--exec", "fstrim", "/"],
    ) {
        warn!(error = %err, "fstrim before compaction failed; continuing");
    }

    // Step 1: Safe WSL shutdown so ext4.vhdx is completely unmounted and unlocked
    let shutdown_out = runner.run("wsl.exe", &["--shutdown"])?;
    if !shutdown_out.success {
        return Err(KeelError::with_detail(
            "WSL_SHUTDOWN_FAILED",
            "Failed to shut down WSL2 before VHDX compaction",
            pick_error_text(&shutdown_out.stdout, &shutdown_out.stderr),
        ));
    }

    // Step 2: Primary compaction via Optimize-VHD, with automatic diskpart fallback
    let compact_result = if is_process_elevated(runner) {
        run_optimize_vhd_with_fallback(runner, &vhdx_path)
    } else {
        run_elevated_compaction(runner, &vhdx_path)
    };

    // Step 3: Always attempt to bring keel-wsl & dockerd back online
    let restart_res = provision::start_keel_engine(runner);

    // Propagate compaction error if compaction failed
    compact_result?;

    // Propagate restart error if engine failed to come back
    restart_res?;

    let after_bytes = fs::metadata(&vhdx_path)
        .map_err(|err| {
            KeelError::with_detail(
                "VHDX_STAT_AFTER_FAILED",
                "Compaction completed, but ext4.vhdx size could not be read",
                err.to_string(),
            )
        })?
        .len();

    let reclaimed_bytes = before_bytes.saturating_sub(after_bytes);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(VhdxCompactResult {
        before_bytes,
        after_bytes,
        reclaimed_bytes,
        duration_ms,
    })
}

/// Safely compact `keel-wsl`'s `ext4.vhdx` refusing to shut down other running WSL2 distros.
pub fn compact_keel_vhdx(
    runner: &dyn CommandRunner,
    data_dir: &str,
) -> KeelResult<VhdxCompactResult> {
    compact_keel_vhdx_with_policy(runner, data_dir, OtherDistroShutdownPolicy::RefuseIfRunning)
}

/// Fails early, before anything is stopped, when compaction cannot work on this disk.
pub fn ensure_compactable(data_dir: &str) -> KeelResult<()> {
    let vhdx_path = resolve_vhdx_path(data_dir);
    let metadata = fs::metadata(&vhdx_path).map_err(|err| {
        KeelError::with_detail(
            "VHDX_NOT_FOUND",
            "ext4.vhdx was not found for keel-wsl",
            format!("{}: {err}", vhdx_path.display()),
        )
    })?;
    if is_sparse_file(&metadata) {
        return Err(KeelError::new(
            "VHDX_ALREADY_SPARSE",
            "This disk is sparse: Windows already gets freed space back automatically, so there is nothing to compact",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn is_sparse_file(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
    metadata.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0
}

#[cfg(not(windows))]
fn is_sparse_file(_metadata: &fs::Metadata) -> bool {
    false
}

/// Returns `false` only when Windows positively reports a non-administrator token.
fn is_process_elevated(runner: &dyn CommandRunner) -> bool {
    let probe = "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)";
    runner
        .run(
            "powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", probe],
        )
        .map_or(true, |out| !out.stdout.trim().eq_ignore_ascii_case("false"))
}

/// Builds the script the elevated PowerShell runs: `Optimize-VHD`, then `diskpart` as fallback.
fn build_elevated_compact_script(vhdx_path: &Path) -> String {
    let path = escape_powershell_single_quoted(&vhdx_path.to_string_lossy());
    let diskpart = escape_powershell_single_quoted(&build_diskpart_compact_script(vhdx_path));
    format!(
        "$ErrorActionPreference='Stop'\n\
         try {{ Optimize-VHD -Path '{path}' -Mode Full; exit 0 }} catch {{ }}\n\
         $script = Join-Path $env:SystemRoot ('Temp\\keel_compact_' + [Guid]::NewGuid().ToString('N') + '.txt')\n\
         [IO.File]::WriteAllText($script, '{diskpart}', [Text.Encoding]::Unicode)\n\
         try {{ & \"$env:SystemRoot\\System32\\diskpart.exe\" /s $script | Out-Null; $code = $LASTEXITCODE }} finally {{ Remove-Item -LiteralPath $script -Force }}\n\
         exit $code"
    )
}

fn encode_powershell_command(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

/// Asks for administrator rights (UAC) just for the compaction step.
fn run_elevated_compaction(runner: &dyn CommandRunner, vhdx_path: &Path) -> KeelResult<()> {
    let encoded = encode_powershell_command(&build_elevated_compact_script(vhdx_path));
    let launcher = build_elevated_launcher_ps(
        "powershell.exe",
        &format!(
            "'-NoProfile','-NonInteractive','-WindowStyle','Hidden','-EncodedCommand','{encoded}'"
        ),
    );
    let out = runner.run(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &launcher,
        ],
    )?;
    if out.success {
        return Ok(());
    }
    if out.status_code == Some(WIN32_ERROR_CANCELLED) {
        return Err(KeelError::new(
            "VHDX_ELEVATION_CANCELLED",
            "Administrator permission was declined, so ext4.vhdx was not compacted",
        ));
    }
    Err(KeelError::with_detail(
        "VHDX_COMPACT_FAILED",
        "Windows could not compact ext4.vhdx (Optimize-VHD and diskpart both failed)",
        pick_error_text(&out.stdout, &out.stderr),
    ))
}

fn run_optimize_vhd_with_fallback(runner: &dyn CommandRunner, vhdx_path: &Path) -> KeelResult<()> {
    let escaped_path = escape_powershell_single_quoted(&vhdx_path.to_string_lossy());
    let ps_cmd = format!("Optimize-VHD -Path '{escaped_path}' -Mode Full -ErrorAction Stop");

    let optimize_out = runner.run(
        "powershell.exe",
        &[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &ps_cmd,
        ],
    );

    let optimize_err_detail = match optimize_out {
        Ok(out) if out.success => return Ok(()),
        Ok(out) => pick_error_text(&out.stdout, &out.stderr),
        Err(err) => err.to_string(),
    };

    // Fallback to diskpart.exe script
    let script_path = create_temp_diskpart_script(vhdx_path)?;
    let script_path_str = script_path.to_string_lossy().to_string();

    let diskpart_res = runner.run("diskpart.exe", &["/s", &script_path_str]);

    // Always clean up temporary diskpart script
    let _ = fs::remove_file(&script_path);

    match diskpart_res {
        Ok(out) if out.success => Ok(()),
        Ok(out) => {
            let diskpart_detail = pick_error_text(&out.stdout, &out.stderr);
            let combined =
                format!("Optimize-VHD: {optimize_err_detail} | diskpart: {diskpart_detail}");
            if looks_like_elevation_error(&combined) {
                Err(KeelError::with_detail(
                    "VHDX_ELEVATION_REQUIRED",
                    "Administrator privileges (UAC) are required to compact ext4.vhdx on this host",
                    combined,
                ))
            } else {
                Err(KeelError::with_detail(
                    "VHDX_COMPACT_FAILED",
                    "Failed to compact ext4.vhdx via Optimize-VHD and diskpart fallback",
                    combined,
                ))
            }
        }
        Err(err) => {
            let combined = format!("Optimize-VHD: {optimize_err_detail} | diskpart: {err}");
            Err(KeelError::with_detail(
                "VHDX_COMPACT_FAILED",
                "Failed to execute diskpart fallback for VHDX compaction",
                combined,
            ))
        }
    }
}

fn create_temp_diskpart_script(vhdx_path: &Path) -> KeelResult<PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let script_path = std::env::temp_dir().join(format!("keel_compact_{pid}_{nanos}.txt"));
    let script_body = build_diskpart_compact_script(vhdx_path);

    fs::write(&script_path, script_body).map_err(|err| {
        KeelError::with_detail(
            "VHDX_SCRIPT_WRITE_FAILED",
            "Failed to create temporary diskpart script",
            err.to_string(),
        )
    })?;

    Ok(script_path)
}

fn looks_like_elevation_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("access is denied")
        || lower.contains("0x80070005")
        || lower.contains("requires elevation")
        || lower.contains("administrator")
        || lower.contains("unauthorizedaccess")
}

fn pick_error_text(stdout: &str, stderr: &str) -> String {
    if !stderr.trim().is_empty() {
        stderr.trim().to_string()
    } else if !stdout.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        String::from("Command exited with non-zero status")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wsl::CommandOutput;
    use std::sync::{Arc, Mutex};

    type RecordedCalls = Arc<Mutex<Vec<(String, Vec<String>)>>>;
    type CommandResponder = Box<dyn Fn(&str, &[&str]) -> KeelResult<CommandOutput> + Send + Sync>;

    struct MockRunner {
        calls: RecordedCalls,
        responder: CommandResponder,
    }

    impl MockRunner {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&str, &[&str]) -> KeelResult<CommandOutput> + Send + Sync + 'static,
        {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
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
        std::env::temp_dir().join(format!("keel_vhdx_test_{label}_{nanos}"))
    }

    #[test]
    fn declined_uac_prompt_reports_cancelled_and_still_restarts_engine() {
        let dir = unique_temp_dir("uac_declined");
        let vhdx = resolve_vhdx_path(&dir.to_string_lossy());
        fs::create_dir_all(vhdx.parent().expect("vhdx parent")).expect("create wsl dir");
        fs::write(&vhdx, vec![0u8; 64]).expect("write vhdx");

        let runner = MockRunner::new(|prog, args| {
            let script = args.last().copied().unwrap_or("");
            if args == ["--list", "--verbose"] {
                return ok_out("  NAME        STATE    VERSION\n* keel-wsl    Running  2\n");
            }
            if prog == "powershell.exe" && script.contains("IsInRole") {
                return ok_out("False\r\n");
            }
            if prog == "powershell.exe" && script.contains("-Verb RunAs") {
                return Ok(CommandOutput {
                    status_code: Some(WIN32_ERROR_CANCELLED),
                    success: false,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            ok_out("")
        });
        let err = compact_keel_vhdx(&runner, &dir.to_string_lossy()).expect_err("declined");
        assert_eq!(err.code, "VHDX_ELEVATION_CANCELLED");

        let calls = runner.recorded_calls();
        assert!(!calls.iter().any(|(prog, _)| prog == "diskpart.exe"));
        let (last_prog, last_args) = calls.last().expect("calls");
        assert_eq!(last_prog, "wsl.exe");
        assert!(
            last_args.contains(&"sh".to_string()),
            "engine is started again"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_distro_list_refuses_shutdown() {
        let runner = MockRunner::new(|_, _| {
            Ok(CommandOutput {
                status_code: Some(1),
                success: false,
                stdout: String::new(),
                stderr: "boom".to_string(),
            })
        });
        let err = ensure_no_other_running_distros(&runner, "keel-wsl").expect_err("fail closed");
        assert_eq!(err.code, "WSL_LIST_FAILED");
    }

    #[test]
    fn diskpart_script_quotes_spaces_and_unicode_paths() {
        let p = PathBuf::from(r"C:\Users\Jöhn Doe\AppData\Local\Keel\wsl\ext4.vhdx");
        let script = build_diskpart_compact_script(&p);
        assert!(script.contains(
            "select vdisk file=\"C:\\Users\\Jöhn Doe\\AppData\\Local\\Keel\\wsl\\ext4.vhdx\""
        ));
        assert!(script.contains("attach vdisk readonly"));
        assert!(script.contains("compact vdisk"));
        assert!(script.contains("detach vdisk"));
    }

    #[test]
    fn diskpart_script_strips_quotes_and_newlines_from_path() {
        let injected = PathBuf::from("C:\\Keel\\ext4.vhdx\"\r\ncreate partition primary\nexit");
        let script = build_diskpart_compact_script(&injected);
        let first_line = script.lines().next().expect("select vdisk line");
        assert_eq!(
            first_line,
            "select vdisk file=\"C:\\Keel\\ext4.vhdxcreate partition primaryexit\""
        );
        assert!(!script.contains("create partition primary\n"));
    }

    #[test]
    fn compact_uses_optimize_vhd_and_measures_reclaimed_bytes() {
        let dir = unique_temp_dir("optimize_ok");
        let vhdx = resolve_vhdx_path(&dir.to_string_lossy());
        fs::create_dir_all(vhdx.parent().expect("vhdx parent")).expect("create wsl dir");
        fs::write(&vhdx, vec![0u8; 4096]).expect("write 4KB vhdx");

        let vhdx_clone = vhdx.clone();
        let runner = MockRunner::new(move |prog, args| {
            if prog == "wsl.exe" && args == ["--list", "--verbose"] {
                return ok_out("  NAME       STATE    VERSION\n  keel-wsl   Running  2\n");
            }
            if prog == "powershell.exe" {
                // Simulate shrinking the file from 4096 -> 1024 bytes
                let _ = fs::write(&vhdx_clone, vec![0u8; 1024]);
                return ok_out("");
            }
            ok_out("")
        });

        let result =
            compact_keel_vhdx(&runner, &dir.to_string_lossy()).expect("compaction should succeed");

        assert_eq!(result.before_bytes, 4096);
        assert_eq!(result.after_bytes, 1024);
        assert_eq!(result.reclaimed_bytes, 3072);

        let calls = runner.recorded_calls();
        assert!(calls
            .iter()
            .any(|(p, a)| p == "wsl.exe" && a == &["--shutdown"]));
        assert!(calls.iter().any(|(p, _)| p == "powershell.exe"));
        assert!(calls
            .iter()
            .any(|(p, a)| p == "wsl.exe"
                && a.starts_with(&["-d".to_string(), "keel-wsl".to_string()])));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_falls_back_to_diskpart_when_optimize_vhd_unavailable() {
        let dir = unique_temp_dir("diskpart fallback");
        let vhdx = resolve_vhdx_path(&dir.to_string_lossy());
        fs::create_dir_all(vhdx.parent().expect("vhdx parent")).expect("create wsl dir");
        fs::write(&vhdx, vec![0u8; 2048]).expect("write 2KB vhdx");

        let vhdx_clone = vhdx.clone();
        let captured_script = Arc::new(Mutex::new(String::new()));
        let captured_clone = Arc::clone(&captured_script);

        let runner = MockRunner::new(move |prog, args| {
            if prog == "wsl.exe" && args == ["--list", "--verbose"] {
                return ok_out("  NAME       STATE    VERSION\n  keel-wsl   Running  2\n");
            }
            if prog == "powershell.exe" {
                return Ok(CommandOutput {
                    status_code: Some(1),
                    success: false,
                    stdout: String::new(),
                    stderr: String::from(
                        "The term 'Optimize-VHD' is not recognized as the name of a cmdlet.",
                    ),
                });
            }
            if prog == "diskpart.exe" {
                if let Some(script_path) = args.get(1) {
                    if let Ok(content) = fs::read_to_string(script_path) {
                        if let Ok(mut guard) = captured_clone.lock() {
                            *guard = content;
                        }
                    }
                }
                let _ = fs::write(&vhdx_clone, vec![0u8; 512]);
                return ok_out("DiskPart successfully compacted the virtual disk file.");
            }
            ok_out("")
        });

        let result = compact_keel_vhdx(&runner, &dir.to_string_lossy())
            .expect("diskpart fallback should succeed");

        assert_eq!(result.before_bytes, 2048);
        assert_eq!(result.after_bytes, 512);
        assert_eq!(result.reclaimed_bytes, 1536);

        let script_text = captured_script
            .lock()
            .map_or_else(|_| String::new(), |g| g.clone());
        assert!(script_text.contains("compact vdisk"));
        assert!(script_text.contains("diskpart fallback"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_surfaces_elevation_error_when_both_denied() {
        let dir = unique_temp_dir("uac_denied");
        let vhdx = resolve_vhdx_path(&dir.to_string_lossy());
        fs::create_dir_all(vhdx.parent().expect("vhdx parent")).expect("create wsl dir");
        fs::write(&vhdx, vec![0u8; 1024]).expect("write 1KB vhdx");

        let runner = MockRunner::new(|prog, args| {
            if prog == "wsl.exe" && args == ["--list", "--verbose"] {
                return ok_out("  NAME       STATE    VERSION\n  keel-wsl   Running  2\n");
            }
            if prog == "powershell.exe" || prog == "diskpart.exe" {
                return Ok(CommandOutput {
                    status_code: Some(5),
                    success: false,
                    stdout: String::new(),
                    stderr: String::from("Access is denied. (0x80070005)"),
                });
            }
            ok_out("")
        });

        let err = compact_keel_vhdx(&runner, &dir.to_string_lossy())
            .expect_err("should return elevation error");
        assert_eq!(err.code, "VHDX_ELEVATION_REQUIRED");
        // Verify ext4.vhdx was left intact
        assert_eq!(fs::metadata(&vhdx).map_or(0, |m| m.len()), 1024);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_other_running_distros_filters_target_and_stopped_distros() {
        let sample = "\
  NAME            STATE           VERSION
* Ubuntu          Running         2
  Debian          Stopped         2
  keel-wsl        Running         2
  ubuntu          Running         2
  Arch Linux      Running         2
";
        let others = parse_other_running_distros(sample, KEEL_WSL_DISTRO);
        assert_eq!(others, vec!["Ubuntu", "Arch Linux"]);
    }

    #[test]
    fn compact_aborts_before_shutdown_when_other_distro_running_without_force() {
        let dir = unique_temp_dir("other_distro_guard");
        let vhdx = resolve_vhdx_path(&dir.to_string_lossy());
        fs::create_dir_all(vhdx.parent().expect("vhdx parent")).expect("create wsl dir");
        fs::write(&vhdx, vec![0u8; 4096]).expect("write 4KB vhdx");

        let runner = MockRunner::new(|prog, args| {
            if prog == "wsl.exe" && args == ["--list", "--verbose"] {
                return ok_out(
                    "  NAME       STATE    VERSION\n* Ubuntu     Running  2\n  keel-wsl   Running  2\n",
                );
            }
            ok_out("")
        });

        let err = compact_keel_vhdx(&runner, &dir.to_string_lossy())
            .expect_err("must refuse shutting down Ubuntu");
        assert_eq!(err.code, "WSL_OTHER_DISTROS_RUNNING");
        assert!(err
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("Ubuntu")));

        let calls = runner.recorded_calls();
        assert!(!calls
            .iter()
            .any(|(p, a)| p == "wsl.exe" && a == &["--shutdown"]));
        assert!(!calls.iter().any(|(p, _)| p == "powershell.exe"));
        assert!(!calls.iter().any(|(p, _)| p == "diskpart.exe"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_proceeds_when_other_distro_running_with_force_policy() {
        let dir = unique_temp_dir("other_distro_force");
        let vhdx = resolve_vhdx_path(&dir.to_string_lossy());
        fs::create_dir_all(vhdx.parent().expect("vhdx parent")).expect("create wsl dir");
        fs::write(&vhdx, vec![0u8; 4096]).expect("write 4KB vhdx");

        let vhdx_clone = vhdx.clone();
        let runner = MockRunner::new(move |prog, args| {
            if prog == "wsl.exe" && args == ["--list", "--verbose"] {
                return ok_out(
                    "  NAME       STATE    VERSION\n* Ubuntu     Running  2\n  keel-wsl   Running  2\n",
                );
            }
            if prog == "powershell.exe" {
                let _ = fs::write(&vhdx_clone, vec![0u8; 1024]);
                return ok_out("");
            }
            ok_out("")
        });

        let result = compact_keel_vhdx_with_policy(
            &runner,
            &dir.to_string_lossy(),
            OtherDistroShutdownPolicy::ForceShutdown,
        )
        .expect("force policy should proceed");
        assert_eq!(result.reclaimed_bytes, 3072);

        let calls = runner.recorded_calls();
        assert!(calls
            .iter()
            .any(|(p, a)| p == "wsl.exe" && a == &["--shutdown"]));

        let _ = fs::remove_dir_all(&dir);
    }
}
