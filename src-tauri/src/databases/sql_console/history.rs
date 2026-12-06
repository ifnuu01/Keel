use crate::config::write_string_atomic;
use crate::contracts::{
    DbEngine, KeelError, KeelResult, SaveSqlSnippetInput, SqlExecutionStatus, SqlHistoryEntry,
    SqlSnippet,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, RwLock};
use tracing::warn;
use uuid::Uuid;

pub const HISTORY_FILE_NAME: &str = "sql_history.json";
pub const SNIPPETS_FILE_NAME: &str = "sql_snippets.json";

pub const MAX_HISTORY_PER_CONNECTION: usize = 500;
pub const MAX_HISTORY_CONNECTIONS: usize = 64;
pub const MAX_HISTORY_SQL_BYTES: usize = 64 * 1024;
pub const MAX_HISTORY_ERROR_BYTES: usize = 2048;
pub const DEFAULT_HISTORY_LIST_LIMIT: usize = 200;

pub const MAX_SNIPPETS: usize = 200;
pub const MAX_SNIPPET_NAME_CHARS: usize = 100;
pub const MAX_SNIPPET_DESC_CHARS: usize = 280;
pub const MAX_SNIPPET_SQL_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedHistory {
    #[serde(default)]
    by_connection: HashMap<String, VecDeque<SqlHistoryEntry>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSnippets {
    #[serde(default)]
    items: Vec<SqlSnippet>,
}

/// Parameters for recording a completed SQL Console execution into bounded history.
pub struct RecordHistoryInput<'a> {
    pub connection_id: &'a str,
    pub db_name: Option<String>,
    pub sql: &'a str,
    pub duration_ms: u64,
    pub status: SqlExecutionStatus,
    pub row_count: Option<u64>,
    pub affected_rows: Option<u64>,
    pub error: Option<String>,
}

/// Persistent, bounded, single-writer store for SQL Console query history and saved snippets.
///
/// Raw SQL text is never emitted to `tracing` logs, and disk writes are serialized per file
/// using atomic `.tmp` + `sync_all` + `rename`.
pub struct SqlHistoryStore {
    data_dir: String,
    history: RwLock<PersistedHistory>,
    history_write_lock: Mutex<()>,
    snippets: RwLock<Vec<SqlSnippet>>,
    snippets_write_lock: Mutex<()>,
}

impl fmt::Debug for SqlHistoryStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqlHistoryStore")
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

impl SqlHistoryStore {
    /// Loads existing history and snippets from `data_dir`, safely recovering from empty or corrupt files.
    pub fn new(data_dir: &str) -> Self {
        let history = load_history_from_disk(data_dir);
        let snippets = load_snippets_from_disk(data_dir);
        Self {
            data_dir: data_dir.to_string(),
            history: RwLock::new(history),
            history_write_lock: Mutex::new(()),
            snippets: RwLock::new(snippets),
            snippets_write_lock: Mutex::new(()),
        }
    }

    /// Records a query execution for `connection_id` and persists atomically.
    pub async fn record_execution(
        &self,
        input: RecordHistoryInput<'_>,
    ) -> KeelResult<SqlHistoryEntry> {
        let conn_id = input.connection_id.trim();
        if conn_id.is_empty() {
            return Err(KeelError::new(
                "SQL_HISTORY_INVALID_CONNECTION",
                "Connection ID cannot be empty when recording query history.",
            ));
        }

        let (bounded_sql, sql_truncated) =
            truncate_utf8_bounded(input.sql.trim(), MAX_HISTORY_SQL_BYTES, "\n-- [truncated]");
        if bounded_sql.is_empty() {
            return Err(KeelError::new(
                "SQL_HISTORY_EMPTY_SQL",
                "Cannot record empty SQL in query history.",
            ));
        }

        let bounded_error = input.error.and_then(|err_msg| {
            let trimmed = err_msg.trim();
            if trimmed.is_empty() {
                None
            } else {
                let (bounded, _) =
                    truncate_utf8_bounded(trimmed, MAX_HISTORY_ERROR_BYTES, "… [truncated]");
                Some(bounded)
            }
        });

        let entry = SqlHistoryEntry {
            id: format!("qh-{}", Uuid::new_v4()),
            connection_id: conn_id.to_string(),
            db_name: normalize_optional_text(input.db_name),
            sql: bounded_sql,
            sql_truncated,
            duration_ms: input.duration_ms,
            status: input.status,
            row_count: input.row_count,
            affected_rows: input.affected_rows,
            error: bounded_error,
            executed_at_ms: now_epoch_ms(),
        };

        {
            let mut guard = self.history.write().await;
            enforce_connection_cap(&mut guard.by_connection, conn_id);
            let deque = guard
                .by_connection
                .entry(conn_id.to_string())
                .or_insert_with(VecDeque::new);
            while deque.len() >= MAX_HISTORY_PER_CONNECTION {
                let _ = deque.pop_back();
            }
            deque.push_front(entry.clone());
        }

        self.persist_history().await?;
        Ok(entry)
    }

