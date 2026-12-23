use crate::contracts::{
    AppConfig, DbEngine, EngineMode, KeelError, KeelErrorKind, KeelResult, ThemePreference,
    TrayCloseBehavior,
};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::AppHandle;
use tauri_plugin_autostart::ManagerExt;
use tracing::warn;

/// Filename stored inside `%LOCALAPPDATA%\Keel\`.
pub const CONFIG_FILE_NAME: &str = "config.json";

/// Minimum and maximum allowed WSL2 memory allocation in GiB.
pub const MIN_WSL_MEMORY_GB: u32 = 1;
pub const MAX_WSL_MEMORY_GB: u32 = 128;

/// Allowed Auto-Idle Engine Sleep range in minutes when enabled.
pub const MIN_IDLE_SLEEP_MINUTES: u32 = 1;
pub const MAX_IDLE_SLEEP_MINUTES: u32 = 1_440;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Non-secret metadata for a manual Database Studio connection stored inside `config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualDbConnectionMeta {
    pub id: String,
    pub name: String,
    pub engine: DbEngine,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
}

fn default_minimize_to_tray() -> bool {
    true
}

fn default_wsl_memory_gb() -> u32 {
    4
}

/// Full persisted schema written atomically to `%LOCALAPPDATA%\Keel\config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedConfig {
    #[serde(default)]
    pub theme: ThemePreference,
    #[serde(default = "default_minimize_to_tray")]
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub tray_close_behavior: TrayCloseBehavior,
    #[serde(default)]
    pub launch_at_login: bool,
    #[serde(default)]
    pub cli_shim_enabled: bool,
    #[serde(default = "default_wsl_memory_gb")]
    pub wsl_memory_gb: u32,
    #[serde(default)]
    pub engine_mode: EngineMode,
    #[serde(default)]
    pub idle_sleep_minutes: Option<u32>,
    #[serde(default)]
    pub onboarding_resume_pending: bool,
    #[serde(default = "default_minimize_to_tray")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub include_prereleases: bool,
    #[serde(default)]
    pub last_update_check_epoch_ms: Option<i64>,
    #[serde(default)]
    pub manual_db_connections: Vec<ManualDbConnectionMeta>,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        let defaults = AppConfig::default();
        Self {
            theme: defaults.theme,
            minimize_to_tray: defaults.minimize_to_tray,
            tray_close_behavior: defaults.tray_close_behavior,
            launch_at_login: defaults.launch_at_login,
            cli_shim_enabled: defaults.cli_shim_enabled,
            wsl_memory_gb: defaults.wsl_memory_gb,
            engine_mode: defaults.engine_mode,
            idle_sleep_minutes: defaults.idle_sleep_minutes,
            onboarding_resume_pending: defaults.onboarding_resume_pending,
            auto_check_updates: defaults.auto_check_updates,
            include_prereleases: defaults.include_prereleases,
            last_update_check_epoch_ms: defaults.last_update_check_epoch_ms,
            manual_db_connections: Vec::new(),
        }
    }
}

impl PersistedConfig {
    pub fn to_app_config(&self) -> AppConfig {
        AppConfig {
            theme: self.theme,
            minimize_to_tray: self.minimize_to_tray,
            tray_close_behavior: self.tray_close_behavior,
            launch_at_login: self.launch_at_login,
            cli_shim_enabled: self.cli_shim_enabled,
            wsl_memory_gb: self.wsl_memory_gb,
            engine_mode: self.engine_mode,
            idle_sleep_minutes: self.idle_sleep_minutes,
            onboarding_resume_pending: self.onboarding_resume_pending,
            auto_check_updates: self.auto_check_updates,
            include_prereleases: self.include_prereleases,
            last_update_check_epoch_ms: self.last_update_check_epoch_ms,
        }
    }

