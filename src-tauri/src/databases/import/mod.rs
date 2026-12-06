pub mod csv_import;
pub mod sql_import;

pub use csv_import::{
    import_csv_file, import_csv_on_pool, parse_csv_record_from_reader, preview_csv_file,
    validate_column_mapping, CsvColumnMapping, CsvImportRequest, CsvPreview,
};
pub use sql_import::{
    import_sql_file, import_sql_reader_on_pool, SqlImportRequest, StreamingSqlSplitter,
};

use crate::contracts::{KeelError, KeelResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tokio_util::sync::CancellationToken;

/// Hard upper bound for imported `.csv` / `.sql` files (256 MiB).
pub const MAX_IMPORT_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Default number of rows/statements processed per batch.
pub const DEFAULT_IMPORT_BATCH_SIZE: u32 = 500;
/// Maximum number of rows/statements processed per batch.
pub const MAX_IMPORT_BATCH_SIZE: u32 = 1_000;
/// Default per-batch execution timeout in seconds.
pub const DEFAULT_IMPORT_TIMEOUT_SECS: u64 = 60;
/// Minimum per-batch execution timeout in seconds.
pub const MIN_IMPORT_TIMEOUT_SECS: u64 = 1;
/// Maximum per-batch execution timeout in seconds.
pub const MAX_IMPORT_TIMEOUT_SECS: u64 = 300;
/// Throttle interval for progress channel emissions.
pub(crate) const IMPORT_PROGRESS_THROTTLE_MS: u64 = 50;

/// Transaction strategy for data import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ImportCommitMode {
    /// Wrap the entire import in one transaction; roll back everything on failure or cancel.
    #[default]
    Atomic,
    /// Commit every `rows` rows/statements; roll back the current uncommitted batch on failure or cancel.
    CommitEvery { rows: u32 },
}

/// Ordered progress event streamed over `tauri::ipc::Channel<ImportProgress>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum ImportProgress {
    Started {
        total: u64,
    },
    Batch {
        done: u64,
        total: u64,
    },
    Finished {
        #[serde(rename = "rowsImported")]
        rows_imported: u64,
        #[serde(rename = "durationMs")]
        duration_ms: u64,
    },
    Failed {
        done: u64,
        total: u64,
        #[serde(rename = "failedRow")]
        failed_row: Option<u64>,
        error: String,
        #[serde(rename = "rolledBack")]
        rolled_back: bool,
    },
}

/// Final structured summary returned by CSV and SQL import commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResultSummary {
    pub import_id: String,
    pub rows_imported: u64,
    pub duration_ms: u64,
    pub rolled_back: bool,
    pub cancelled: bool,
    pub failed_row: Option<u64>,
    pub error: Option<String>,
}

/// Sink for [`ImportProgress`] events (IPC channel in production, vector collector in tests).
pub enum ImportProgressSink {
    Channel(Channel<ImportProgress>),
    Collector(Arc<StdMutex<Vec<ImportProgress>>>),
    Noop,
}

impl ImportProgressSink {
    pub fn emit(&self, event: ImportProgress) {
        match self {
            Self::Channel(ch) => {
                let _ = ch.send(event);
            }
            Self::Collector(buf) => {
                if let Ok(mut guard) = buf.lock() {
                    guard.push(event);
                }
            }
            Self::Noop => {}
        }
    }
}

/// Tracks active import `CancellationToken`s so the UI Cancel button or app shutdown can abort in-flight imports.
#[derive(Default)]
pub struct ImportCancelRegistry {
    active: StdMutex<HashMap<String, CancellationToken>>,
}