    /// Lists history entries for `connection_id` (newest first), optionally filtered by search query.
    pub async fn list_history(
        &self,
        connection_id: &str,
        search: Option<&str>,
        limit: Option<usize>,
    ) -> Vec<SqlHistoryEntry> {
        let max_items = limit
            .unwrap_or(DEFAULT_HISTORY_LIST_LIMIT)
            .clamp(1, MAX_HISTORY_PER_CONNECTION);
        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let guard = self.history.read().await;
        let Some(entries) = guard.by_connection.get(connection_id.trim()) else {
            return Vec::new();
        };

        entries
            .iter()
            .filter(|entry| match needle.as_deref() {
                None => true,
                Some(q) => {
                    entry.sql.to_ascii_lowercase().contains(q)
                        || entry
                            .db_name
                            .as_deref()
                            .is_some_and(|db| db.to_ascii_lowercase().contains(q))
                        || entry
                            .error
                            .as_deref()
                            .is_some_and(|err| err.to_ascii_lowercase().contains(q))
                }
            })
            .take(max_items)
            .cloned()
            .collect()
    }

    /// Deletes a single history entry for `connection_id`. Returns `true` if removed.
    pub async fn delete_history_entry(
        &self,
        connection_id: &str,
        entry_id: &str,
    ) -> KeelResult<bool> {
        let removed = {
            let mut guard = self.history.write().await;
            let Some(entries) = guard.by_connection.get_mut(connection_id.trim()) else {
                return Ok(false);
            };
            let before = entries.len();
            entries.retain(|e| e.id != entry_id);
            let changed = entries.len() != before;
            if entries.is_empty() {
                guard.by_connection.remove(connection_id.trim());
            }
            changed
        };

        if removed {
            self.persist_history().await?;
        }
        Ok(removed)
    }

    /// Clears history for `connection_id` (or all connections when `None`). Returns removed entry count.
    pub async fn clear_history(&self, connection_id: Option<&str>) -> KeelResult<u64> {
        let removed_count = {
            let mut guard = self.history.write().await;
            if let Some(cid) = connection_id.map(str::trim).filter(|s| !s.is_empty()) {
                guard
                    .by_connection
                    .remove(cid)
                    .map_or(0, |d| u64::try_from(d.len()).unwrap_or(u64::MAX))
            } else {
                let total: usize = guard.by_connection.values().map(VecDeque::len).sum();
                guard.by_connection.clear();
                u64::try_from(total).unwrap_or(u64::MAX)
            }
        };

        if removed_count > 0 {
            self.persist_history().await?;
        }
        Ok(removed_count)
    }