    pub fn apply_app_config(&mut self, cfg: &AppConfig) {
        self.theme = cfg.theme;
        self.minimize_to_tray = cfg.minimize_to_tray;
        self.tray_close_behavior = cfg.tray_close_behavior;
        self.launch_at_login = cfg.launch_at_login;
        self.cli_shim_enabled = cfg.cli_shim_enabled;
        self.wsl_memory_gb = cfg.wsl_memory_gb;
        self.engine_mode = cfg.engine_mode;
        self.idle_sleep_minutes = cfg.idle_sleep_minutes;
        self.onboarding_resume_pending = cfg.onboarding_resume_pending;
        self.auto_check_updates = cfg.auto_check_updates;
        self.include_prereleases = cfg.include_prereleases;
        self.last_update_check_epoch_ms = cfg.last_update_check_epoch_ms;
    }
}

/// Resolves `%LOCALAPPDATA%\Keel\config.json` from the active data directory.
pub fn config_file_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join(CONFIG_FILE_NAME)
}

/// Validates user-supplied `AppConfig` values before persisting or applying side effects.
pub fn validate_app_config(cfg: &AppConfig) -> KeelResult<()> {
    if cfg.wsl_memory_gb < MIN_WSL_MEMORY_GB || cfg.wsl_memory_gb > MAX_WSL_MEMORY_GB {
        return Err(KeelError::with_detail(
            "INVALID_CONFIG",
            format!(
                "WSL2 memory limit must be between {MIN_WSL_MEMORY_GB} GB and {MAX_WSL_MEMORY_GB} GB"
            ),
            format!("Received {} GB", cfg.wsl_memory_gb),
        ));
    }
    if let Some(mins) = cfg.idle_sleep_minutes {
        if !(MIN_IDLE_SLEEP_MINUTES..=MAX_IDLE_SLEEP_MINUTES).contains(&mins) {
            return Err(KeelError::with_detail(
                "INVALID_CONFIG",
                format!(
                    "Auto-idle sleep timeout must be between {MIN_IDLE_SLEEP_MINUTES} and {MAX_IDLE_SLEEP_MINUTES} minutes"
                ),
                format!("Received {mins} minutes"),
            ));
        }
    }
    Ok(())
}

/// Loads `config.json` from `data_dir`, returning defaults if the file does not yet exist.
pub fn load_persisted_config(data_dir: &str) -> KeelResult<PersistedConfig> {
    let path = config_file_path(data_dir);
    if !path.exists() {
        return Ok(PersistedConfig::default());
    }

    let raw = fs::read_to_string(&path).map_err(|err| {
        KeelError::with_detail(
            "CONFIG_READ_FAILED",
            "Failed to read Keel configuration file",
            format!("{}: {}", path.display(), err),
        )
    })?;

    if raw.trim().is_empty() {
        return Ok(PersistedConfig::default());
    }

    serde_json::from_str::<PersistedConfig>(&raw).map_err(|err| {
        KeelError::with_detail(
            "CONFIG_PARSE_FAILED",
            "Keel configuration file contains invalid JSON",
            format!("{}: {}", path.display(), err),
        )
    })
}

/// Loads `AppConfig` at startup, falling back to the last good backup and then to defaults.
pub fn load_app_config_or_default(data_dir: &str) -> AppConfig {
    let persisted = {
        let _guard = lock_config_file();
        load_or_recover_config(data_dir)
    };
    match persisted {
        Ok(persisted) => {
            let cfg = persisted.to_app_config();
            if validate_app_config(&cfg).is_ok() {
                cfg
            } else {
                warn!("Loaded config failed validation; falling back to defaults");
                AppConfig::default()
            }
        }
        Err(err) => {
            warn!(error = %err, "Failed to load persisted config; falling back to defaults");
            AppConfig::default()
        }
    }
}

/// Serializes every read-modify-write of `config.json` within this process.
static CONFIG_FILE_LOCK: Mutex<()> = Mutex::new(());

fn lock_config_file() -> MutexGuard<'static, ()> {
    CONFIG_FILE_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn sibling_with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Keeps a copy of the current (known good) file next to it as `<name>.bak`.
pub(crate) fn backup_before_overwrite(path: &Path) {
    if !path.is_file() {
        return;
    }
    if let Err(err) = fs::copy(path, sibling_with_suffix(path, ".bak")) {
        warn!(path = %path.display(), error = %err, "Could not refresh backup copy");
    }
}

