use crate::contracts::{KeelError, KeelResult};
use crate::wsl::provision::{self, WslPrerequisiteReport};
use crate::wsl::{CommandOutput, CommandRunner};
use serde::{Deserialize, Serialize};

/// Windows `ERROR_CANCELLED` exit code returned when the user declines a UAC prompt.
pub const WIN32_ERROR_CANCELLED: i32 = 1223;

/// Windows `ERROR_SUCCESS_REBOOT_REQUIRED` exit code returned by Windows feature/WSL installers.
pub const WIN32_ERROR_SUCCESS_REBOOT_REQUIRED: i32 = 3010;

/// Builds a PowerShell launcher that runs `program` elevated (UAC) and forwards its exit code,
/// or exits with [`WIN32_ERROR_CANCELLED`] when the user declines.
///
/// `argument_list` is a PowerShell list literal and must only contain trusted, quoted values.
pub(crate) fn build_elevated_launcher_ps(program: &str, argument_list: &str) -> String {
    format!(
        "\
try {{ \
  $p = Start-Process -FilePath '{program}' -ArgumentList @({argument_list}) -Verb RunAs -Wait -PassThru -ErrorAction Stop; \
  if ($null -eq $p) {{ exit 1 }} \
  exit $p.ExitCode \
}} catch {{ \
  $ex = $_.Exception; \
  $isCancel = $false; \
  while ($null -ne $ex) {{ \
    if (($ex -is [System.ComponentModel.Win32Exception] -and $ex.NativeErrorCode -eq 1223) -or ($ex.HResult -eq -2147023673)) {{ \
      $isCancel = $true; \
      break \
    }} \
    $ex = $ex.InnerException \
  }} \
  if ($isCancel) {{ exit 1223 }} \
  [Console]::Error.WriteLine($_.Exception.Message); \
  exit 1 \
}}"
    )
}

/// Domain outcome of attempting one-click UAC WSL2 enablement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WslEnableOutcome {
    AlreadyEnabled,
    RebootRequired,
    UserCancelled,
}

/// Structured IPC result returned to the onboarding wizard after `enable_wsl2_elevated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslEnableResult {
    pub outcome: WslEnableOutcome,
    pub message: String,
    pub onboarding_resume_pending: bool,
    pub prerequisites: WslPrerequisiteReport,
}

/// Pure classifier mapping UAC process output and post-run WSL2 readiness to [`WslEnableOutcome`].
pub fn parse_elevation_outcome(
    output: &CommandOutput,
    post_check_ready: bool,
) -> KeelResult<WslEnableOutcome> {
    let combined = format!("{}\n{}", output.stdout, output.stderr);
    let lower = combined.to_ascii_lowercase();

    if output.status_code == Some(WIN32_ERROR_CANCELLED)
        || lower.contains("canceled by the user")
        || lower.contains("cancelled by the user")
        || lower.contains("error_cancelled")
    {
        return Ok(WslEnableOutcome::UserCancelled);
    }

    if output.status_code == Some(WIN32_ERROR_SUCCESS_REBOOT_REQUIRED) {
        return Ok(WslEnableOutcome::RebootRequired);
    }

    let mentions_reboot = lower.contains("reboot") || lower.contains("restart");
    let mentions_already = lower.contains("already installed") || lower.contains("already enabled");

    if output.success || mentions_already {
        if mentions_reboot {
            return Ok(WslEnableOutcome::RebootRequired);
        }
        if post_check_ready {
            return Ok(WslEnableOutcome::AlreadyEnabled);
        }
        return Ok(WslEnableOutcome::RebootRequired);
    }

    let detail = if output.stderr.trim().is_empty() {
        output.stdout.trim().to_string()
    } else {
        output.stderr.trim().to_string()
    };

    Err(KeelError::with_detail(
        "WSL_ELEVATION_FAILED",
        "Failed to enable WSL2 automatically",
        if detail.is_empty() {
            format!(
                "Elevated wsl --install --no-distribution exited with code {:?}",
                output.status_code
            )
        } else {
            detail
        },
    ))
}