    /// Lists saved snippets (newest updated first), optionally filtered by connection scope and search text.
    pub async fn list_snippets(
        &self,
        connection_id: Option<&str>,
        search: Option<&str>,
    ) -> Vec<SqlSnippet> {
        let conn_filter = connection_id.map(str::trim).filter(|s| !s.is_empty());
        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let guard = self.snippets.read().await;
        let mut items: Vec<SqlSnippet> = guard
            .iter()
            .filter(|snippet| {
                let conn_matches = match conn_filter {
                    None => true,
                    Some(cid) => {
                        snippet.connection_id.is_none()
                            || snippet.connection_id.as_deref() == Some(cid)
                    }
                };
                if !conn_matches {
                    return false;
                }
                match needle.as_deref() {
                    None => true,
                    Some(q) => {
                        snippet.name.to_ascii_lowercase().contains(q)
                            || snippet.sql.to_ascii_lowercase().contains(q)
                            || snippet
                                .description
                                .as_deref()
                                .is_some_and(|d| d.to_ascii_lowercase().contains(q))
                    }
                }
            })
            .cloned()
            .collect();

        items.sort_by_key(|a| std::cmp::Reverse(a.updated_at_ms));
        items
    }

    /// Creates or updates a saved SQL snippet and persists atomically.
    pub async fn save_snippet(&self, input: SaveSqlSnippetInput) -> KeelResult<SqlSnippet> {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(KeelError::new(
                "SQL_SNIPPET_INVALID_NAME",
                "Snippet name cannot be empty.",
            ));
        }
        if name.chars().count() > MAX_SNIPPET_NAME_CHARS {
            return Err(KeelError::new(
                "SQL_SNIPPET_INVALID_NAME",
                format!("Snippet name cannot exceed {MAX_SNIPPET_NAME_CHARS} characters."),
            ));
        }

        let sql = input.sql.trim().to_string();
        if sql.is_empty() {
            return Err(KeelError::new(
                "SQL_SNIPPET_EMPTY_SQL",
                "Snippet SQL cannot be empty.",
            ));
        }
        if sql.len() > MAX_SNIPPET_SQL_BYTES {
            return Err(KeelError::new(
                "SQL_SNIPPET_TOO_LARGE",
                format!("Snippet SQL exceeds maximum size of {MAX_SNIPPET_SQL_BYTES} bytes."),
            ));
        }

        let description = normalize_optional_text(input.description).map(|desc| {
            if desc.chars().count() <= MAX_SNIPPET_DESC_CHARS {
                desc
            } else {
                let mut truncated: String = desc.chars().take(MAX_SNIPPET_DESC_CHARS - 1).collect();
                truncated.push('…');
                truncated
            }
        });
        let connection_id = normalize_optional_text(input.connection_id);
        let engine: Option<DbEngine> = input.engine;
        let now = now_epoch_ms();

        let saved = {
            let mut guard = self.snippets.write().await;
            let requested_id = input.id.as_deref().map(str::trim).filter(|s| !s.is_empty());

            if let Some(existing_id) = requested_id {
                if let Some(existing) = guard.iter_mut().find(|s| s.id == existing_id) {
                    existing.name = name;
                    existing.sql = sql;
                    existing.description = description;
                    existing.connection_id = connection_id;
                    existing.engine = engine;
                    existing.updated_at_ms = now;
                    existing.clone()
                } else {
                    if guard.len() >= MAX_SNIPPETS {
                        return Err(KeelError::new(
                            "SQL_SNIPPETS_LIMIT_REACHED",
                            format!("Cannot store more than {MAX_SNIPPETS} saved snippets."),
                        ));
                    }
                    let created = SqlSnippet {
                        id: existing_id.to_string(),
                        name,
                        sql,
                        description,
                        connection_id,
                        engine,
                        created_at_ms: now,
                        updated_at_ms: now,
                    };
                    guard.push(created.clone());
                    created
                }
            } else {
                if guard.len() >= MAX_SNIPPETS {
                    return Err(KeelError::new(
                        "SQL_SNIPPETS_LIMIT_REACHED",
                        format!("Cannot store more than {MAX_SNIPPETS} saved snippets."),
                    ));
                }
                let created = SqlSnippet {
                    id: format!("snip-{}", Uuid::new_v4()),
                    name,
                    sql,
                    description,
                    connection_id,
                    engine,
                    created_at_ms: now,
                    updated_at_ms: now,
                };
                guard.push(created.clone());
                created
            }
        };

