use super::decode::{decode_mysql_row_cells, decode_pg_row_cells, decode_sqlite_row_cells};
use super::executor::{is_connection_fatal_error, resolve_pool_for_tab};
use super::sessions::normalize_optional_db;
use super::{
    clamp_timeout_secs, detect_destructive_sql, extract_sql_words_with_depth, format_preview,
    parse_meta_command, split_sql_statements, DestructiveSqlKind, DestructiveSqlWarning,
};
use crate::contracts::{DbCellValue, DbEngine, ExplainMode, KeelError, KeelResult};
use crate::databases::schema_crud::ActiveDbPool;
use crate::databases::DatabaseManager;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sqlx::{Column, Row};
use std::time::{Duration, Instant};

const MAX_EXPLAIN_ROWS: usize = 2_000;

/// Request payload for running an execution plan (`EXPLAIN` / `EXPLAIN ANALYZE`) on a SQL statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlExplainRequest {
    pub tab_id: String,
    pub connection_id: String,
    pub db_name: Option<String>,
    pub sql: String,
    #[serde(default)]
    pub mode: ExplainMode,
    #[serde(default)]
    pub confirmed_destructive: bool,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Execution plan result returned to the SQL Console.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlExplainResponse {
    pub tab_id: String,
    pub active_db: Option<String>,
    pub engine: DbEngine,
    pub mode: ExplainMode,
    pub explained_sql: String,
    pub target_statement: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbCellValue>>,
    pub plan_lines: Vec<String>,
    pub duration_ms: u64,
    pub notice: Option<String>,
    pub error: Option<String>,
    pub requires_confirmation: bool,
    pub destructive_warning: Option<DestructiveSqlWarning>,
}

/// Extracts a single target statement for `EXPLAIN`.
///
/// When multiple statements are supplied, selects the last statement and returns a clear notice.
pub fn extract_target_statement(sql: &str) -> KeelResult<(String, Option<String>)> {
    let statements = split_sql_statements(sql);
    let Some(last) = statements.last() else {
        return Err(KeelError::new(
            "EXPLAIN_EMPTY_SQL",
            "Write or select a SQL statement to explain.",
        ));
    };

    let notice = if statements.len() > 1 {
        Some(format!(
            "Multiple statements found ({}); explaining the last statement only.",
            statements.len()
        ))
    } else {
        None
    };

    if parse_meta_command(last).is_some() {
        return Err(KeelError::new(
            "EXPLAIN_UNSUPPORTED_STATEMENT",
            "Meta-commands (USE, \\c, SHOW DATABASES, \\l) cannot be explained.",
        ));
    }

    let tokens = extract_sql_words_with_depth(last);
    let first_top_level = tokens
        .iter()
        .find(|(_, depth)| *depth == 0)
        .map(|(word, _)| word.as_str());
    if first_top_level == Some("EXPLAIN") {
        return Err(KeelError::new(
            "EXPLAIN_ALREADY_EXPLAIN",
            "Statement already starts with EXPLAIN. Select the inner SQL query instead.",
        ));
    }

    Ok((last.clone(), notice))
}

/// Builds an engine-appropriate `EXPLAIN` query string for a validated single statement.
pub fn build_explain_sql(
    engine: DbEngine,
    mode: ExplainMode,
    statement: &str,
) -> KeelResult<String> {
    let clean = statement.trim().trim_end_matches(';').trim();
    if clean.is_empty() {
        return Err(KeelError::new(
            "EXPLAIN_EMPTY_SQL",
            "Write or select a SQL statement to explain.",
        ));
    }

    match (engine, mode) {
        (DbEngine::Postgres | DbEngine::Mysql | DbEngine::Mariadb, ExplainMode::Plan) => {
            Ok(format!("EXPLAIN {clean}"))
        }
        (DbEngine::Postgres | DbEngine::Mysql, ExplainMode::Analyze) => {
            Ok(format!("EXPLAIN ANALYZE {clean}"))
        }
        (DbEngine::Mariadb, ExplainMode::Analyze) => Ok(format!("ANALYZE {clean}")),
        (DbEngine::Sqlite | DbEngine::Libsql, ExplainMode::Plan) => {
            Ok(format!("EXPLAIN QUERY PLAN {clean}"))
        }
        (DbEngine::Sqlite | DbEngine::Libsql, ExplainMode::Analyze) => Err(KeelError::new(
            "EXPLAIN_ANALYZE_UNSUPPORTED",
            "SQLite does not support EXPLAIN ANALYZE; use Explain Plan (EXPLAIN QUERY PLAN) instead.",
        )),
        (DbEngine::Redis | DbEngine::Mongodb, ExplainMode::Plan | ExplainMode::Analyze) => {
            Err(KeelError::new(
                "EXPLAIN_UNSUPPORTED_ENGINE",
                "EXPLAIN is only supported for PostgreSQL, MySQL, MariaDB, SQLite, and Turso / libSQL connections.",
            ))
        }
    }
}