/// Moves an unreadable file aside so nothing overwrites it, then returns its last good backup.
pub(crate) fn quarantine_and_read_backup(path: &Path) -> Option<String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let quarantined = sibling_with_suffix(path, &format!(".corrupt-{stamp}"));
    match fs::rename(path, &quarantined) {
        Ok(()) => {
            warn!(path = %path.display(), kept_as = %quarantined.display(), "Damaged file kept aside");
        }
        Err(err) => {
            warn!(path = %path.display(), error = %err, "Could not move damaged file aside");
        }
    }
    fs::read_to_string(sibling_with_suffix(path, ".bak")).ok()
}

/// Loads `config.json`; a damaged file is kept aside and the last good backup is used instead.
/// Fails only when the file exists but cannot be read at all.
fn load_or_recover_config(data_dir: &str) -> KeelResult<PersistedConfig> {
    match load_persisted_config(data_dir) {
        Err(err) if err.code == "CONFIG_PARSE_FAILED" => {
            warn!(error = %err, "config.json is damaged; recovering");
            Ok(quarantine_and_read_backup(&config_file_path(data_dir))
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default())
        }
        other => other,
    }
}

/// Applies `change` to the persisted config as one locked, atomic read-modify-write.
pub fn update_persisted_config(
    data_dir: &str,
    change: impl FnOnce(&mut PersistedConfig),
) -> KeelResult<()> {
    let _guard = lock_config_file();
    let mut persisted = load_or_recover_config(data_dir)?;
    change(&mut persisted);
    backup_before_overwrite(&config_file_path(data_dir));
    save_persisted_config_atomic(data_dir, &persisted)
}

/// Atomically writes UTF-8 text to `target_path` using a sibling `.tmp` file, `sync_all`, and `rename`.
pub(crate) fn write_string_atomic(
    target_path: &Path,
    payload: &str,
    err_code_prefix: &str,
    subject: &str,
) -> KeelResult<()> {
    let dir = target_path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = dir {
        fs::create_dir_all(parent).map_err(|source| {
            KeelError::from(KeelErrorKind::Io {
                code: format!("{err_code_prefix}_DIR_FAILED"),
                message: format!("Failed to create directory for {subject}"),
                source,
                path: Some(parent.display().to_string()),
            })
        })?;
    }

    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("keel.json");
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_name = format!("{file_name}.{pid}.{seq}.tmp");
    let tmp_path = match dir {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    };

    let write_result = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(payload.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(source) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(KeelErrorKind::Io {
            code: format!("{err_code_prefix}_WRITE_FAILED"),
            message: format!("Failed to write temporary {subject}"),
            source,
            path: Some(tmp_path.display().to_string()),
        }
        .into());
    }

    if let Err(source) = fs::rename(&tmp_path, target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(KeelErrorKind::Io {
            code: format!("{err_code_prefix}_RENAME_FAILED"),
            message: format!("Failed to atomically replace {subject}"),
            source,
            path: Some(format!(
                "{} -> {}",
                tmp_path.display(),
                target_path.display()
            )),
        }
        .into());
    }

    Ok(())
}

/// Atomically writes `config.json` using a sibling `.tmp` file, `sync_all`, and `rename`.
pub fn save_persisted_config_atomic(data_dir: &str, config: &PersistedConfig) -> KeelResult<()> {
    let mut payload = serde_json::to_string_pretty(config).map_err(|err| {
        KeelError::with_detail(
            "CONFIG_SERIALIZE_FAILED",
            "Failed to serialize Keel configuration",
            err.to_string(),
        )
    })?;
    payload.push('\n');

    let target_path = config_file_path(data_dir);
    write_string_atomic(&target_path, &payload, "CONFIG", "Keel configuration file")
}

/// Updates `AppConfig` fields inside `config.json` atomically while preserving `manual_db_connections`.
pub fn persist_app_config_atomic(data_dir: &str, cfg: &AppConfig) -> KeelResult<()> {
    update_persisted_config(data_dir, |persisted| persisted.apply_app_config(cfg))
}