impl ImportCancelRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async signature for existing .await callers while using std::sync::Mutex for synchronous shutdown cancellation"
    )]
    pub async fn register(&self, import_id: &str, token: CancellationToken) {
        if let Ok(mut guard) = self.active.lock() {
            guard.insert(import_id.to_string(), token);
        }
    }

    #[allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async signature for existing .await callers while using std::sync::Mutex for synchronous shutdown cancellation"
    )]
    pub async fn clear(&self, import_id: &str) {
        if let Ok(mut guard) = self.active.lock() {
            guard.remove(import_id);
        }
    }

    #[allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async signature for existing .await callers while using std::sync::Mutex for synchronous shutdown cancellation"
    )]
    pub async fn cancel(&self, import_id: &str) -> bool {
        let token = self
            .active
            .lock()
            .ok()
            .and_then(|guard| guard.get(import_id).cloned());
        if let Some(tok) = token {
            tok.cancel();
            true
        } else {
            false
        }
    }

    /// Cancels all in-flight import tokens synchronously (used on app shutdown).
    pub fn cancel_all(&self) {
        let tokens: Vec<CancellationToken> = self
            .active
            .lock()
            .ok()
            .map_or_default(|mut guard| guard.drain().map(|(_, tok)| tok).collect());
        for tok in tokens {
            tok.cancel();
        }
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

/// Validates that `path` points to an existing regular file within `max_bytes`.
pub async fn validate_import_file_path(path: &Path, max_bytes: u64) -> KeelResult<u64> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "IMPORT_INVALID_PATH",
            "Import file path cannot be empty.",
        ));
    }
    if is_unc_or_device_path(trimmed) {
        return Err(KeelError::new(
            "IMPORT_INVALID_PATH",
            "UNC and Windows device paths are not allowed for import files.",
        ));
    }

    let meta = tokio::fs::metadata(path).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            KeelError::with_detail(
                "IMPORT_FILE_NOT_FOUND",
                "Import file was not found.",
                raw.into_owned(),
            )
        } else {
            KeelError::with_detail(
                "IMPORT_IO_ERROR",
                "Failed to inspect import file.",
                err.to_string(),
            )
        }
    })?;

    if !meta.is_file() {
        return Err(KeelError::new(
            "IMPORT_INVALID_PATH",
            "Import path must point to a regular file.",
        ));
    }

    let size = meta.len();
    if size > max_bytes {
        let max_mib = max_bytes / (1024 * 1024);
        let actual_mib = size / (1024 * 1024);
        return Err(KeelError::new(
            "IMPORT_FILE_TOO_LARGE",
            format!(
                "Import file ({actual_mib} MiB) exceeds the maximum allowed size of {max_mib} MiB."
            ),
        ));
    }

    Ok(size)
}

pub(crate) fn clamp_import_batch_size(batch_size: Option<u32>) -> usize {
    let clamped = batch_size
        .unwrap_or(DEFAULT_IMPORT_BATCH_SIZE)
        .clamp(1, MAX_IMPORT_BATCH_SIZE);
    usize::try_from(clamped).unwrap_or(500)
}

pub(crate) fn clamp_import_timeout(timeout_secs: Option<u64>) -> Duration {
    let clamped = timeout_secs
        .unwrap_or(DEFAULT_IMPORT_TIMEOUT_SECS)
        .clamp(MIN_IMPORT_TIMEOUT_SECS, MAX_IMPORT_TIMEOUT_SECS);
    Duration::from_secs(clamped)
}

pub(crate) fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod unc_path_tests {
    use super::*;

    #[tokio::test]
    async fn validate_import_file_path_rejects_unc_and_device_paths() {
        for bad in [
            r"\\attacker.example\share\dump.sql",
            "//attacker.example/share/dump.csv",
            r"\\?\C:\dump.sql",
            r"\\.\pipe\evil",
        ] {
            let err = validate_import_file_path(Path::new(bad), MAX_IMPORT_FILE_BYTES)
                .await
                .expect_err("UNC/device import path must be rejected");
            assert_eq!(err.code, "IMPORT_INVALID_PATH");
        }
    }
}

#[cfg(test)]
mod cancel_all_tests {
    use super::*;

    #[tokio::test]
    async fn cancel_all_aborts_all_registered_imports_and_clears_registry() {
        let registry = ImportCancelRegistry::new();
        let t1 = CancellationToken::new();
        let t2 = CancellationToken::new();
        registry.register("imp-1", t1.clone()).await;
        registry.register("imp-2", t2.clone()).await;

        registry.cancel_all();

        assert!(t1.is_cancelled());
        assert!(t2.is_cancelled());
        assert!(!registry.cancel("imp-1").await);
    }
}