/// Checks whether running `EXPLAIN ANALYZE` on `statement` requires explicit confirmation.
///
/// Uses [`detect_destructive_sql`] first and also catches any other data- or schema-modifying DML/DDL
/// (`INSERT`, `UPDATE`, `DELETE`, `REPLACE`, `MERGE`, `CREATE`, `ALTER`, `CALL`, `DO`) because
/// `EXPLAIN ANALYZE` executes the underlying statement.
pub fn requires_analyze_confirmation(statement: &str) -> Option<DestructiveSqlWarning> {
    if let Some(warning) = detect_destructive_sql(statement) {
        return Some(warning);
    }

    let tokens = extract_sql_words_with_depth(statement);
    let mutating_verb = tokens.iter().map(|(word, _)| word.as_str()).find(|word| {
        matches!(
            *word,
            "INSERT"
                | "UPDATE"
                | "DELETE"
                | "REPLACE"
                | "MERGE"
                | "DROP"
                | "TRUNCATE"
                | "ALTER"
                | "CREATE"
                | "CALL"
                | "DO"
        )
    });

    let verb = mutating_verb?;
    let kind = match verb {
        "DROP" => DestructiveSqlKind::Drop,
        "TRUNCATE" => DestructiveSqlKind::Truncate,
        "DELETE" => DestructiveSqlKind::UnfilteredDelete,
        _ => DestructiveSqlKind::UnfilteredUpdate,
    };

    Some(DestructiveSqlWarning {
        kind,
        reason: format!(
            "EXPLAIN ANALYZE actually executes this {verb} statement and will modify database state."
        ),
        statement_preview: format_preview(statement),
    })
}

/// Validates and runs `EXPLAIN` (or `EXPLAIN ANALYZE`) for the active tab connection.
pub async fn explain_sql_in_tab(
    manager: &DatabaseManager,
    request: SqlExplainRequest,
) -> KeelResult<SqlExplainResponse> {
    let started = Instant::now();
    let tab_id = request.tab_id.trim().to_string();
    if tab_id.is_empty() {
        return Err(KeelError::new(
            "SQL_INVALID_TAB",
            "SQL Console tab ID cannot be empty.",
        ));
    }

    let profile = manager
        .get_profile(&request.connection_id)
        .await
        .ok_or_else(|| {
            KeelError::new(
                "DB_NOT_FOUND",
                format!(
                    "Database connection '{}' was not found.",
                    request.connection_id
                ),
            )
        })?;

    if matches!(profile.engine, DbEngine::Redis | DbEngine::Mongodb) {
        return Err(KeelError::new(
            "EXPLAIN_UNSUPPORTED_ENGINE",
            "EXPLAIN is only supported for PostgreSQL, MySQL, MariaDB, SQLite, and Turso / libSQL connections.",
        ));
    }

    let existing = manager.sql_sessions.get_session(&tab_id).await;
    let active_db = match (&existing, normalize_optional_db(request.db_name.clone())) {
        (_, Some(explicit)) => Some(explicit),
        (Some(prev), None) if prev.conn_id == request.connection_id => prev.db_name.clone(),
        _ => normalize_optional_db(Some(profile.database.clone())),
    };

    let (target_statement, notice) = extract_target_statement(&request.sql)?;
    let explained_sql = build_explain_sql(profile.engine, request.mode, &target_statement)?;
    manager
        .ensure_console_input_allowed(&request.connection_id, &explained_sql)
        .await?;

    if matches!(request.mode, ExplainMode::Analyze) && !request.confirmed_destructive {
        if let Some(warning) = requires_analyze_confirmation(&target_statement) {
            return Ok(SqlExplainResponse {
                tab_id,
                active_db,
                engine: profile.engine,
                mode: request.mode,
                explained_sql,
                target_statement,
                columns: Vec::new(),
                rows: Vec::new(),
                plan_lines: Vec::new(),
                duration_ms: elapsed_ms(started),
                notice,
                error: None,
                requires_confirmation: true,
                destructive_warning: Some(warning),
            });
        }
    }

    let pool = resolve_pool_for_tab(manager, &request.connection_id, active_db.as_deref()).await?;
    let timeout = Duration::from_secs(clamp_timeout_secs(request.timeout_secs));

    let exec_result =
        tokio::time::timeout(timeout, execute_explain_on_pool(&pool, &explained_sql)).await;

    match exec_result {
        Err(_) => Ok(SqlExplainResponse {
            tab_id,
            active_db,
            engine: profile.engine,
            mode: request.mode,
            explained_sql,
            target_statement,
            columns: Vec::new(),
            rows: Vec::new(),
            plan_lines: Vec::new(),
            duration_ms: elapsed_ms(started),
            notice,
            error: Some(format!("EXPLAIN timed out after {}s.", timeout.as_secs())),
            requires_confirmation: false,
            destructive_warning: None,
        }),
        Ok(Err(err_msg)) => Ok(SqlExplainResponse {
            tab_id,
            active_db,
            engine: profile.engine,
            mode: request.mode,
            explained_sql,
            target_statement,
            columns: Vec::new(),
            rows: Vec::new(),
            plan_lines: Vec::new(),
            duration_ms: elapsed_ms(started),
            notice,
            error: Some(err_msg),
            requires_confirmation: false,
            destructive_warning: None,
        }),
        Ok(Ok((columns, rows))) => {
            let plan_lines = format_plan_lines(&columns, &rows);
            Ok(SqlExplainResponse {
                tab_id,
                active_db,
                engine: profile.engine,
                mode: request.mode,
                explained_sql,
                target_statement,
                columns,
                rows,
                plan_lines,
                duration_ms: elapsed_ms(started),
                notice,
                error: None,
                requires_confirmation: false,
                destructive_warning: None,
            })
        }
    }
}