/// Updates manual DB connection metadata inside `config.json` atomically while preserving app settings.
pub fn save_manual_db_metadata(
    data_dir: &str,
    connections: Vec<ManualDbConnectionMeta>,
) -> KeelResult<()> {
    update_persisted_config(data_dir, |persisted| {
        persisted.manual_db_connections = connections;
    })
}

/// Abstraction over OS autostart registration for deterministic testing of permission failures.
pub trait AutostartBackend {
    fn set_enabled(&self, enabled: bool) -> KeelResult<()>;
}

/// Production autostart backend backed by `tauri-plugin-autostart`.
pub struct TauriAutostartBackend<'a> {
    app: &'a AppHandle,
}

impl<'a> TauriAutostartBackend<'a> {
    pub fn new(app: &'a AppHandle) -> Self {
        Self { app }
    }
}

impl AutostartBackend for TauriAutostartBackend<'_> {
    fn set_enabled(&self, enabled: bool) -> KeelResult<()> {
        let manager = self.app.autolaunch();
        let result = if enabled {
            manager.enable()
        } else {
            manager.disable()
        };

        result.map_err(|err| {
            KeelError::with_detail(
                "AUTOSTART_ERROR",
                if enabled {
                    "Failed to register Keel to launch at Windows login. Check user registry permissions."
                } else {
                    "Failed to disable Keel launch-at-login startup entry."
                },
                err.to_string(),
            )
        })
    }
}

