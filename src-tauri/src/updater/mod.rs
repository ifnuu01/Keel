use crate::config;
use crate::contracts::{KeelError, KeelResult};
use crate::docker::builds_networks;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State, Url};
use tauri_plugin_updater::UpdaterExt;
use tracing::{info, warn};

/// Minimum interval between automatic startup update checks (24 hours).
pub const UPDATE_CHECK_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

/// Event channel emitted during update download & signature verification.
pub const UPDATER_PROGRESS_EVENT: &str = "updater:progress";

/// Default stable GitHub Releases manifest endpoint.
pub const STABLE_LATEST_JSON_URL: &str =
    "https://github.com/ifnuu01/Keel/releases/latest/download/latest.json";

/// GitHub Releases API endpoint used when `"Include pre-releases"` is enabled.
pub const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/ifnuu01/Keel/releases?per_page=10";

/// Public GitHub Releases page shown for portable downloads or manual release notes.
pub const RELEASES_PAGE_URL: &str = "https://github.com/ifnuu01/Keel/releases";

const GITHUB_API_TIMEOUT_SECS: u64 = 5;

/// High-level outcome of `check_for_updates`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateCheckStatus {
    Available,
    UpToDate,
    Skipped,
    Offline,
}

/// Structured update availability payload returned to Settings UI and startup notifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub status: UpdateCheckStatus,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub release_notes: Option<String>,
    pub release_url: Option<String>,
    pub published_at: Option<String>,
    pub is_portable: bool,
    pub is_prerelease: bool,
    pub message: String,
}

/// Live download & verification progress emitted on `updater:progress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgressEvent {
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub message: String,
}

/// Outcome of `install_available_update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateInstallStatus {
    Installed,
    BlockedByActiveBuilds,
    PortableOnly,
    UpToDate,
}

/// Structured result of `install_available_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstallResult {
    pub status: UpdateInstallStatus,
    pub active_builds: usize,
    pub message: String,
}

/// Pure check enforcing auto-update toggle and 24-hour startup throttle.
pub fn should_run_startup_check(auto_check: bool, last_check_ms: Option<i64>, now_ms: i64) -> bool {
    if !auto_check {
        return false;
    }
    let Some(last) = last_check_ms else {
        return true;
    };
    now_ms.saturating_sub(last) >= UPDATE_CHECK_INTERVAL_MS
}

/// Pure detector determining whether Keel is running as a standalone portable executable.
pub fn detect_portable_install_from_paths(
    exe_path: &Path,
    has_uninstaller_sibling: bool,
    portable_env: Option<&str>,
) -> bool {
    if let Some(env_val) = portable_env {
        let trimmed = env_val.trim();
        if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
            return true;
        }
        if trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
            return false;
        }
    }

    if has_uninstaller_sibling {
        return false;
    }

    let lower = exe_path.to_string_lossy().to_ascii_lowercase();
    !(lower.contains(r"\program files")
        || lower.contains(r"\appdata\local\programs\")
        || lower.contains(r"\appdata\local\keel\")
        || lower.contains(r"\target\debug\")
        || lower.contains(r"\target\release\"))
}

/// Runtime wrapper for portable install detection.
pub fn is_portable_install() -> bool {
    let portable_env = std::env::var("KEEL_PORTABLE").ok();
    let Ok(exe_path) = std::env::current_exe() else {
        return false;
    };
    let has_uninstaller = exe_path
        .parent()
        .is_some_and(|dir| dir.join("uninstall.exe").exists());
    detect_portable_install_from_paths(&exe_path, has_uninstaller, portable_env.as_deref())
}

#[derive(Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseEntry {
    html_url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GithubReleaseAsset>,
}

/// Select the newest eligible GitHub release containing a signed `latest.json` updater manifest.
pub fn select_release_manifest_url(
    releases_json: &str,
    include_prereleases: bool,
) -> Option<(String, String, bool)> {
    let releases: Vec<GithubReleaseEntry> = serde_json::from_str(releases_json).ok()?;
    for release in releases {
        if release.draft {
            continue;
        }
        if release.prerelease && !include_prereleases {
            continue;
        }
        if let Some(asset) = release
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("latest.json"))
        {
            return Some((
                asset.browser_download_url.clone(),
                release.html_url,
                release.prerelease,
            ));
        }
    }
    None
}

/// Map updater plugin failures into clear structured `KeelError`s, highlighting signature mismatches.
pub fn classify_updater_error(raw: &str) -> KeelError {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("signature")
        || lower.contains("minisign")
        || lower.contains("pubkey")
        || lower.contains("public key")
        || lower.contains("verification failed")
        || lower.contains("untrusted")
    {
        return KeelError::with_detail(
            "UPDATE_SIGNATURE_INVALID",
            "Update aborted: release signature is missing or invalid. Your current version was not modified.",
            raw.to_string(),
        );
    }

    if lower.contains("dns")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection")
        || lower.contains("network")
        || lower.contains("403")
        || lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("404")
    {
        return KeelError::with_detail(
            "UPDATE_OFFLINE",
            "Could not reach GitHub Releases (offline, rate-limited, or no signed manifest published yet).",
            raw.to_string(),
        );
    }

    KeelError::with_detail(
        "UPDATE_CHECK_FAILED",
        "Failed to check for updates",
        raw.to_string(),
    )
}

fn now_epoch_ms() -> i64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(ms).unwrap_or(i64::MAX)
}

async fn resolve_endpoint_for_channel(include_prereleases: bool) -> (String, String, bool) {
    if !include_prereleases {
        return (
            STABLE_LATEST_JSON_URL.to_string(),
            RELEASES_PAGE_URL.to_string(),
            false,
        );
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(GITHUB_API_TIMEOUT_SECS))
        .user_agent(format!("Keel-Updater/{}", env!("CARGO_PKG_VERSION")))
        .build();

    if let Ok(http) = client {
        if let Ok(resp) = http.get(GITHUB_RELEASES_API).send().await {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    if let Some(found) = select_release_manifest_url(&text, true) {
                        return found;
                    }
                }
            }
        }
    }

    (
        STABLE_LATEST_JSON_URL.to_string(),
        RELEASES_PAGE_URL.to_string(),
        false,
    )
}