async fn execute_explain_on_pool(
    pool: &ActiveDbPool,
    explained_sql: &str,
) -> Result<(Vec<String>, Vec<Vec<DbCellValue>>), String> {
    match pool {
        ActiveDbPool::Postgres(pg) => {
            let mut conn = pg
                .acquire()
                .await
                .map_err(|err| format!("Failed to acquire PostgreSQL connection: {err}"))?;
            let mut stream = sqlx::query(explained_sql)
                .fetch(&mut *conn)
                .take(MAX_EXPLAIN_ROWS);
            let mut columns = Vec::new();
            let mut rows = Vec::new();
            while let Some(next_row) = stream.next().await {
                let row = next_row.map_err(|err| {
                    if is_connection_fatal_error(&err) {
                        format!("PostgreSQL connection lost during EXPLAIN: {err}")
                    } else {
                        format!("PostgreSQL EXPLAIN failed: {err}")
                    }
                })?;
                if columns.is_empty() {
                    columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                }
                rows.push(decode_pg_row_cells(&row));
            }
            Ok((columns, rows))
        }
        ActiveDbPool::Mysql(my) => {
            let mut conn = my
                .acquire()
                .await
                .map_err(|err| format!("Failed to acquire MySQL connection: {err}"))?;
            let mut stream = sqlx::query(explained_sql)
                .fetch(&mut *conn)
                .take(MAX_EXPLAIN_ROWS);
            let mut columns = Vec::new();
            let mut rows = Vec::new();
            while let Some(next_row) = stream.next().await {
                let row = next_row.map_err(|err| {
                    if is_connection_fatal_error(&err) {
                        format!("MySQL connection lost during EXPLAIN: {err}")
                    } else {
                        format!("MySQL EXPLAIN failed: {err}")
                    }
                })?;
                if columns.is_empty() {
                    columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                }
                rows.push(decode_mysql_row_cells(&row));
            }
            Ok((columns, rows))
        }
        ActiveDbPool::Sqlite(sq) => {
            let mut conn = sq
                .acquire()
                .await
                .map_err(|err| format!("Failed to acquire SQLite connection: {err}"))?;
            let mut stream = sqlx::query(explained_sql)
                .fetch(&mut *conn)
                .take(MAX_EXPLAIN_ROWS);
            let mut columns = Vec::new();
            let mut rows = Vec::new();
            while let Some(next_row) = stream.next().await {
                let row = next_row.map_err(|err| {
                    if is_connection_fatal_error(&err) {
                        format!("SQLite connection lost during EXPLAIN: {err}")
                    } else {
                        format!("SQLite EXPLAIN QUERY PLAN failed: {err}")
                    }
                })?;
                if columns.is_empty() {
                    columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                }
                rows.push(decode_sqlite_row_cells(&row));
            }
            Ok((columns, rows))
        }
        ActiveDbPool::Libsql(client) => {
            let res = client
                .execute(explained_sql, &[])
                .await
                .map_err(|err| err.detail.unwrap_or(err.message))?;
            let rows = res.rows.into_iter().take(MAX_EXPLAIN_ROWS).collect();
            Ok((res.columns, rows))
        }
        ActiveDbPool::Redis(_) => Err("EXPLAIN is not supported for Redis.".to_string()),
        ActiveDbPool::Mongodb(_) => Err("EXPLAIN is not supported for MongoDB.".to_string()),
    }
}

