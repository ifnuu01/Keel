use crate::contracts::{KeelError, KeelResult};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex as StdMutex;
use tokio_util::sync::CancellationToken;

/// Tauri event emitted with live transfer progress during Docker Desktop import.
pub const DOCKER_IMPORT_PROGRESS_EVENT: &str = "docker:import-progress";

/// Safety headroom preserved on the target drive during preflight disk checks (1 GiB).
pub const IMPORT_DISK_HEADROOM_BYTES: u64 = 1024 * 1024 * 1024;

/// Single container image discovered on Docker Desktop ready for optional import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDesktopImageItem {
    pub id: String,
    pub repo_tags: Vec<String>,
    pub primary_ref: String,
    pub size_bytes: u64,
    pub architecture: Option<String>,
    pub os: Option<String>,
    pub platform_warning: Option<String>,
    pub exists_in_keel: bool,
}

/// Single volume discovered on Docker Desktop ready for optional import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDesktopVolumeItem {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub size_bytes: Option<u64>,
    pub in_use_by_containers: Vec<String>,
    pub exists_in_keel: bool,
}

/// Inventory returned by `inspect_docker_desktop_import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDesktopImportInventory {
    pub source_available: bool,
    pub source_endpoint: Option<String>,
    pub source_error: Option<String>,
    pub keel_online: bool,
    pub keel_free_bytes: Option<u64>,
    pub images: Vec<DockerDesktopImageItem>,
    pub volumes: Vec<DockerDesktopVolumeItem>,
}

/// Selection request submitted to `start_docker_desktop_import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDesktopImportRequest {
    pub import_id: String,
    pub images: Vec<String>,
    pub volumes: Vec<String>,
    #[serde(default)]
    pub overwrite_existing_volumes: bool,
    #[serde(default)]
    pub ignore_disk_warning: bool,
}

/// Live progress payload emitted via `docker:import-progress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDesktopImportProgressEvent {
    pub import_id: String,
    pub phase: String,
    pub item_kind: Option<String>,
    pub item_name: Option<String>,
    pub index: usize,
    pub total: usize,
    pub bytes_transferred: u64,
    pub message: String,
    pub done: bool,
    pub cancelled: bool,
}

/// Per-item outcome included in [`DockerDesktopImportSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDesktopImportItemResult {
    pub kind: String,
    pub name: String,
    pub status: String,
    pub bytes_transferred: u64,
    pub warning: Option<String>,
    pub error: Option<String>,
}

/// Final summary returned when `start_docker_desktop_import` finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DockerDesktopImportSummary {
    pub import_id: String,
    pub images_imported: usize,
    pub volumes_imported: usize,
    pub skipped: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub total_bytes_transferred: u64,
    pub items: Vec<DockerDesktopImportItemResult>,
}

/// Thread-safe registry tracking active Docker Desktop import cancellation tokens.
#[derive(Debug, Default)]
pub struct ImportCancellationRegistry {
    tokens: StdMutex<HashMap<String, CancellationToken>>,
}

impl ImportCancellationRegistry {
    pub fn register(&self, import_id: &str) -> CancellationToken {
        let token = CancellationToken::new();
        if let Ok(mut guard) = self.tokens.lock() {
            if let Some(prev) = guard.insert(import_id.to_string(), token.clone()) {
                prev.cancel();
            }
        }
        token
    }

    pub fn cancel(&self, import_id: &str) -> bool {
        if let Ok(guard) = self.tokens.lock() {
            if let Some(token) = guard.get(import_id) {
                token.cancel();
                return true;
            }
        }
        false
    }

    pub fn remove(&self, import_id: &str) {
        if let Ok(mut guard) = self.tokens.lock() {
            guard.remove(import_id);
        }
    }

    pub fn cancel_all(&self) {
        if let Ok(mut guard) = self.tokens.lock() {
            for (_, token) in guard.drain() {
                token.cancel();
            }
        }
    }
}

/// Detect non-amd64 / non-linux image architectures that require emulation or may not match WSL2 `x86_64`.
pub fn platform_warning_for_arch(os: Option<&str>, arch: Option<&str>) -> Option<String> {
    let os_clean = os.map_or_default(str::trim);
    let arch_clean = arch.map_or_default(str::trim);

    if !os_clean.is_empty() && !os_clean.eq_ignore_ascii_case("linux") {
        return Some(format!(
            "Non-Linux image ({os_clean}/{}); may not run on keel-wsl",
            if arch_clean.is_empty() {
                "unknown"
            } else {
                arch_clean
            }
        ));
    }

    if !arch_clean.is_empty()
        && !arch_clean.eq_ignore_ascii_case("amd64")
        && !arch_clean.eq_ignore_ascii_case("x86_64")
    {
        return Some(format!(
            "Architecture '{arch_clean}' differs from x86_64/amd64 (requires QEMU/binfmt emulation)"
        ));
    }

    None
}