async fn persist_last_check_timestamp(state: &AppState, now_ms: i64) {
    let updated_cfg = {
        let mut guard = state.config.write().await;
        guard.last_update_check_epoch_ms = Some(now_ms);
        guard.clone()
    };
    let data_dir = state.data_dir.clone();
    let _ = tokio::task::spawn_blocking(move || {
        config::persist_app_config_atomic(&data_dir, &updated_cfg)
    })
    .await;
}

/// Check GitHub Releases for a signed Keel update (throttled to 24h on automatic startup checks).
#[tauri::command]
pub async fn check_for_updates(
    app: AppHandle,
    state: State<'_, AppState>,
    force: bool,
) -> KeelResult<UpdateCheckResult> {
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let is_portable = is_portable_install();
    let now_ms = now_epoch_ms();

    let (auto_check, include_prereleases, last_check_ms) = {
        let cfg = state.config.read().await;
        (
            cfg.auto_check_updates,
            cfg.include_prereleases,
            cfg.last_update_check_epoch_ms,
        )
    };

    if !force && !should_run_startup_check(auto_check, last_check_ms, now_ms) {
        return Ok(UpdateCheckResult {
            status: UpdateCheckStatus::Skipped,
            current_version,
            latest_version: None,
            release_notes: None,
            release_url: None,
            published_at: None,
            is_portable,
            is_prerelease: false,
            message: if auto_check {
                String::from("Checked within the last 24 hours")
            } else {
                String::from("Automatic update checks are disabled")
            },
        });
    }

    persist_last_check_timestamp(&state, now_ms).await;

    let (endpoint_str, release_url, is_prerelease) =
        resolve_endpoint_for_channel(include_prereleases).await;
    let endpoint_url = Url::parse(&endpoint_str).map_err(|err| {
        KeelError::with_detail(
            "UPDATE_ENDPOINT_INVALID",
            "Invalid updater manifest URL",
            err.to_string(),
        )
    })?;

    let updater = app
        .updater_builder()
        .endpoints(vec![endpoint_url])
        .and_then(tauri_plugin_updater::UpdaterBuilder::build)
        .map_err(|err| classify_updater_error(&err.to_string()))?;

    match updater.check().await {
        Ok(Some(update)) => Ok(UpdateCheckResult {
            status: UpdateCheckStatus::Available,
            current_version: update.current_version,
            latest_version: Some(update.version.clone()),
            release_notes: update.body,
            release_url: Some(format!("{RELEASES_PAGE_URL}/tag/v{}", update.version)),
            published_at: update.date.map(|d| d.to_string()),
            is_portable,
            is_prerelease: is_prerelease || update.version.contains('-'),
            message: format!("Keel v{} is available", update.version),
        }),
        Ok(None) => Ok(UpdateCheckResult {
            status: UpdateCheckStatus::UpToDate,
            current_version,
            latest_version: None,
            release_notes: None,
            release_url: Some(release_url),
            published_at: None,
            is_portable,
            is_prerelease: false,
            message: String::from("You are running the latest version of Keel"),
        }),
        Err(err) => {
            let mapped = classify_updater_error(&err.to_string());
            if !force && mapped.code == "UPDATE_OFFLINE" {
                return Ok(UpdateCheckResult {
                    status: UpdateCheckStatus::Offline,
                    current_version,
                    latest_version: None,
                    release_notes: None,
                    release_url: Some(release_url),
                    published_at: None,
                    is_portable,
                    is_prerelease: false,
                    message: mapped.message,
                });
            }
            Err(mapped)
        }
    }
}