fn format_plan_lines(columns: &[String], rows: &[Vec<DbCellValue>]) -> Vec<String> {
    if columns.len() == 1 {
        return rows
            .iter()
            .map(|row| row.first().map_or_else(String::new, cell_display))
            .collect();
    }

    rows.iter()
        .map(|row| {
            columns
                .iter()
                .enumerate()
                .map(|(idx, col)| {
                    let val = row
                        .get(idx)
                        .map_or_else(|| "NULL".to_string(), cell_display);
                    format!("{col}: {val}")
                })
                .collect::<Vec<String>>()
                .join(" | ")
        })
        .collect()
}

fn cell_display(cell: &DbCellValue) -> String {
    match cell {
        DbCellValue::Null => "NULL".to_string(),
        DbCellValue::Bool(b) => b.to_string(),
        DbCellValue::Int(i) => i.to_string(),
        DbCellValue::Float(f) => f.to_string(),
        DbCellValue::String(s) => s.clone(),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::DbConnectionSource;
    use crate::databases::schema_crud::ActiveDbPool;
    use crate::databases::secrets::DbSecretStore;
    use crate::databases::{DatabaseManager, ManualConnectionInput};
    use crate::docker::InMemorySecretStore;
    use std::sync::Arc;
    use uuid::Uuid;

    #[test]
    fn builds_explain_sql_per_engine_and_mode() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            build_explain_sql(DbEngine::Postgres, ExplainMode::Plan, "SELECT 1;")?,
            "EXPLAIN SELECT 1"
        );
        assert_eq!(
            build_explain_sql(DbEngine::Postgres, ExplainMode::Analyze, "SELECT 1;")?,
            "EXPLAIN ANALYZE SELECT 1"
        );
        assert_eq!(
            build_explain_sql(DbEngine::Mysql, ExplainMode::Plan, "SELECT 1;")?,
            "EXPLAIN SELECT 1"
        );
        assert_eq!(
            build_explain_sql(DbEngine::Mysql, ExplainMode::Analyze, "SELECT 1;")?,
            "EXPLAIN ANALYZE SELECT 1"
        );
        assert_eq!(
            build_explain_sql(DbEngine::Mariadb, ExplainMode::Plan, "SELECT 1;")?,
            "EXPLAIN SELECT 1"
        );
        assert_eq!(
            build_explain_sql(DbEngine::Mariadb, ExplainMode::Analyze, "SELECT 1;")?,
            "ANALYZE SELECT 1"
        );
        assert_eq!(
            build_explain_sql(DbEngine::Sqlite, ExplainMode::Plan, "SELECT 1;")?,
            "EXPLAIN QUERY PLAN SELECT 1"
        );
        assert!(matches!(
            build_explain_sql(DbEngine::Sqlite, ExplainMode::Analyze, "SELECT 1;"),
            Err(ref e) if e.code == "EXPLAIN_ANALYZE_UNSUPPORTED"
        ));
        assert!(matches!(
            build_explain_sql(DbEngine::Redis, ExplainMode::Plan, "GET foo"),
            Err(ref e) if e.code == "EXPLAIN_UNSUPPORTED_ENGINE"
        ));
        Ok(())
    }

    #[test]
    fn extracts_last_statement_for_multi_statement_input() -> Result<(), Box<dyn std::error::Error>>
    {
        let (stmt, notice) = extract_target_statement("SELECT 1; SELECT * FROM users;")?;
        assert_eq!(stmt, "SELECT * FROM users");
        assert!(notice
            .as_deref()
            .is_some_and(|n| n.contains("explaining the last statement")));

        assert!(matches!(
            extract_target_statement("EXPLAIN SELECT 1;"),
            Err(ref e) if e.code == "EXPLAIN_ALREADY_EXPLAIN"
        ));
        assert!(matches!(
            extract_target_statement("USE billing;"),
            Err(ref e) if e.code == "EXPLAIN_UNSUPPORTED_STATEMENT"
        ));
        Ok(())
    }

    #[test]
    fn analyze_requires_confirmation_on_dml_and_destructive_statements() {
        assert!(requires_analyze_confirmation("SELECT * FROM users WHERE id = 1;").is_none());
        assert!(requires_analyze_confirmation("INSERT INTO users (name) VALUES ('a');").is_some());
        assert!(
            requires_analyze_confirmation("UPDATE users SET name = 'b' WHERE id = 1;").is_some()
        );
        assert!(requires_analyze_confirmation("DELETE FROM users WHERE id = 1;").is_some());
        assert!(requires_analyze_confirmation("DELETE FROM users;").is_some());
        assert!(requires_analyze_confirmation("DROP TABLE users;").is_some());
    }

    #[tokio::test]
    async fn sqlite_explain_plan_executes_and_returns_query_plan(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("keel-explain-test-{}", Uuid::new_v4()));
        let store = DbSecretStore::with_backend(Arc::new(InMemorySecretStore::default()));
        let manager = DatabaseManager::with_secret_store(dir.to_string_lossy().into_owned(), store);

        let saved = manager
            .save_manual_connection(ManualConnectionInput {
                id: None,
                name: "Explain SQLite".to_string(),
                engine: DbEngine::Sqlite,
                host: String::new(),
                port: 0,
                database: ":memory:".to_string(),
                username: String::new(),
                password: None,
                ssl_mode: crate::contracts::SslMode::Disable,
                ca_cert_path: None,
            })
            .await?;
        assert_eq!(saved.source, DbConnectionSource::Manual);
        manager.connect(&saved.id).await?;

        let pool = manager.get_pool(&saved.id).await?;
        if let ActiveDbPool::Sqlite(ref sq) = *pool {
            sqlx::query("CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT NOT NULL)")
                .execute(sq)
                .await?;
        }

        let plan_resp = explain_sql_in_tab(
            &manager,
            SqlExplainRequest {
                tab_id: "tab-1".to_string(),
                connection_id: saved.id.clone(),
                db_name: None,
                sql: "SELECT 1; SELECT id, label FROM items WHERE id = 1;".to_string(),
                mode: ExplainMode::Plan,
                confirmed_destructive: false,
                timeout_secs: None,
            },
        )
        .await?;

        assert!(plan_resp.error.is_none());
        assert!(!plan_resp.requires_confirmation);
        assert_eq!(plan_resp.engine, DbEngine::Sqlite);
        assert_eq!(plan_resp.mode, ExplainMode::Plan);
        assert!(plan_resp.explained_sql.starts_with("EXPLAIN QUERY PLAN "));
        assert!(plan_resp.notice.is_some());
        assert_ne!(plan_resp.plan_lines.len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn explain_analyze_requires_confirmation_for_dml_before_execution(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("keel-explain-dml-{}", Uuid::new_v4()));
        let store = DbSecretStore::with_backend(Arc::new(InMemorySecretStore::default()));
        let manager = DatabaseManager::with_secret_store(dir.to_string_lossy().into_owned(), store);

        let pg_profile = manager
            .save_manual_connection(ManualConnectionInput {
                id: None,
                name: "PG Profile".to_string(),
                engine: DbEngine::Postgres,
                host: "127.0.0.1".to_string(),
                port: 5432,
                database: "app".to_string(),
                username: "postgres".to_string(),
                password: None,
                ssl_mode: crate::contracts::SslMode::Disable,
                ca_cert_path: None,
            })
            .await?;

        let gate_resp = explain_sql_in_tab(
            &manager,
            SqlExplainRequest {
                tab_id: "tab-pg".to_string(),
                connection_id: pg_profile.id.clone(),
                db_name: None,
                sql: "DELETE FROM users WHERE id = 42;".to_string(),
                mode: ExplainMode::Analyze,
                confirmed_destructive: false,
                timeout_secs: None,
            },
        )
        .await?;

        assert!(gate_resp.requires_confirmation);
        assert!(gate_resp.destructive_warning.is_some());
        assert_eq!(
            gate_resp.explained_sql,
            "EXPLAIN ANALYZE DELETE FROM users WHERE id = 42"
        );
        assert_eq!(gate_resp.plan_lines.len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
