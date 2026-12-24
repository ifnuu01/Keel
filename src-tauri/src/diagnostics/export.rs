//! One text file with everything needed to look into a problem: the Doctor report and the recent
//! logs, with passwords and the Windows user name removed.

use super::probes::SystemDiagnosticsProbe;
use super::{format_diagnostics_text, run_diagnostics_with_probe};
use crate::contracts::{KeelError, KeelResult};
use crate::databases::secrets::redact_connection_uri;
use crate::docker::wsl_bridge::{active_wsl_bridge_distro, read_dockerd_log_tail};
use crate::state::AppState;
use sqlx::types::chrono::Utc;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use tauri::State;

const LOG_TAIL_BYTES: u64 = 200 * 1024;
const SECRET_KEYS: [&str; 7] = [
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "authorization",
];

/// Masks the value after every `password=`, `token: ` and similar key in one line.
fn mask_secret_values(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    while let Some((at, key)) = SECRET_KEYS
        .iter()
        .filter_map(|key| lower[cursor..].find(key).map(|at| (cursor + at, *key)))
        .min()
    {
        let after_key = at + key.len();
        let rest = &line[after_key..];
        let value_start = rest
            .find(|c: char| !matches!(c, '"' | '\'' | '\\' | ' '))
            .filter(|&i| rest[i..].starts_with(['=', ':']))
            .map(|i| i + 1);
        out.push_str(&line[cursor..after_key]);
        cursor = after_key;
        let Some(value_start) = value_start else {
            continue;
        };
        let value = rest[value_start..].trim_start_matches([' ', '"', '\'', '\\']);
        let value_at = line.len() - value.len();
        // `Authorization: Bearer abc` keeps its secret in the second word.
        let end = if key == "authorization" {
            value.len()
        } else {
            value
                .find([' ', '"', '\'', ',', ';', '&', '\\', '}'])
                .unwrap_or(value.len())
        };
        out.push_str(&line[after_key..value_at]);
        if end > 0 {
            out.push_str("***");
        }
        cursor = value_at + end;
    }
    out.push_str(&line[cursor..]);
    out
}

fn redact(text: &str, user_profile: Option<&str>) -> String {
    let mut clean = redact_connection_uri(text);
    if let Some(profile) = user_profile.filter(|p| p.len() > 3) {
        for form in [
            profile.to_string(),
            profile.replace('\\', "\\\\"),
            profile.replace('\\', "/"),
        ] {
            clean = clean.replace(&form, "%USERPROFILE%");
        }
    }
    clean
        .lines()
        .map(mask_secret_values)
        .collect::<Vec<_>>()
        .join("\n")
}

fn read_tail(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start))?;
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    if start == 0 {
        return Ok(text);
    }
    // The first line is most likely cut in half.
    Ok(text
        .split_once('\n')
        .map_or(String::new(), |(_, rest)| rest.to_string()))
}

/// Daily log names sort by date, so the newest one is the last.
fn newest_log(data_dir: &Path) -> Option<PathBuf> {
    fs::read_dir(data_dir.join("logs"))
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "log"))
        .max()
}

/// Writes the diagnostics file to the Downloads folder, shows it in Explorer and returns its path.
#[tauri::command]
pub async fn export_diagnostics(state: State<'_, AppState>) -> KeelResult<String> {
    let probe = SystemDiagnosticsProbe::new(state.data_dir.clone());
    let report = run_diagnostics_with_probe(&probe).await;
    let keel_log = newest_log(Path::new(&state.data_dir))
        .and_then(|path| read_tail(&path, LOG_TAIL_BYTES).ok())
        .unwrap_or_else(|| "No Keel log was found.".to_string());
    // Only an engine that answers is asked: running a command in a stopped distro starts it.
    let client = state.docker_client.read().await.clone();
    let online = match client {
        Some(client) => client.ping_once().await.is_ok(),
        None => false,
    };
    let engine_log = match active_wsl_bridge_distro().filter(|_| online) {
        Some(distro) => read_dockerd_log_tail(&distro)
            .await
            .unwrap_or_else(|err| format!("Could not read the engine log: {err}")),
        None => "The Keel engine is not running, so its log was not read.".to_string(),
    };

    let now = Utc::now();
    let text = format!(
        "Keel {} diagnostics, {} UTC\nPasswords and your Windows user name were removed. Container names and paths were not.\n\n{}\n\n===== Keel log =====\n{keel_log}\n\n===== Engine log (dockerd) =====\n{engine_log}\n",
        env!("CARGO_PKG_VERSION"),
        now.format("%Y-%m-%d %H:%M:%S"),
        format_diagnostics_text(&report),
    );

    let profile = std::env::var("USERPROFILE").map_err(|err| {
        KeelError::with_detail(
            "DIAGNOSTICS_EXPORT_FAILED",
            "Could not find your user folder",
            err.to_string(),
        )
    })?;
    let folder = Path::new(&profile).join("Downloads");
    let path = folder.join(format!(
        "keel-diagnostics-{}.txt",
        now.format("%Y%m%d-%H%M%S")
    ));
    fs::create_dir_all(&folder)
        .and_then(|()| fs::write(&path, redact(&text, Some(&profile))))
        .map_err(|err| {
            KeelError::with_detail(
                "DIAGNOSTICS_EXPORT_FAILED",
                "Could not write the diagnostics file",
                err.to_string(),
            )
        })?;
    let _ = std::process::Command::new("explorer.exe")
        .arg(&folder)
        .spawn();
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_passwords_tokens_and_the_user_folder() {
        let raw = "open postgres://app:hunter2@db:5432/x\n\
                   POSTGRES_PASSWORD=hunter2 PORT=5432\n\
                   {\"token\": \"hunter2\", \"path\": \"C:\\\\Users\\\\someone\\\\x\"}\n\
                   Authorization: Bearer hunter2\n\
                   data at C:\\Users\\someone\\AppData and C:/Users/someone/x\n\
                   the password was wrong";
        let clean = redact(raw, Some("C:\\Users\\someone"));
        assert!(!clean.contains("hunter2"), "{clean}");
        assert!(!clean.contains("someone"), "{clean}");
        assert!(clean.contains("PORT=5432"));
        assert!(clean.contains("the password was wrong"));
    }

    #[test]
    fn tail_keeps_whole_lines_only() {
        let path = std::env::temp_dir().join(format!("keel-tail-{}.log", uuid::Uuid::new_v4()));
        fs::write(&path, "first line\nsecond\nthird\n").expect("write");
        assert_eq!(
            read_tail(&path, 16).expect("tail"),
            "second\nthird\n".to_string()
        );
        assert_eq!(read_tail(&path, 1024).expect("tail").lines().count(), 3);
        let _ = fs::remove_file(path);
    }
}