/// Normalize image tags from bollard summary and compute best primary reference for `export_image`.
pub fn select_primary_image_ref(id: &str, repo_tags: &[String]) -> (Vec<String>, String) {
    let filtered: Vec<String> = repo_tags
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty() && *t != "<none>:<none>")
        .map(str::to_string)
        .collect();
    let primary = filtered
        .first()
        .cloned()
        .unwrap_or_else(|| id.trim().to_string());
    (filtered, primary)
}

/// Guard against accidentally importing from Keel's own endpoint into Keel.
pub fn validate_source_vs_keel_endpoint(
    source_endpoint: &str,
    keel_endpoint: Option<&str>,
    source_server_name: Option<&str>,
) -> KeelResult<()> {
    let src_norm = source_endpoint.trim().to_ascii_lowercase();
    if src_norm.contains("keel_docker_engine") {
        return Err(KeelError::new(
            "IMPORT_SELF_ENDPOINT_BLOCKED",
            "Refusing to import from Keel's own Named Pipe endpoint",
        ));
    }

    if let Some(keel) = keel_endpoint {
        if src_norm == keel.trim().to_ascii_lowercase() {
            return Err(KeelError::new(
                "IMPORT_SELF_ENDPOINT_BLOCKED",
                format!("Source endpoint '{source_endpoint}' matches Keel's active endpoint"),
            ));
        }
    }

    if let Some(name) = source_server_name {
        if name.to_ascii_lowercase().contains("keel-wsl") {
            return Err(KeelError::new(
                "IMPORT_SELF_ENDPOINT_BLOCKED",
                "Source Docker Engine identifies as 'keel-wsl'; refusing self-import",
            ));
        }
    }

    Ok(())
}

/// Ensure estimated import footprint fits within available free disk space + safety headroom.
pub fn check_disk_space_guard(
    estimated_bytes: u64,
    free_bytes: Option<u64>,
    ignore_disk_warning: bool,
) -> KeelResult<()> {
    if ignore_disk_warning || estimated_bytes == 0 {
        return Ok(());
    }
    let Some(free) = free_bytes else {
        return Ok(());
    };
    let required = estimated_bytes.saturating_add(IMPORT_DISK_HEADROOM_BYTES);
    if required > free {
        let req_gb = (required as f64) / (1024.0 * 1024.0 * 1024.0);
        let free_gb = (free as f64) / (1024.0 * 1024.0 * 1024.0);
        return Err(KeelError::new(
            "IMPORT_INSUFFICIENT_DISK",
            format!(
                "Selected import needs ~{req_gb:.1} GB (including 1.0 GB headroom), but only {free_gb:.1} GB is free on Keel's drive"
            ),
        ));
    }
    Ok(())
}

/// Build a lookup set of Keel image IDs and repo tags for `exists_in_keel` badge calculation.
pub fn build_keel_image_lookup(ids: &[String], tags: &[String]) -> HashSet<String> {
    let mut set = HashSet::new();
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            set.insert(trimmed.to_string());
        }
    }
    for tag in tags {
        let trimmed = tag.trim();
        if !trimmed.is_empty() && trimmed != "<none>:<none>" {
            set.insert(trimmed.to_string());
        }
    }
    set
}

/// Parsed CLI options for `keel import docker-desktop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportCliOptions {
    pub import_all: bool,
    pub images: Vec<String>,
    pub volumes: Vec<String>,
    pub overwrite_existing_volumes: bool,
    pub ignore_disk_warning: bool,
    pub json: bool,
}