        self.persist_snippets().await?;
        Ok(saved)
    }

    /// Deletes a saved snippet by `snippet_id`. Returns `true` if removed.
    pub async fn delete_snippet(&self, snippet_id: &str) -> KeelResult<bool> {
        let trimmed_id = snippet_id.trim();
        let removed = {
            let mut guard = self.snippets.write().await;
            let before = guard.len();
            guard.retain(|s| s.id != trimmed_id);
            guard.len() != before
        };

        if removed {
            self.persist_snippets().await?;
        }
        Ok(removed)
    }

    async fn persist_history(&self) -> KeelResult<()> {
        let _write_guard = self.history_write_lock.lock().await;
        let snapshot = self.history.read().await.clone();
        let path = history_file_path(&self.data_dir);

        tokio::task::spawn_blocking(move || persist_history_sync(&path, &snapshot))
            .await
            .map_err(|err| {
                KeelError::with_detail(
                    "SQL_HISTORY_WRITE_FAILED",
                    "Query history persistence task failed.",
                    err.to_string(),
                )
            })?
    }

    async fn persist_snippets(&self) -> KeelResult<()> {
        let _write_guard = self.snippets_write_lock.lock().await;
        let snapshot = PersistedSnippets {
            items: self.snippets.read().await.clone(),
        };
        let path = snippets_file_path(&self.data_dir);

        tokio::task::spawn_blocking(move || persist_snippets_sync(&path, &snapshot))
            .await
            .map_err(|err| {
                KeelError::with_detail(
                    "SQL_SNIPPETS_WRITE_FAILED",
                    "Saved snippets persistence task failed.",
                    err.to_string(),
                )
            })?
    }
}

pub fn truncate_utf8_bounded(input: &str, max_bytes: usize, marker: &str) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    if max_bytes <= marker.len() {
        let mut end = max_bytes;
        while end > 0 && !input.is_char_boundary(end) {
            end -= 1;
        }
        return (input.get(..end).unwrap_or("").to_string(), true);
    }

    let budget = max_bytes.saturating_sub(marker.len());
    let mut end = budget;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = input.get(..end).unwrap_or("");
    (format!("{prefix}{marker}"), true)
}

fn normalize_optional_text(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn enforce_connection_cap(
    map: &mut HashMap<String, VecDeque<SqlHistoryEntry>>,
    incoming_conn: &str,
) {
    if map.contains_key(incoming_conn) || map.len() < MAX_HISTORY_CONNECTIONS {
        return;
    }
    let oldest_key = map
        .iter()
        .min_by_key(|(_, entries)| entries.front().map_or(0, |e| e.executed_at_ms))
        .map(|(k, _)| k.clone());
    if let Some(key) = oldest_key {
        map.remove(&key);
    }
}

pub(crate) fn history_file_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join(HISTORY_FILE_NAME)
}

pub(crate) fn snippets_file_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join(SNIPPETS_FILE_NAME)
}

fn persist_history_sync(path: &Path, history: &PersistedHistory) -> KeelResult<()> {
    let payload = serde_json::to_string_pretty(history).map_err(|err| {
        KeelError::with_detail(
            "SQL_HISTORY_SERIALIZE_FAILED",
            "Failed to serialize SQL query history.",
            err.to_string(),
        )
    })?;
    write_string_atomic(path, &payload, "SQL_HISTORY", "SQL query history file")
}

fn persist_snippets_sync(path: &Path, snippets: &PersistedSnippets) -> KeelResult<()> {
    let payload = serde_json::to_string_pretty(snippets).map_err(|err| {
        KeelError::with_detail(
            "SQL_SNIPPETS_SERIALIZE_FAILED",
            "Failed to serialize SQL snippets.",
            err.to_string(),
        )
    })?;
    write_string_atomic(path, &payload, "SQL_SNIPPETS", "SQL snippets file")
}

