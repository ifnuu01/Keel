pub mod analyzer;
pub mod win_probe;
pub mod wsl_probe;

use crate::contracts::{ContainerSummary, DevRadarReport, KeelError, KeelResult, RadarSource};
use crate::docker::{list_containers, stop_container};
use crate::radar::analyzer::{analyze, RadarScanInput};
use crate::state::AppState;
use crate::wsl::SystemCommandRunner;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::State;

/// Request payload for terminating a host or WSL2 process with Safeguard #11 re-verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KillRadarProcessRequest {
    pub pid: u32,
    pub expected_start_time: Option<u64>,
    pub expected_exe_name: String,
    pub source: RadarSource,
}

/// Per-target failure detail during bulk orphan termination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkKillFailure {
    pub pid: u32,
    pub code: String,
    pub message: String,
}

/// Summary returned by bulk orphan cleanup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkKillResult {
    pub killed_count: u32,
    pub skipped_changed: u32,
    pub failures: Vec<BulkKillFailure>,
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

async fn probe_docker_containers_best_effort(state: &AppState) -> Vec<ContainerSummary> {
    if let Ok(client) = state.get_docker_client().await {
        if let Ok(containers) = list_containers(&client, false).await {
            return containers;
        }
    }

    Vec::new()
}

/// Validate that a URL is strictly HTTP/HTTPS before opening in the user's browser.
pub fn validate_http_url(url: &str) -> KeelResult<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new("INVALID_URL_FORMAT", "URL cannot be empty."));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(KeelError::new(
            "INVALID_URL_FORMAT",
            "URL contains invalid whitespace or control characters.",
        ));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '|' | '^' | '<' | '>' | '`' | '"' | '\\'))
    {
        return Err(KeelError::new(
            "INVALID_URL_FORMAT",
            "URL contains disallowed shell or delimiter characters.",
        ));
    }

    let parsed = reqwest::Url::parse(trimmed).map_err(|err| {
        KeelError::with_detail(
            "INVALID_URL_FORMAT",
            "URL is not a valid HTTP or HTTPS address.",
            err.to_string(),
        )
    })?;

    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(KeelError::with_detail(
            "INVALID_URL_SCHEME",
            "Only HTTP and HTTPS web service URLs can be opened in the browser.",
            trimmed.to_string(),
        ));
    }

    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(KeelError::new(
            "INVALID_URL_FORMAT",
            "URL must include a valid host.",
        ));
    }

    Ok(parsed.as_str().to_string())
}

/// Execute an on-demand Dev Radar scan across Windows Host (Win32), WSL2, and Docker.
/// Runs with 0% background CPU when Dev Radar is not actively mounted/visible.
#[tauri::command]
pub async fn scan_dev_radar(state: State<'_, AppState>) -> KeelResult<DevRadarReport> {
    let win_task = tokio::task::spawn_blocking(win_probe::probe_host);
    let wsl_task = tokio::task::spawn_blocking(|| {
        let runner = SystemCommandRunner;
        wsl_probe::probe_wsl(&runner)
    });
    let docker_containers = probe_docker_containers_best_effort(&state).await;

    let win_res = win_task.await.unwrap_or_default();
    let wsl_res = wsl_task.await.unwrap_or_default();

    let report = analyze(RadarScanInput {
        scanned_at: current_unix_ms(),
        wsl_online: wsl_res.wsl_online,
        host_sockets: win_res.sockets,
        host_processes: win_res.processes,
        wsl_sockets: wsl_res.sockets,
        wsl_processes: wsl_res.processes,
        docker_containers,
    });

    // Sync conflict + orphan counts to shared telemetry so StatusBar & Sidebar badges stay updated.
    {
        let mut telemetry = state.telemetry.write().await;
        telemetry.active_alerts = report.conflict_count.saturating_add(report.orphan_count);
    }

    Ok(report)
}

/// Terminate a single Host or WSL2 process after Safeguard #11 `(pid, start_time, exe_name)` verification.
/// Never terminates Docker-owned ports via OS kill; callers must use `stop_radar_docker_container`.
#[tauri::command]
pub async fn kill_radar_process(request: KillRadarProcessRequest) -> KeelResult<()> {
    if request.source == RadarSource::Docker {
        return Err(KeelError::new(
            "DOCKER_USE_CONTAINER_ACTION",
            "Docker-owned ports must be stopped via Docker container actions, not OS process kill.",
        ));
    }

    tokio::task::spawn_blocking(move || match request.source {
        RadarSource::Host => win_probe::terminate_host_process(
            request.pid,
            request.expected_start_time,
            &request.expected_exe_name,
        ),
        RadarSource::Wsl2 => {
            let runner = SystemCommandRunner;
            wsl_probe::terminate_wsl_process(&runner, request.pid, &request.expected_exe_name)
        }
        RadarSource::Docker => Err(KeelError::new(
            "DOCKER_USE_CONTAINER_ACTION",
            "Docker-owned ports must be stopped via Docker container actions.",
        )),
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "RADAR_TASK_FAILED",
            "Process termination worker failed unexpectedly.",
            err.to_string(),
        )
    })?
}