/// Download, verify minisign signature, cleanly stop host bridges (preserving `keel-wsl` containers), and install.
#[tauri::command]
pub async fn install_available_update(
    app: AppHandle,
    state: State<'_, AppState>,
    force_cancel_builds: bool,
) -> KeelResult<UpdateInstallResult> {
    if is_portable_install() {
        return Ok(UpdateInstallResult {
            status: UpdateInstallStatus::PortableOnly,
            active_builds: 0,
            message: format!(
                "Portable builds do not self-replace. Download the new version from {RELEASES_PAGE_URL}."
            ),
        });
    }

    let active_entries = builds_networks::list_active_builds(state.clone())
        .await
        .unwrap_or_default();
    let active_count = active_entries.iter().filter(|entry| !entry.stale).count();

    if active_count > 0 && !force_cancel_builds {
        return Ok(UpdateInstallResult {
            status: UpdateInstallStatus::BlockedByActiveBuilds,
            active_builds: active_count,
            message: format!(
                "{active_count} build(s) are currently running. Wait for them to finish or cancel them before installing."
            ),
        });
    }

    if active_count > 0 && force_cancel_builds {
        if let Ok(guard) = state.live_ui_builds.lock() {
            for entry in guard.values() {
                entry.cancel.cancel();
            }
        }
    }

    let include_prereleases = state.config.read().await.include_prereleases;
    let (endpoint_str, _, _) = resolve_endpoint_for_channel(include_prereleases).await;
    let endpoint_url = Url::parse(&endpoint_str).map_err(|err| {
        KeelError::with_detail(
            "UPDATE_ENDPOINT_INVALID",
            "Invalid updater manifest URL",
            err.to_string(),
        )
    })?;

    let updater = app
        .updater_builder()
        .endpoints(vec![endpoint_url])
        .and_then(tauri_plugin_updater::UpdaterBuilder::build)
        .map_err(|err| classify_updater_error(&err.to_string()))?;

    let Some(update) = updater
        .check()
        .await
        .map_err(|err| classify_updater_error(&err.to_string()))?
    else {
        return Ok(UpdateInstallResult {
            status: UpdateInstallStatus::UpToDate,
            active_builds: 0,
            message: String::from("Keel is already up to date"),
        });
    };

    let target_version = update.version.clone();
    let downloaded_acc = AtomicU64::new(0);
    let progress_app = app.clone();
    let done_app = app.clone();

    let _ = app.emit(
        UPDATER_PROGRESS_EVENT,
        UpdateProgressEvent {
            phase: String::from("downloading"),
            downloaded_bytes: 0,
            total_bytes: None,
            percent: Some(0),
            message: format!("Downloading Keel v{target_version}..."),
        },
    );

    // `update.download` verifies the minisign signature before returning the payload bytes.
    let bytes = update
        .download(
            move |chunk_len, content_len| {
                let delta = u64::try_from(chunk_len).unwrap_or(0);
                let prev = downloaded_acc.fetch_add(delta, Ordering::Relaxed);
                let total_now = prev.saturating_add(delta);
                let percent = content_len.and_then(|total| {
                    total_now
                        .saturating_mul(100)
                        .checked_div(total)
                        .and_then(|pct| u8::try_from(pct.min(100)).ok())
                });
                let _ = progress_app.emit(
                    UPDATER_PROGRESS_EVENT,
                    UpdateProgressEvent {
                        phase: String::from("downloading"),
                        downloaded_bytes: total_now,
                        total_bytes: content_len,
                        percent,
                        message: format!("Downloading Keel v{target_version}..."),
                    },
                );
            },
            move || {
                let _ = done_app.emit(
                    UPDATER_PROGRESS_EVENT,
                    UpdateProgressEvent {
                        phase: String::from("verifying"),
                        downloaded_bytes: 0,
                        total_bytes: None,
                        percent: Some(100),
                        message: String::from("Signature verified. Preparing clean restart..."),
                    },
                );
            },
        )
        .await
        .map_err(|err| {
            warn!("Updater download/verification failed: {err}");
            classify_updater_error(&err.to_string())
        })?;

    info!(
        "Verified signed Keel update v{}; stopping containers cleanly before installing",
        update.version
    );
    state.mark_quitting();
    // The keepalive dies with Keel and takes keel-wsl down, so containers must exit first.
    state.shutdown_all_background_services_graceful().await;

    if let Err(err) = update.install(&bytes) {
        warn!(error = %err, "Update install failed; bringing Keel's services back up");
        restore_services_after_failed_install(&app).await;
        return Err(classify_updater_error(&err.to_string()));
    }

    app.restart();
}