fn load_history_from_disk(data_dir: &str) -> PersistedHistory {
    let path = history_file_path(data_dir);
    if !path.exists() {
        return PersistedHistory::default();
    }

    let raw = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) => {
            warn!(error = %err, "Failed to read SQL query history file; resetting to empty");
            return PersistedHistory::default();
        }
    };

    if raw.trim().is_empty() {
        return PersistedHistory::default();
    }

    match serde_json::from_str::<PersistedHistory>(&raw) {
        Ok(mut parsed) => {
            for entries in parsed.by_connection.values_mut() {
                while entries.len() > MAX_HISTORY_PER_CONNECTION {
                    let _ = entries.pop_back();
                }
                for entry in entries.iter_mut() {
                    if entry.sql.len() > MAX_HISTORY_SQL_BYTES {
                        let (bounded, _) = truncate_utf8_bounded(
                            &entry.sql,
                            MAX_HISTORY_SQL_BYTES,
                            "\n-- [truncated]",
                        );
                        entry.sql = bounded;
                        entry.sql_truncated = true;
                    }
                }
            }
            parsed
        }
        Err(err) => {
            warn!(error = %err, "SQL query history file is corrupt; resetting cleanly");
            let empty = PersistedHistory::default();
            let _ = persist_history_sync(&path, &empty);
            empty
        }
    }
}