/// Safely terminate multiple orphaned AI/MCP processes, verifying each identity before killing.
#[tauri::command]
pub async fn kill_radar_orphans(
    targets: Vec<KillRadarProcessRequest>,
) -> KeelResult<BulkKillResult> {
    tokio::task::spawn_blocking(move || {
        let mut killed_count = 0u32;
        let mut skipped_changed = 0u32;
        let mut failures = Vec::new();
        let runner = SystemCommandRunner;

        for target in targets {
            let outcome = match target.source {
                RadarSource::Host => win_probe::terminate_host_process(
                    target.pid,
                    target.expected_start_time,
                    &target.expected_exe_name,
                ),
                RadarSource::Wsl2 => {
                    wsl_probe::terminate_wsl_process(&runner, target.pid, &target.expected_exe_name)
                }
                RadarSource::Docker => Err(KeelError::new(
                    "DOCKER_USE_CONTAINER_ACTION",
                    "Cannot OS-kill Docker containers.",
                )),
            };

            match outcome {
                Ok(()) => killed_count = killed_count.saturating_add(1),
                Err(err) => {
                    if err.code == "PROCESS_CHANGED" {
                        skipped_changed = skipped_changed.saturating_add(1);
                    }
                    failures.push(BulkKillFailure {
                        pid: target.pid,
                        code: err.code,
                        message: err.message,
                    });
                }
            }
        }

        BulkKillResult {
            killed_count,
            skipped_changed,
            failures,
        }
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "RADAR_TASK_FAILED",
            "Bulk orphan termination worker failed unexpectedly.",
            err.to_string(),
        )
    })
}

/// Stop a Docker container owning a port in Dev Radar using the Docker Engine API (never raw taskkill).
#[tauri::command]
pub async fn stop_radar_docker_container(
    state: State<'_, AppState>,
    container_id: String,
) -> KeelResult<()> {
    let trimmed = container_id.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "INVALID_CONTAINER_ID",
            "Container ID is required to stop a Docker container.",
        ));
    }

    let client = state.get_docker_client().await?;
    stop_container(&client, trimmed, Some(10)).await
}

/// Open a verified HTTP/HTTPS web service URL in the default browser.
#[tauri::command]
pub async fn open_radar_url(url: String) -> KeelResult<()> {
    let safe_url = validate_http_url(&url)?;

    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            std::process::Command::new("explorer.exe")
                .arg(&safe_url)
                .spawn()
                .map_err(|err| {
                    KeelError::with_detail(
                        "OPEN_URL_FAILED",
                        "Failed to open URL in default browser.",
                        err.to_string(),
                    )
                })?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = safe_url;
            Err(KeelError::new(
                "UNSUPPORTED_PLATFORM",
                "Opening URLs via explorer.exe is only supported on Windows.",
            ))
        }
    })
    .await
    .map_err(|err| {
        KeelError::with_detail(
            "RADAR_TASK_FAILED",
            "Failed to launch browser opener task.",
            err.to_string(),
        )
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_http_url_allows_only_http_and_https() {
        assert_eq!(
            validate_http_url("http://localhost:5173").expect("valid http"),
            "http://localhost:5173/"
        );
        assert_eq!(
            validate_http_url("https://localhost:8443/app").expect("valid https"),
            "https://localhost:8443/app"
        );
        assert_eq!(
            validate_http_url("http://127.0.0.1:3000/search?q=keel&tab=ports&page=2")
                .expect("valid query string with &"),
            "http://127.0.0.1:3000/search?q=keel&tab=ports&page=2"
        );

        assert!(validate_http_url("").is_err());
        assert!(validate_http_url("http://").is_err());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("postgres://localhost:5432").is_err());
        assert!(validate_http_url("redis://localhost:6379").is_err());
        assert!(validate_http_url("file:///C:/Windows/System32").is_err());
        assert!(validate_http_url("http://localhost:3000 & calc.exe").is_err());
        assert!(validate_http_url("http://localhost:3000&calc.exe").is_err());
        assert!(validate_http_url("http://localhost:3000|calc.exe").is_err());
        assert!(validate_http_url("http://localhost:3000/?q=1|calc").is_err());
        assert!(validate_http_url("http://localhost:3000\ncalc.exe").is_err());
    }
}