/// Brings background services and the engine back when the installer could not be launched.
async fn restore_services_after_failed_install(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.cancel_quitting();
    state.idle_sleep_monitor.start(app.clone());
    if app
        .get_webview_window(crate::tray::MAIN_WINDOW_LABEL)
        .is_some()
    {
        state.telemetry_controller.start(app.clone());
    }
    let status = match state.start_and_connect().await {
        Ok(status) => {
            state.start_docker_event_bridge(app.clone());
            status
        }
        Err(err) => {
            warn!(error = %err, "Engine did not come back after the failed update install");
            crate::docker::EngineStatus::offline(None, Some(err.to_string()))
        }
    };
    let _ = app.emit(crate::commands::ENGINE_STATUS_EVENT, &status);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn startup_check_respects_toggle_and_24h_throttle() {
        let now = 200_000_000_000i64;
        assert!(!should_run_startup_check(false, None, now));
        assert!(should_run_startup_check(true, None, now));
        assert!(!should_run_startup_check(
            true,
            Some(now - UPDATE_CHECK_INTERVAL_MS + 1_000),
            now
        ));
        assert!(should_run_startup_check(
            true,
            Some(now - UPDATE_CHECK_INTERVAL_MS),
            now
        ));
    }

    #[test]
    fn portable_detection_distinguishes_installed_vs_standalone_exe() {
        let downloads = PathBuf::from(r"C:\Users\dev\Downloads\keel.exe");
        assert!(detect_portable_install_from_paths(&downloads, false, None));
        assert!(!detect_portable_install_from_paths(&downloads, true, None));
        assert!(detect_portable_install_from_paths(
            &downloads,
            true,
            Some("1")
        ));

        let program_files = PathBuf::from(r"C:\Program Files\Keel\keel.exe");
        assert!(!detect_portable_install_from_paths(
            &program_files,
            false,
            None
        ));

        let local_programs = PathBuf::from(r"C:\Users\dev\AppData\Local\Programs\Keel\keel.exe");
        assert!(!detect_portable_install_from_paths(
            &local_programs,
            false,
            None
        ));
    }

    #[test]
    fn select_release_manifest_url_respects_prerelease_flag() {
        let fixture = r#"[
            {
                "html_url": "https://github.com/ifnuu01/Keel/releases/tag/v0.1.3-beta.1",
                "draft": false,
                "prerelease": true,
                "assets": [
                    { "name": "latest.json", "browser_download_url": "https://example.test/beta/latest.json" }
                ]
            },
            {
                "html_url": "https://github.com/ifnuu01/Keel/releases/tag/v0.1.2",
                "draft": false,
                "prerelease": false,
                "assets": [
                    { "name": "latest.json", "browser_download_url": "https://example.test/stable/latest.json" }
                ]
            }
        ]"#;

        let stable = select_release_manifest_url(fixture, false).expect("stable manifest");
        assert_eq!(stable.0, "https://example.test/stable/latest.json");
        assert!(!stable.2);

        let pre = select_release_manifest_url(fixture, true).expect("prerelease manifest");
        assert_eq!(pre.0, "https://example.test/beta/latest.json");
        assert!(pre.2);
    }

    #[test]
    fn classify_updater_error_distinguishes_tampered_signature_vs_offline() {
        let sig = classify_updater_error("minisign signature verification failed for latest.json");
        assert_eq!(sig.code, "UPDATE_SIGNATURE_INVALID");
        assert!(sig.message.contains("not modified"));

        let offline = classify_updater_error("HTTP 429 rate limit exceeded");
        assert_eq!(offline.code, "UPDATE_OFFLINE");
    }
}