/// Trigger UAC-elevated `wsl.exe --install --no-distribution` if WSL2 prerequisites are not yet met.
pub fn enable_wsl2_elevated(
    runner: &dyn CommandRunner,
) -> KeelResult<(WslEnableOutcome, WslPrerequisiteReport)> {
    let before = provision::check_prerequisites(runner);
    if before.wsl2_ready {
        return Ok((WslEnableOutcome::AlreadyEnabled, before));
    }

    let launcher = build_elevated_launcher_ps("wsl.exe", "'--install','--no-distribution'");
    let output = runner.run(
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

    let after = provision::check_prerequisites(runner);
    let outcome = parse_elevation_outcome(&output, after.wsl2_ready)?;
    Ok((outcome, after))
}

/// Human-friendly status message corresponding to each [`WslEnableOutcome`].
pub fn outcome_message(outcome: WslEnableOutcome) -> &'static str {
    match outcome {
        WslEnableOutcome::AlreadyEnabled => {
            "WSL2 prerequisites are already enabled and ready on this machine."
        }
        WslEnableOutcome::RebootRequired => {
            "WSL2 features were enabled. Restart Windows to finish activation - Keel will automatically resume setup."
        }
        WslEnableOutcome::UserCancelled => {
            "Administrator permission (UAC) was cancelled. Retry 1-click setup or run the command manually."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type Responder = Box<dyn Fn(&str, &[&str]) -> KeelResult<CommandOutput> + Send + Sync>;

    struct MockElevationRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        responder: Responder,
    }

    impl MockElevationRunner {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&str, &[&str]) -> KeelResult<CommandOutput> + Send + Sync + 'static,
        {
            Self {
                calls: Mutex::new(Vec::new()),
                responder: Box::new(f),
            }
        }

        fn calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls.lock().map_or_else(|_| Vec::new(), |g| g.clone())
        }
    }

    impl CommandRunner for MockElevationRunner {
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

    fn ok_out(stdout: &str) -> CommandOutput {
        CommandOutput {
            status_code: Some(0),
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    #[test]
    fn skips_uac_prompt_when_wsl2_is_already_ready() {
        let runner = MockElevationRunner::new(|prog, args| {
            if prog == "wsl.exe" && args == ["--status"] {
                return Ok(ok_out("Default Version: 2\nWSL version: 2.3.24.0"));
            }
            if prog == "wsl.exe" && args == ["--list", "--verbose"] {
                return Ok(ok_out("  NAME   STATE   VERSION\n"));
            }
            Err(KeelError::new(
                "UNEXPECTED_CALL",
                "powershell UAC should not be invoked when ready",
            ))
        });

        let (outcome, report) = enable_wsl2_elevated(&runner).expect("already enabled");
        assert_eq!(outcome, WslEnableOutcome::AlreadyEnabled);
        assert!(report.wsl2_ready);
        assert!(!runner.calls().iter().any(|(p, _)| p == "powershell.exe"));
    }

    #[test]
    fn returns_user_cancelled_calmly_on_uac_decline() {
        let runner = MockElevationRunner::new(|prog, args| {
            if prog == "wsl.exe" && args == ["--status"] {
                return Err(KeelError::new("OS_COMMAND_NOT_FOUND", "wsl.exe missing"));
            }
            if prog == "powershell.exe" {
                return Ok(CommandOutput {
                    status_code: Some(WIN32_ERROR_CANCELLED),
                    success: false,
                    stdout: String::new(),
                    stderr: String::from("The operation was canceled by the user."),
                });
            }
            Ok(ok_out(""))
        });

        let (outcome, report) = enable_wsl2_elevated(&runner).expect("cancel is non-fatal");
        assert_eq!(outcome, WslEnableOutcome::UserCancelled);
        assert!(!report.wsl2_ready);

        // Ensure powershell command strictly hardcodes `--install` and `--no-distribution`
        let calls = runner.calls();
        let ps_call = calls
            .iter()
            .find(|(p, _)| p == "powershell.exe")
            .expect("powershell call recorded");
        let script = ps_call.1.last().expect("command payload");
        assert!(script.contains("'wsl.exe'"));
        assert!(script.contains("'--install','--no-distribution'"));
        assert!(script.contains("-Verb RunAs"));
    }

    #[test]
    fn detects_reboot_required_on_exit_3010_and_pending_wsl_activation() {
        let output_3010 = CommandOutput {
            status_code: Some(WIN32_ERROR_SUCCESS_REBOOT_REQUIRED),
            success: false,
            stdout: String::new(),
            stderr: String::new(),
        };
        assert_eq!(
            parse_elevation_outcome(&output_3010, false).expect("3010 reboot"),
            WslEnableOutcome::RebootRequired
        );

        let output_zero_needs_reboot = CommandOutput {
            status_code: Some(0),
            success: true,
            stdout: String::from("The requested operation is successful. Changes will not be effective until the system is rebooted."),
            stderr: String::new(),
        };
        assert_eq!(
            parse_elevation_outcome(&output_zero_needs_reboot, true).expect("reboot text"),
            WslEnableOutcome::RebootRequired
        );

        let output_zero_not_ready_yet = CommandOutput {
            status_code: Some(0),
            success: true,
            stdout: String::new(),
            stderr: String::new(),
        };
        assert_eq!(
            parse_elevation_outcome(&output_zero_not_ready_yet, false).expect("post check false"),
            WslEnableOutcome::RebootRequired
        );
    }

    #[test]
    fn detects_already_enabled_when_post_check_becomes_ready() {
        let output = CommandOutput {
            status_code: Some(0),
            success: true,
            stdout: String::from("WSL is already installed."),
            stderr: String::new(),
        };
        assert_eq!(
            parse_elevation_outcome(&output, true).expect("ready"),
            WslEnableOutcome::AlreadyEnabled
        );
    }

    #[test]
    fn unexpected_non_zero_exit_code_returns_structured_error() {
        let output = CommandOutput {
            status_code: Some(5),
            success: false,
            stdout: String::new(),
            stderr: String::from("Access is denied."),
        };
        let err = parse_elevation_outcome(&output, false).expect_err("should fail");
        assert_eq!(err.code, "WSL_ELEVATION_FAILED");
        assert!(err
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("Access is denied"));
    }

    #[test]
    fn outcome_enum_serializes_as_camel_case() {
        assert_eq!(
            serde_json::to_value(WslEnableOutcome::AlreadyEnabled).expect("serialize"),
            "alreadyEnabled"
        );
        assert_eq!(
            serde_json::to_value(WslEnableOutcome::RebootRequired).expect("serialize"),
            "rebootRequired"
        );
        assert_eq!(
            serde_json::to_value(WslEnableOutcome::UserCancelled).expect("serialize"),
            "userCancelled"
        );
    }
}