/// Parse `keel import docker-desktop [--all] [--images a,b] [--volumes x,y] [--overwrite] [--ignore-disk-warning] [--json]`.
pub fn parse_import_cli_args(args: &[String]) -> Option<Result<ImportCliOptions, String>> {
    if args.first().map(String::as_str) != Some("import") {
        return None;
    }
    if args.get(1).map(String::as_str) != Some("docker-desktop") {
        return Some(Err(String::from(
            "Usage: keel-cli import docker-desktop [--all | --images <ref,...> --volumes <name,...>] [--overwrite] [--ignore-disk-warning] [--json]",
        )));
    }

    let mut opts = ImportCliOptions {
        import_all: false,
        images: Vec::new(),
        volumes: Vec::new(),
        overwrite_existing_volumes: false,
        ignore_disk_warning: false,
        json: false,
    };

    let mut idx = 2;
    while idx < args.len() {
        match args[idx].as_str() {
            "--all" => opts.import_all = true,
            "--overwrite" => opts.overwrite_existing_volumes = true,
            "--ignore-disk-warning" => opts.ignore_disk_warning = true,
            "--json" => opts.json = true,
            "--images" => {
                let Some(val) = args.get(idx + 1) else {
                    return Some(Err(String::from(
                        "--images expects a comma-separated value",
                    )));
                };
                opts.images.extend(split_csv_args(val));
                idx += 1;
            }
            "--volumes" => {
                let Some(val) = args.get(idx + 1) else {
                    return Some(Err(String::from(
                        "--volumes expects a comma-separated value",
                    )));
                };
                opts.volumes.extend(split_csv_args(val));
                idx += 1;
            }
            other => {
                return Some(Err(format!(
                    "Unknown argument '{other}' for import docker-desktop"
                )));
            }
        }
        idx += 1;
    }

    Some(Ok(opts))
}

fn split_csv_args(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_warning_flags_arm64_and_windows_images() {
        assert_eq!(
            platform_warning_for_arch(Some("linux"), Some("amd64")),
            None
        );
        assert_eq!(
            platform_warning_for_arch(Some("linux"), Some("x86_64")),
            None
        );
        let arm =
            platform_warning_for_arch(Some("linux"), Some("arm64")).expect("arm64 should warn");
        assert!(arm.contains("arm64"));
        let win = platform_warning_for_arch(Some("windows"), Some("amd64"))
            .expect("windows image should warn");
        assert!(win.contains("windows"));
    }

    #[test]
    fn disk_space_guard_blocks_when_free_plus_headroom_insufficient() {
        let err =
            check_disk_space_guard(5 * 1024 * 1024 * 1024, Some(5 * 1024 * 1024 * 1024), false)
                .expect_err("should block without 1GB headroom");
        assert_eq!(err.code, "IMPORT_INSUFFICIENT_DISK");

        check_disk_space_guard(5 * 1024 * 1024 * 1024, Some(5 * 1024 * 1024 * 1024), true)
            .expect("override should allow");
        check_disk_space_guard(4 * 1024 * 1024 * 1024, Some(10 * 1024 * 1024 * 1024), false)
            .expect("plenty of space should allow");
    }

    #[test]
    fn validate_source_vs_keel_blocks_self_import() {
        assert!(
            validate_source_vs_keel_endpoint("//./pipe/keel_docker_engine", None, None).is_err()
        );
        assert!(validate_source_vs_keel_endpoint(
            "//./pipe/docker_engine",
            Some("//./pipe/docker_engine"),
            None
        )
        .is_err());
        assert!(validate_source_vs_keel_endpoint(
            "//./pipe/docker_engine",
            Some("//./pipe/keel_docker_engine"),
            Some("keel-wsl")
        )
        .is_err());
        assert!(validate_source_vs_keel_endpoint(
            "//./pipe/dockerDesktopLinuxEngine",
            Some("//./pipe/keel_docker_engine"),
            Some("Docker Desktop")
        )
        .is_ok());
    }

    #[test]
    fn cancellation_registry_registers_cancels_and_removes() {
        let reg = ImportCancellationRegistry::default();
        let tok = reg.register("imp-1");
        assert!(!tok.is_cancelled());
        assert!(reg.cancel("imp-1"));
        assert!(tok.is_cancelled());
        reg.remove("imp-1");
        assert!(!reg.cancel("imp-1"));
    }

    #[test]
    fn parse_import_cli_args_parses_all_and_csv_flags() {
        let args: Vec<String> = [
            "import",
            "docker-desktop",
            "--images",
            "postgres:16,redis:7",
            "--volumes",
            "pg_data",
            "--overwrite",
            "--json",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();

        let parsed = parse_import_cli_args(&args)
            .expect("matched import")
            .expect("valid args");
        assert_eq!(parsed.images, vec!["postgres:16", "redis:7"]);
        assert_eq!(parsed.volumes, vec!["pg_data"]);
        assert!(parsed.overwrite_existing_volumes);
        assert!(parsed.json);
        assert!(!parsed.import_all);
    }
}