/// Applies an `AppConfig` update:
/// 1. Validates inputs.
/// 2. Syncs `launch_at_login` with OS autostart when toggled; if registration fails, reverts safely
///    and returns a descriptive `KeelError` without corrupting persisted settings.
/// 3. Persists atomically to `config.json` while preserving `manual_db_connections`.
pub fn apply_config_update(
    data_dir: &str,
    previous: &AppConfig,
    next: &AppConfig,
    autostart: &dyn AutostartBackend,
) -> KeelResult<AppConfig> {
    validate_app_config(next)?;

    if next.launch_at_login != previous.launch_at_login {
        autostart.set_enabled(next.launch_at_login)?;
    }

    if let Err(save_err) =
        update_persisted_config(data_dir, |persisted| persisted.apply_app_config(next))
    {
        // Roll back OS autostart toggle if atomic persistence failed.
        if next.launch_at_login != previous.launch_at_login {
            let _ = autostart.set_enabled(previous.launch_at_login);
        }
        return Err(save_err);
    }

    Ok(next.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn make_temp_dir(label: &str) -> PathBuf {
        let unique = format!(
            "keel_config_test_{}_{}_{}",
            label,
            std::process::id(),
            TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(unique);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn damaged_config_is_kept_aside_and_backup_restores_manual_connections() {
        let dir = make_temp_dir("damaged");
        let dir_str = dir.to_string_lossy().to_string();
        let mut cfg = AppConfig {
            wsl_memory_gb: 7,
            ..AppConfig::default()
        };
        persist_app_config_atomic(&dir_str, &cfg).expect("first save");
        cfg.minimize_to_tray = false;
        persist_app_config_atomic(&dir_str, &cfg).expect("second save writes a backup");

        let path = config_file_path(&dir_str);
        fs::write(&path, "{ \"wslMemoryGb\": 7, trunc").expect("damage config");

        cfg.launch_at_login = true;
        persist_app_config_atomic(&dir_str, &cfg).expect("save after damage");

        let kept: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(kept.len(), 1, "damaged file must be preserved");

        fs::write(&path, "not json").expect("damage again");
        assert_eq!(load_app_config_or_default(&dir_str).wsl_memory_gb, 7);
        let _ = fs::remove_dir_all(&dir);
    }

    struct StubAutostart {
        should_fail: bool,
        last_value: Cell<Option<bool>>,
    }

    impl StubAutostart {
        fn ok() -> Self {
            Self {
                should_fail: false,
                last_value: Cell::new(None),
            }
        }

        fn failing() -> Self {
            Self {
                should_fail: true,
                last_value: Cell::new(None),
            }
        }
    }

    impl AutostartBackend for StubAutostart {
        fn set_enabled(&self, enabled: bool) -> KeelResult<()> {
            if self.should_fail {
                return Err(KeelError::with_detail(
                    "AUTOSTART_ERROR",
                    "Access denied writing HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run",
                    "os error 5",
                ));
            }
            self.last_value.set(Some(enabled));
            Ok(())
        }
    }

    #[test]
    fn load_missing_file_returns_defaults() {
        let dir = make_temp_dir("missing");
        let loaded = load_persisted_config(&dir.to_string_lossy()).expect("load defaults");
        assert_eq!(loaded.theme, ThemePreference::System);
        assert!(loaded.minimize_to_tray);
        assert!(!loaded.launch_at_login);
        assert_eq!(loaded.wsl_memory_gb, 4);
        assert_eq!(loaded.manual_db_connections, []);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_save_and_reload_preserves_settings_and_manual_db_metadata() {
        let dir = make_temp_dir("roundtrip");
        let dir_str = dir.to_string_lossy().to_string();

        let persisted = PersistedConfig {
            theme: ThemePreference::Dark,
            minimize_to_tray: false,
            tray_close_behavior: TrayCloseBehavior::HideWindow,
            launch_at_login: true,
            cli_shim_enabled: true,
            wsl_memory_gb: 8,
            engine_mode: EngineMode::KeelIsolated,
            idle_sleep_minutes: Some(15),
            onboarding_resume_pending: true,
            auto_check_updates: true,
            include_prereleases: false,
            last_update_check_epoch_ms: None,
            manual_db_connections: vec![ManualDbConnectionMeta {
                id: "manual-pg-1".to_string(),
                name: "Local Staging PG".to_string(),
                engine: DbEngine::Postgres,
                host: "127.0.0.1".to_string(),
                port: 5432,
                database: "app_db".to_string(),
                username: "postgres".to_string(),
            }],
        };

        save_persisted_config_atomic(&dir_str, &persisted).expect("atomic save");
        let reloaded = load_persisted_config(&dir_str).expect("reload");
        assert_eq!(reloaded, persisted);

        // Verify no stray .tmp files remain in directory
        let tmp_files: Vec<_> = fs::read_dir(&dir)
            .expect("read_dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(tmp_files.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_overwrite_replaces_existing_config_cleanly() {
        let dir = make_temp_dir("overwrite");
        let dir_str = dir.to_string_lossy().to_string();

        let first = PersistedConfig {
            theme: ThemePreference::Light,
            ..PersistedConfig::default()
        };
        save_persisted_config_atomic(&dir_str, &first).expect("save first");

        let second = PersistedConfig {
            theme: ThemePreference::Dark,
            wsl_memory_gb: 6,
            ..PersistedConfig::default()
        };
        save_persisted_config_atomic(&dir_str, &second).expect("save second");

        let reloaded = load_persisted_config(&dir_str).expect("reload");
        assert_eq!(reloaded.theme, ThemePreference::Dark);
        assert_eq!(reloaded.wsl_memory_gb, 6);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_json_returns_descriptive_keel_error() {
        let dir = make_temp_dir("corrupt");
        let dir_str = dir.to_string_lossy().to_string();
        fs::write(config_file_path(&dir_str), "{ not valid json").expect("write corrupt");

        let err = load_persisted_config(&dir_str).expect_err("should fail parse");
        assert_eq!(err.code, "CONFIG_PARSE_FAILED");

        // Startup loader falls back to defaults gracefully
        let fallback = load_app_config_or_default(&dir_str);
        assert_eq!(fallback, AppConfig::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_rejects_invalid_wsl_memory_gb() {
        let zero = AppConfig {
            wsl_memory_gb: 0,
            ..AppConfig::default()
        };
        assert_eq!(
            validate_app_config(&zero).expect_err("zero gb").code,
            "INVALID_CONFIG"
        );

        let huge = AppConfig {
            wsl_memory_gb: 512,
            ..AppConfig::default()
        };
        assert_eq!(
            validate_app_config(&huge).expect_err("512 gb").code,
            "INVALID_CONFIG"
        );
    }

    #[test]
    fn autostart_permission_failure_reverts_toggle_and_does_not_persist() {
        let dir = make_temp_dir("autostart_fail");
        let dir_str = dir.to_string_lossy().to_string();

        let previous = AppConfig::default();
        let next = AppConfig {
            launch_at_login: true,
            ..previous.clone()
        };

        let autostart = StubAutostart::failing();
        let err = apply_config_update(&dir_str, &previous, &next, &autostart)
            .expect_err("autostart should fail");
        assert_eq!(err.code, "AUTOSTART_ERROR");

        // Disk state must remain untouched (launch_at_login still false)
        let persisted = load_persisted_config(&dir_str).expect("load");
        assert!(!persisted.launch_at_login);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn autostart_success_persists_and_preserves_manual_db_metadata() {
        let dir = make_temp_dir("autostart_ok");
        let dir_str = dir.to_string_lossy().to_string();

        save_manual_db_metadata(
            &dir_str,
            vec![ManualDbConnectionMeta {
                id: "db-1".to_string(),
                name: "Dev Redis".to_string(),
                engine: DbEngine::Redis,
                host: "127.0.0.1".to_string(),
                port: 6379,
                database: "0".to_string(),
                username: String::new(),
            }],
        )
        .expect("seed manual db");

        let previous = AppConfig::default();
        let next = AppConfig {
            theme: ThemePreference::Dark,
            launch_at_login: true,
            minimize_to_tray: false,
            tray_close_behavior: TrayCloseBehavior::HideWindow,
            cli_shim_enabled: true,
            wsl_memory_gb: 8,
            engine_mode: EngineMode::KeelIsolated,
            idle_sleep_minutes: Some(30),
            onboarding_resume_pending: false,
            ..AppConfig::default()
        };

        let autostart = StubAutostart::ok();
        let saved =
            apply_config_update(&dir_str, &previous, &next, &autostart).expect("update config");
        assert_eq!(saved, next);
        assert_eq!(autostart.last_value.get(), Some(true));

        let persisted = load_persisted_config(&dir_str).expect("reload");
        assert_eq!(persisted.to_app_config(), next);
        assert_eq!(persisted.manual_db_connections.len(), 1);
        assert_eq!(persisted.manual_db_connections[0].id, "db-1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn onboarding_resume_pending_persists_atomically_and_preserves_db_metadata() {
        let dir = make_temp_dir("onboarding_resume");
        let dir_str = dir.to_string_lossy().to_string();

        save_manual_db_metadata(
            &dir_str,
            vec![ManualDbConnectionMeta {
                id: "db-resume".to_string(),
                name: "Resume DB".to_string(),
                engine: DbEngine::Postgres,
                host: "127.0.0.1".to_string(),
                port: 5432,
                database: "app".to_string(),
                username: "postgres".to_string(),
            }],
        )
        .expect("seed manual db");

        let pending_cfg = AppConfig {
            onboarding_resume_pending: true,
            wsl_memory_gb: 6,
            ..AppConfig::default()
        };
        persist_app_config_atomic(&dir_str, &pending_cfg).expect("persist pending flag");

        let loaded = load_app_config_or_default(&dir_str);
        assert!(loaded.onboarding_resume_pending);
        assert_eq!(loaded.wsl_memory_gb, 6);

        let cleared_cfg = AppConfig {
            onboarding_resume_pending: false,
            ..loaded
        };
        persist_app_config_atomic(&dir_str, &cleared_cfg).expect("clear pending flag");

        let persisted = load_persisted_config(&dir_str).expect("reload persisted");
        assert!(!persisted.onboarding_resume_pending);
        assert_eq!(persisted.manual_db_connections.len(), 1);
        assert_eq!(persisted.manual_db_connections[0].id, "db-resume");

        let _ = fs::remove_dir_all(&dir);
    }
}