fn load_snippets_from_disk(data_dir: &str) -> Vec<SqlSnippet> {
    let path = snippets_file_path(data_dir);
    if !path.exists() {
        return Vec::new();
    }

    let raw = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) => {
            warn!(error = %err, "Failed to read SQL snippets file; resetting to empty");
            return Vec::new();
        }
    };

    if raw.trim().is_empty() {
        return Vec::new();
    }

    match serde_json::from_str::<PersistedSnippets>(&raw) {
        Ok(mut parsed) => {
            if parsed.items.len() > MAX_SNIPPETS {
                parsed.items.truncate(MAX_SNIPPETS);
            }
            parsed.items
        }
        Err(err) => {
            warn!(error = %err, "SQL snippets file is corrupt; resetting cleanly");
            let empty = PersistedSnippets::default();
            let _ = persist_snippets_sync(&path, &empty);
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_data_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("keel-sql-history-{label}-{}", Uuid::new_v4()))
    }

    #[test]
    fn truncates_oversized_sql_on_utf8_boundary_with_marker() {
        let base = "SELECT '🦀".repeat(8_000);
        assert!(base.len() > MAX_HISTORY_SQL_BYTES);
        let (bounded, truncated) =
            truncate_utf8_bounded(&base, MAX_HISTORY_SQL_BYTES, "\n-- [truncated]");
        assert!(truncated);
        assert!(bounded.len() <= MAX_HISTORY_SQL_BYTES);
        assert!(bounded.ends_with("\n-- [truncated]"));
    }

    #[tokio::test]
    async fn enforces_ring_buffer_limit_and_persists_across_restart(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_data_dir("ring");
        let dir_str = dir.to_string_lossy().into_owned();

        {
            let store = SqlHistoryStore::new(&dir_str);
            let total = MAX_HISTORY_PER_CONNECTION + 25;
            for idx in 0..total {
                store
                    .record_execution(RecordHistoryInput {
                        connection_id: "pg-1",
                        db_name: Some("acme".to_string()),
                        sql: &format!("SELECT {idx};"),
                        duration_ms: u64::try_from(idx).unwrap_or(0),
                        status: SqlExecutionStatus::Success,
                        row_count: Some(1),
                        affected_rows: None,
                        error: None,
                    })
                    .await?;
            }

            let listed = store
                .list_history("pg-1", None, Some(MAX_HISTORY_PER_CONNECTION))
                .await;
            assert_eq!(listed.len(), MAX_HISTORY_PER_CONNECTION);
            assert_eq!(listed[0].sql, format!("SELECT {};", total - 1));
            assert_eq!(listed[MAX_HISTORY_PER_CONNECTION - 1].sql, "SELECT 25;");
        }

        // Reload from disk to verify persistence round-trip
        let reloaded = SqlHistoryStore::new(&dir_str);
        let listed = reloaded
            .list_history("pg-1", Some("SELECT 524"), None)
            .await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].db_name.as_deref(), Some("acme"));

        let first_id = listed[0].id.clone();
        assert!(reloaded.delete_history_entry("pg-1", &first_id).await?);
        assert_eq!(
            reloaded
                .list_history("pg-1", Some("SELECT 524"), None)
                .await
                .len(),
            0
        );

        let cleared = reloaded.clear_history(Some("pg-1")).await?;
        assert_eq!(cleared, u64::try_from(MAX_HISTORY_PER_CONNECTION - 1)?);
        assert_eq!(reloaded.list_history("pg-1", None, None).await.len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn recovers_gracefully_from_corrupt_and_empty_files(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_data_dir("corrupt");
        std::fs::create_dir_all(&dir)?;
        let dir_str = dir.to_string_lossy().into_owned();

        std::fs::write(history_file_path(&dir_str), "{not valid json!!!")?;
        std::fs::write(snippets_file_path(&dir_str), "   ")?;

        let store = SqlHistoryStore::new(&dir_str);
        assert_eq!(store.list_history("pg-1", None, None).await.len(), 0);
        assert_eq!(store.list_snippets(None, None).await.len(), 0);

        // Corrupt history file was reset to valid JSON and accepts new writes
        let entry = store
            .record_execution(RecordHistoryInput {
                connection_id: "pg-1",
                db_name: None,
                sql: "SELECT 1;",
                duration_ms: 3,
                status: SqlExecutionStatus::Success,
                row_count: Some(1),
                affected_rows: None,
                error: None,
            })
            .await?;
        assert_eq!(entry.sql, "SELECT 1;");

        let reloaded = SqlHistoryStore::new(&dir_str);
        assert_eq!(reloaded.list_history("pg-1", None, None).await.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn serializes_concurrent_writes_without_data_loss(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_data_dir("concurrent");
        let dir_str = dir.to_string_lossy().into_owned();
        let store = std::sync::Arc::new(SqlHistoryStore::new(&dir_str));

        let mut handles = Vec::new();
        for tab_idx in 0..16_usize {
            let store_clone = std::sync::Arc::clone(&store);
            handles.push(tokio::spawn(async move {
                store_clone
                    .record_execution(RecordHistoryInput {
                        connection_id: "pg-concurrent",
                        db_name: Some("main".to_string()),
                        sql: &format!("SELECT {tab_idx} AS tab_query;"),
                        duration_ms: 5,
                        status: SqlExecutionStatus::Success,
                        row_count: Some(1),
                        affected_rows: None,
                        error: None,
                    })
                    .await
            }));
        }

        for h in handles {
            h.await??;
        }

        let reloaded = SqlHistoryStore::new(&dir_str);
        let items = reloaded.list_history("pg-concurrent", None, None).await;
        assert_eq!(items.len(), 16);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn snippet_crud_and_validation_work_and_persist() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = temp_data_dir("snippets");
        let dir_str = dir.to_string_lossy().into_owned();

        let store = SqlHistoryStore::new(&dir_str);

        let empty_name = store
            .save_snippet(SaveSqlSnippetInput {
                id: None,
                name: "   ".to_string(),
                sql: "SELECT 1;".to_string(),
                description: None,
                connection_id: None,
                engine: None,
            })
            .await;
        assert!(matches!(
            empty_name,
            Err(ref e) if e.code == "SQL_SNIPPET_INVALID_NAME"
        ));

        let created = store
            .save_snippet(SaveSqlSnippetInput {
                id: None,
                name: "Active Postgres queries".to_string(),
                sql: "SELECT pid, state, query FROM pg_stat_activity;".to_string(),
                description: Some("Inspect active connections".to_string()),
                connection_id: None,
                engine: Some(DbEngine::Postgres),
            })
            .await?;

        let updated = store
            .save_snippet(SaveSqlSnippetInput {
                id: Some(created.id.clone()),
                name: "Active PG Queries v2".to_string(),
                sql: "SELECT pid, usename, state FROM pg_stat_activity;".to_string(),
                description: Some("Updated description".to_string()),
                connection_id: Some("pg-1".to_string()),
                engine: Some(DbEngine::Postgres),
            })
            .await?;
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.name, "Active PG Queries v2");

        let reloaded = SqlHistoryStore::new(&dir_str);
        let found = reloaded.list_snippets(Some("pg-1"), Some("v2")).await;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].sql, updated.sql);

        assert!(reloaded.delete_snippet(&created.id).await?);
        assert_eq!(reloaded.list_snippets(None, None).await.len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
