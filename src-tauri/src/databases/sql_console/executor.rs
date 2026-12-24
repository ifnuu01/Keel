use super::decode::{decode_mysql_row_cells, decode_pg_row_cells, decode_sqlite_row_cells};
use super::sessions::{
    normalize_optional_db, send_server_side_cancel, ActiveCancelHandle, CancelTarget,
    PinnedTabConnection, TabConnection,
};
use super::{
    clamp_row_limit, clamp_timeout_secs, detect_destructive_sql, extract_sql_words_with_depth,
    parse_meta_command, split_sql_statements, MetaCommand, SqlExecuteRequest, SqlExecuteResponse,
    SqlStatementResult, SqlTabSession, TxMode, DEFAULT_SQL_TIMEOUT_SECS, MAX_RESULT_SETS,
};
use crate::contracts::{DbCellValue, DbConnectionProfile, DbEngine, KeelError, KeelResult};
use crate::databases::schema_crud::{connect_pool, ActiveDbPool};
use crate::databases::DatabaseManager;
use futures_util::StreamExt;
use secrecy::ExposeSecret;
use sqlx::{Column, Row};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const META_QUERY_TIMEOUT_SECS: u64 = 5;

/// Lists databases available on the target connection.
pub async fn list_databases_for_connection(
    manager: &DatabaseManager,
    connection_id: &str,
) -> KeelResult<Vec<String>> {
    let pool = manager.get_pool(connection_id).await?;
    list_databases_on_pool(&pool).await
}

pub(super) async fn list_databases_on_pool(pool: &ActiveDbPool) -> KeelResult<Vec<String>> {
    let timeout = Duration::from_secs(META_QUERY_TIMEOUT_SECS);
    match pool {
        ActiveDbPool::Postgres(pg) => {
            let rows = tokio::time::timeout(
                timeout,
                sqlx::query(
                    "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname",
                )
                .fetch_all(pg),
            )
            .await
            .map_err(|_| {
                KeelError::new(
                    "DB_QUERY_TIMEOUT",
                    "Timed out listing PostgreSQL databases.",
                )
            })?
            .map_err(|err| {
                KeelError::with_detail(
                    "DB_QUERY_ERROR",
                    "Failed to list PostgreSQL databases.",
                    err.to_string(),
                )
            })?;

            let mut dbs = Vec::with_capacity(rows.len());
            for row in rows {
                if let Ok(name) = row.try_get::<String, _>(0) {
                    dbs.push(name);
                }
            }
            Ok(dbs)
        }
        ActiveDbPool::Mysql(my) => {
            let rows = tokio::time::timeout(timeout, sqlx::query("SHOW DATABASES").fetch_all(my))
                .await
                .map_err(|_| {
                    KeelError::new("DB_QUERY_TIMEOUT", "Timed out listing MySQL databases.")
                })?
                .map_err(|err| {
                    KeelError::with_detail(
                        "DB_QUERY_ERROR",
                        "Failed to list MySQL databases.",
                        err.to_string(),
                    )
                })?;

            let mut dbs = Vec::with_capacity(rows.len());
            for row in rows {
                if let Ok(name) = row.try_get::<String, _>(0) {
                    dbs.push(name);
                }
            }
            Ok(dbs)
        }
        ActiveDbPool::Sqlite(sq) => {
            let rows =
                tokio::time::timeout(timeout, sqlx::query("PRAGMA database_list").fetch_all(sq))
                    .await
                    .map_err(|_| {
                        KeelError::new("DB_QUERY_TIMEOUT", "Timed out listing SQLite databases.")
                    })?
                    .map_err(|err| {
                        KeelError::with_detail(
                            "DB_QUERY_ERROR",
                            "Failed to list SQLite databases.",
                            err.to_string(),
                        )
                    })?;

            let mut dbs = Vec::with_capacity(rows.len());
            for row in rows {
                if let Ok(name) = row.try_get::<String, _>("name") {
                    dbs.push(name);
                }
            }
            if dbs.is_empty() {
                dbs.push("main".to_string());
            }
            Ok(dbs)
        }
        ActiveDbPool::Libsql(client) => {
            let res = client.execute("PRAGMA database_list", &[]).await?;
            let mut dbs = Vec::with_capacity(res.rows.len());
            for row in res.into_maps() {
                if let Some(DbCellValue::String(name)) = row.get("name") {
                    if !name.trim().is_empty() {
                        dbs.push(name.clone());
                    }
                }
            }
            if dbs.is_empty() {
                dbs.push("main".to_string());
            }
            Ok(dbs)
        }
        ActiveDbPool::Mongodb(mongo) => crate::databases::mongo_ops::list_databases(mongo).await,
        ActiveDbPool::Redis(_) => Ok((0..16).map(|idx| idx.to_string()).collect()),
    }
}

pub(crate) async fn resolve_pool_for_tab(
    manager: &DatabaseManager,
    connection_id: &str,
    target_db: Option<&str>,
) -> KeelResult<Arc<ActiveDbPool>> {
    let base_profile = manager.get_profile(connection_id).await.ok_or_else(|| {
        KeelError::new(
            "DB_NOT_FOUND",
            format!("Database connection '{connection_id}' was not found."),
        )
    })?;

    let normalized_target = target_db.map(str::trim).filter(|s| !s.is_empty());

    // SQLite operates on a single file/memory pool per connection profile
    if matches!(base_profile.engine, DbEngine::Sqlite | DbEngine::Libsql) {
        return manager.get_pool(connection_id).await;
    }

    // MongoDB shares a single Client handle across all databases without reconnecting
    if base_profile.engine == DbEngine::Mongodb {
        let base_pool = manager.get_pool(connection_id).await?;
        if let Some(db) = normalized_target {
            if let ActiveDbPool::Mongodb(mongo) = base_pool.as_ref() {
                if mongo.default_database() != db {
                    return Ok(Arc::new(ActiveDbPool::Mongodb(mongo.with_database(db))));
                }
            }
        }
        return Ok(base_pool);
    }

    match normalized_target {
        None => manager.get_pool(connection_id).await,
        Some(db) if db == base_profile.database.trim() => manager.get_pool(connection_id).await,
        Some(db) => {
            if let Some(cached) = manager
                .sql_sessions
                .get_cached_pool(connection_id, db)
                .await
            {
                return Ok(cached);
            }

            let mut scoped_profile: DbConnectionProfile = base_profile;
            scoped_profile.database = db.to_string();
            manager.apply_tunnel_endpoint(connection_id, &mut scoped_profile);
            let password = manager.get_secret(connection_id).await;
            let new_pool = connect_pool(
                &scoped_profile,
                password.as_ref().map(ExposeSecret::expose_secret),
            )
            .await?;
            let arc_pool = Arc::new(new_pool);
            manager
                .sql_sessions
                .cache_pool(connection_id, db, Arc::clone(&arc_pool))
                .await;
            Ok(arc_pool)
        }
    }
}

// ============================================================================
// Core Execution Engine (Per-Tab Pinned Connection, TxMode, Row Cap, Timeout/Cancel)
// ============================================================================

/// Executes SQL inside an isolated tab session.
pub async fn execute_sql_in_tab(
    manager: &DatabaseManager,
    request: SqlExecuteRequest,
) -> KeelResult<SqlExecuteResponse> {
    let started = Instant::now();
    let row_limit = clamp_row_limit(request.row_limit);
    let timeout_secs = clamp_timeout_secs(request.timeout_secs);
    let tab_id = request.tab_id.trim().to_string();
    if tab_id.is_empty() {
        return Err(KeelError::new(
            "SQL_INVALID_TAB",
            "SQL Console tab ID cannot be empty.",
        ));
    }

    manager
        .ensure_console_input_allowed(&request.connection_id, &request.sql)
        .await?;

    let existing = manager.sql_sessions.get_session(&tab_id).await;
    let initial_db = match (&existing, normalize_optional_db(request.db_name.clone())) {
        (_, Some(explicit)) => Some(explicit),
        (Some(prev), None) if prev.conn_id == request.connection_id => prev.db_name.clone(),
        _ => manager
            .get_profile(&request.connection_id)
            .await
            .and_then(|p| normalize_optional_db(Some(p.database))),
    };

    let current_session = manager
        .sql_sessions
        .upsert_session(&tab_id, &request.connection_id, initial_db)
        .await;

    let active_pool = resolve_pool_for_tab(
        manager,
        &request.connection_id,
        current_session.db_name.as_deref(),
    )
    .await?;

    if let ActiveDbPool::Mongodb(mongo) = active_pool.as_ref() {
        let cancel_token = CancellationToken::new();
        manager
            .sql_sessions
            .register_cancel(
                &tab_id,
                ActiveCancelHandle {
                    cancel_token: cancel_token.clone(),
                    target: CancelTarget::Mongodb,
                },
            )
            .await;

        let active_db_str = current_session.db_name.as_deref().unwrap_or("");
        let mongo_fut = crate::databases::mongo_ops::execute_mongo_console(
            mongo,
            active_db_str,
            &request.sql,
            row_limit,
            request.confirmed_destructive,
        );
        let mongo_control = tokio::select! {
            biased;
            () = cancel_token.cancelled() => RunControl::Cancelled,
            timed = tokio::time::timeout(Duration::from_secs(timeout_secs), mongo_fut) => {
                match timed {
                    Ok(Ok(outcome)) => {
                        if let Some(warning) = outcome.destructive_warning {
                            manager.sql_sessions.clear_cancel(&tab_id).await;
                            return Ok(SqlExecuteResponse {
                                tab_id,
                                active_db: current_session.db_name,
                                switched_database: false,
                                columns: Vec::new(),
                                rows: Vec::new(),
                                truncated: false,
                                row_limit,
                                affected_rows: None,
                                duration_ms: elapsed_ms(started),
                                message: None,
                                error: None,
                                requires_confirmation: true,
                                destructive_warning: Some(warning),
                                results: Vec::new(),
                                results_truncated: false,
                            });
                        }
                        let mut results = Vec::new();
                        if !outcome.columns.is_empty() {
                            results.push(SqlStatementResult {
                                statement_index: 1,
                                statement_preview: preview_statement(&request.sql),
                                columns: outcome.columns.clone(),
                                rows: outcome.rows.clone(),
                                truncated: outcome.truncated,
                                affected_rows: outcome.affected_rows,
                                duration_ms: elapsed_ms(started),
                                message: outcome.message.clone(),
                            });
                        }
                        manager.sql_sessions.clear_cancel(&tab_id).await;
                        return Ok(SqlExecuteResponse {
                            tab_id,
                            active_db: current_session.db_name,
                            switched_database: false,
                            columns: outcome.columns,
                            rows: outcome.rows,
                            truncated: outcome.truncated,
                            row_limit,
                            affected_rows: outcome.affected_rows,
                            duration_ms: elapsed_ms(started),
                            message: outcome.message,
                            error: None,
                            requires_confirmation: false,
                            destructive_warning: None,
                            results,
                            results_truncated: false,
                        });
                    }
                    Ok(Err(err)) => {
                        manager.sql_sessions.clear_cancel(&tab_id).await;
                        return Ok(error_response(
                            tab_id,
                            current_session.db_name,
                            false,
                            row_limit,
                            started,
                            format_keel_error(err),
                        ));
                    }
                    Err(_) => RunControl::TimedOut,
                }
            }
        };
        manager.sql_sessions.clear_cancel(&tab_id).await;
        return match mongo_control {
            RunControl::Cancelled => Ok(error_response(
                tab_id,
                current_session.db_name,
                false,
                row_limit,
                started,
                "Query cancelled by user.".to_string(),
            )),
            RunControl::TimedOut => Ok(error_response(
                tab_id,
                current_session.db_name,
                false,
                row_limit,
                started,
                format!("Query timed out after {timeout_secs}s and was cancelled."),
            )),
            RunControl::Completed(_) => Ok(empty_response(
                tab_id,
                current_session.db_name,
                row_limit,
                started,
                None,
            )),
        };
    }

    let statements = split_sql_statements(&request.sql);
    if statements.is_empty() {
        return Ok(empty_response(
            tab_id,
            current_session.db_name,
            row_limit,
            started,
            Some("Nothing to execute.".to_string()),
        ));
    }

    if !request.confirmed_destructive {
        if let Some(warning) = detect_destructive_sql(&request.sql) {
            return Ok(SqlExecuteResponse {
                tab_id,
                active_db: current_session.db_name,
                switched_database: false,
                columns: Vec::new(),
                rows: Vec::new(),
                truncated: false,
                row_limit,
                affected_rows: None,
                duration_ms: elapsed_ms(started),
                message: None,
                error: None,
                requires_confirmation: true,
                destructive_warning: Some(warning),
                results: Vec::new(),
                results_truncated: false,
            });
        }
    }

    let cancel_token = CancellationToken::new();

    let initial_pinned = take_or_acquire_for_script(
        manager,
        &tab_id,
        &request.connection_id,
        current_session.db_name.as_deref(),
        &active_pool,
        &statements,
    )
    .await?;

    let cancel_target = build_cancel_target(&active_pool, initial_pinned.as_ref());
    manager
        .sql_sessions
        .register_cancel(
            &tab_id,
            ActiveCancelHandle {
                cancel_token: cancel_token.clone(),
                target: cancel_target.clone(),
            },
        )
        .await;

    let run_fut = run_script(ScriptContext {
        manager,
        tab_id: &tab_id,
        connection_id: &request.connection_id,
        initial_session: current_session.clone(),
        statements: &statements,
        row_limit,
        tx_mode: request.tx_mode,
        initial_pinned,
    });

    let control = tokio::select! {
        biased;
        () = cancel_token.cancelled() => RunControl::Cancelled,
        timed = tokio::time::timeout(Duration::from_secs(timeout_secs), run_fut) => {
            match timed {
                Ok(res) => RunControl::Completed(Box::new(res)),
                Err(_) => RunControl::TimedOut,
            }
        }
    };

    manager.sql_sessions.clear_cancel(&tab_id).await;

    match control {
        RunControl::Cancelled => Ok(error_response(
            tab_id,
            current_session.db_name,
            false,
            row_limit,
            started,
            "Query cancelled by user.".to_string(),
        )),
        RunControl::TimedOut => {
            send_server_side_cancel(&cancel_target).await;
            Ok(error_response(
                tab_id,
                current_session.db_name,
                false,
                row_limit,
                started,
                format!("Query timed out after {timeout_secs}s and was cancelled."),
            ))
        }
        RunControl::Completed(result) => {
            if let Some(pinned) = result.pinned_conn {
                if result.conn_healthy {
                    manager
                        .sql_sessions
                        .return_tab_connection(&tab_id, pinned)
                        .await;
                }
            }

            Ok(SqlExecuteResponse {
                tab_id,
                active_db: result.active_db,
                switched_database: result.switched_database,
                columns: result.columns,
                rows: result.rows,
                truncated: result.truncated,
                row_limit,
                affected_rows: result.affected_rows,
                duration_ms: elapsed_ms(started),
                message: result.message,
                error: result.error,
                requires_confirmation: false,
                destructive_warning: None,
                results: result.results,
                results_truncated: result.results_truncated,
            })
        }
    }
}

enum RunControl {
    Completed(Box<ScriptResult>),
    Cancelled,
    TimedOut,
}

struct ScriptContext<'a> {
    manager: &'a DatabaseManager,
    tab_id: &'a str,
    connection_id: &'a str,
    initial_session: SqlTabSession,
    statements: &'a [String],
    row_limit: u32,
    tx_mode: TxMode,
    initial_pinned: Option<PinnedTabConnection>,
}

struct ScriptResult {
    active_db: Option<String>,
    switched_database: bool,
    columns: Vec<String>,
    rows: Vec<Vec<DbCellValue>>,
    truncated: bool,
    affected_rows: Option<u64>,
    message: Option<String>,
    error: Option<String>,
    pinned_conn: Option<PinnedTabConnection>,
    conn_healthy: bool,
    results: Vec<SqlStatementResult>,
    results_truncated: bool,
}

fn preview_statement(stmt: &str) -> String {
    let collapsed: String = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let preview: String = chars.by_ref().take(120).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

fn push_statement_result(
    results: &mut Vec<SqlStatementResult>,
    results_truncated: &mut bool,
    stmt_index: usize,
    stmt: &str,
    outcome: &StatementOutcome,
    duration_ms: u64,
) {
    if outcome.columns.is_empty() {
        return;
    }
    if results.len() < MAX_RESULT_SETS {
        results.push(SqlStatementResult {
            statement_index: stmt_index,
            statement_preview: preview_statement(stmt),
            columns: outcome.columns.clone(),
            rows: outcome.rows.clone(),
            truncated: outcome.truncated,
            affected_rows: outcome.affected_rows,
            duration_ms,
            message: outcome.message.clone(),
        });
    } else {
        *results_truncated = true;
    }
}

fn script_error_result(
    active_db: Option<String>,
    switched_database: bool,
    error: String,
    pinned_conn: Option<PinnedTabConnection>,
    conn_healthy: bool,
) -> ScriptResult {
    ScriptResult {
        active_db,
        switched_database,
        columns: Vec::new(),
        rows: Vec::new(),
        truncated: false,
        affected_rows: None,
        message: None,
        error: Some(error),
        pinned_conn,
        conn_healthy,
        results: Vec::new(),
        results_truncated: false,
    }
}

async fn run_script(ctx: ScriptContext<'_>) -> ScriptResult {
    let mut current_session = ctx.initial_session;
    let mut pinned_conn = ctx.initial_pinned;
    let mut last_columns: Vec<String> = Vec::new();
    let mut last_rows: Vec<Vec<DbCellValue>> = Vec::new();
    let mut last_truncated = false;
    let mut last_affected: Option<u64> = None;
    let mut last_message: Option<String> = None;
    let mut results: Vec<SqlStatementResult> = Vec::new();
    let mut results_truncated = false;
    let mut switched_database = false;
    let mut in_managed_tx = false;

    match ctx.tx_mode {
        TxMode::Auto => {}
        TxMode::Transaction => {
            if let Some(ref mut pinned) = pinned_conn {
                if let Err(err) = execute_tx_control(&mut pinned.conn, "BEGIN").await {
                    return script_error_result(
                        current_session.db_name,
                        false,
                        format!("Failed to start transaction: {}", err.message),
                        pinned_conn,
                        !err.fatal,
                    );
                }
                in_managed_tx = true;
            }
        }
    }

    for (idx, stmt) in ctx.statements.iter().enumerate() {
        let stmt_index = idx + 1;
        let stmt_started = Instant::now();
        if let Some(meta) = parse_meta_command(stmt) {
            match meta {
                MetaCommand::UseDatabase(target_db) => {
                    if in_managed_tx {
                        if let Some(ref mut pinned) = pinned_conn {
                            let _ = execute_tx_control(&mut pinned.conn, "ROLLBACK").await;
                        }
                        return script_error_result(
                            current_session.db_name,
                            switched_database,
                            "Cannot switch database while running in Transaction mode. Transaction rolled back."
                                .to_string(),
                            pinned_conn,
                            true,
                        );
                    }

                    // Drop old pinned connection before switching database
                    pinned_conn = None;
                    if let Err(err) =
                        resolve_pool_for_tab(ctx.manager, ctx.connection_id, Some(&target_db)).await
                    {
                        return script_error_result(
                            current_session.db_name,
                            switched_database,
                            format_keel_error(err),
                            None,
                            false,
                        );
                    }

                    current_session = ctx
                        .manager
                        .sql_sessions
                        .set_tab_database(ctx.tab_id, ctx.connection_id, Some(target_db.clone()))
                        .await;
                    switched_database = true;
                    last_columns.clear();
                    last_rows.clear();
                    last_truncated = false;
                    last_affected = None;
                    last_message = Some(format!("Switched tab context to database '{target_db}'."));
                }
                MetaCommand::ListDatabases => {
                    let pool = match resolve_pool_for_tab(
                        ctx.manager,
                        ctx.connection_id,
                        current_session.db_name.as_deref(),
                    )
                    .await
                    {
                        Ok(p) => p,
                        Err(err) => {
                            return script_error_result(
                                current_session.db_name,
                                switched_database,
                                format_keel_error(err),
                                pinned_conn,
                                true,
                            );
                        }
                    };
                    match list_databases_on_pool(&pool).await {
                        Ok(dbs) => {
                            let rows: Vec<Vec<DbCellValue>> = dbs
                                .into_iter()
                                .map(|name| vec![DbCellValue::String(name)])
                                .collect();
                            let msg = Some(format!("Found {} database(s).", rows.len()));
                            let outcome = StatementOutcome {
                                columns: vec!["database".to_string()],
                                rows,
                                truncated: false,
                                affected_rows: None,
                                message: msg,
                            };
                            push_statement_result(
                                &mut results,
                                &mut results_truncated,
                                stmt_index,
                                stmt,
                                &outcome,
                                elapsed_ms(stmt_started),
                            );
                            last_columns = outcome.columns;
                            last_rows = outcome.rows;
                            last_truncated = outcome.truncated;
                            last_affected = outcome.affected_rows;
                            last_message = outcome.message;
                        }
                        Err(err) => {
                            return script_error_result(
                                current_session.db_name,
                                switched_database,
                                format_keel_error(err),
                                pinned_conn,
                                true,
                            );
                        }
                    }
                }
            }
            continue;
        }

        // Ensure we have a pinned SQL connection (or execute via Redis client)
        let pool = match resolve_pool_for_tab(
            ctx.manager,
            ctx.connection_id,
            current_session.db_name.as_deref(),
        )
        .await
        {
            Ok(p) => p,
            Err(err) => {
                return script_error_result(
                    current_session.db_name,
                    switched_database,
                    format_keel_error(err),
                    pinned_conn,
                    false,
                );
            }
        };

        if let ActiveDbPool::Redis(client) = pool.as_ref() {
            match execute_redis_command(client, stmt, ctx.row_limit).await {
                Ok(outcome) => {
                    push_statement_result(
                        &mut results,
                        &mut results_truncated,
                        stmt_index,
                        stmt,
                        &outcome,
                        elapsed_ms(stmt_started),
                    );
                    last_columns = outcome.columns;
                    last_rows = outcome.rows;
                    last_truncated = outcome.truncated;
                    last_affected = outcome.affected_rows;
                    last_message = outcome.message;
                }
                Err(err) => {
                    return script_error_result(
                        current_session.db_name,
                        switched_database,
                        format_keel_error(err),
                        None,
                        false,
                    );
                }
            }
            continue;
        }

        if pinned_conn.is_none() {
            match acquire_fresh_tab_connection(
                ctx.connection_id,
                current_session.db_name.clone(),
                &pool,
            )
            .await
            {
                Ok(Some(conn)) => pinned_conn = Some(conn),
                Ok(None) => {}
                Err(err) => {
                    return script_error_result(
                        current_session.db_name,
                        switched_database,
                        format_keel_error(err),
                        None,
                        false,
                    );
                }
            }
        }

        let Some(ref mut pinned) = pinned_conn else {
            continue;
        };

        match execute_statement_on_conn(&mut pinned.conn, stmt, ctx.row_limit).await {
            Ok(outcome) => {
                push_statement_result(
                    &mut results,
                    &mut results_truncated,
                    stmt_index,
                    stmt,
                    &outcome,
                    elapsed_ms(stmt_started),
                );
                last_columns = outcome.columns;
                last_rows = outcome.rows;
                last_truncated = outcome.truncated;
                last_affected = outcome.affected_rows;
                last_message = outcome.message;
            }
            Err(err) => {
                let mut error_text = err.message;
                if in_managed_tx && !err.fatal {
                    let _ = execute_tx_control(&mut pinned.conn, "ROLLBACK").await;
                    error_text = format!("{error_text} (transaction rolled back)");
                }
                return script_error_result(
                    current_session.db_name,
                    switched_database,
                    error_text,
                    pinned_conn,
                    !err.fatal,
                );
            }
        }
    }

    if in_managed_tx {
        if let Some(ref mut pinned) = pinned_conn {
            if let Err(err) = execute_tx_control(&mut pinned.conn, "COMMIT").await {
                return script_error_result(
                    current_session.db_name,
                    switched_database,
                    format!("Failed to commit transaction: {}", err.message),
                    pinned_conn,
                    !err.fatal,
                );
            }
        }
    }

    ScriptResult {
        active_db: current_session.db_name,
        switched_database,
        columns: last_columns,
        rows: last_rows,
        truncated: last_truncated,
        affected_rows: last_affected,
        message: last_message,
        error: None,
        pinned_conn,
        conn_healthy: true,
        results,
        results_truncated,
    }
}

struct StatementOutcome {
    columns: Vec<String>,
    rows: Vec<Vec<DbCellValue>>,
    truncated: bool,
    affected_rows: Option<u64>,
    message: Option<String>,
}

struct ExecError {
    message: String,
    fatal: bool,
}

pub(super) fn is_connection_fatal_error(err: &sqlx::Error) -> bool {
    matches!(
        err,
        sqlx::Error::Io(_)
            | sqlx::Error::Protocol(_)
            | sqlx::Error::PoolClosed
            | sqlx::Error::PoolTimedOut
            | sqlx::Error::WorkerCrashed
            | sqlx::Error::Tls(_)
    )
}

async fn execute_tx_control(conn: &mut TabConnection, sql: &str) -> Result<(), ExecError> {
    let timeout = Duration::from_secs(META_QUERY_TIMEOUT_SECS);
    let timed = match conn {
        TabConnection::Postgres { conn, .. } => {
            tokio::time::timeout(timeout, async {
                sqlx::query(sql).execute(&mut **conn).await.map(|_| ())
            })
            .await
        }
        TabConnection::Mysql { conn, .. } => {
            tokio::time::timeout(timeout, async {
                // BEGIN cannot be prepared on MySQL.
                sqlx::Executor::execute(&mut **conn, sql).await.map(|_| ())
            })
            .await
        }
        TabConnection::Sqlite { conn } => {
            tokio::time::timeout(timeout, async {
                sqlx::query(sql).execute(&mut **conn).await.map(|_| ())
            })
            .await
        }
        TabConnection::Libsql { .. } => {
            // Stateless HTTP /v2/pipeline executes individual statements autocommit.
            return Ok(());
        }
    };
    match timed {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(ExecError {
            fatal: is_connection_fatal_error(&err),
            message: err.to_string(),
        }),
        Err(_) => Err(ExecError {
            fatal: true,
            message: format!("Transaction control statement '{sql}' timed out."),
        }),
    }
}

pub(super) fn statement_returns_rows(stmt: &str) -> bool {
    let tokens = extract_sql_words_with_depth(stmt);
    let top_level: Vec<&str> = tokens
        .iter()
        .filter(|(_, d)| *d == 0)
        .map(|(w, _)| w.as_str())
        .collect();

    let Some(first) = top_level.first().copied() else {
        return false;
    };

    if matches!(
        first,
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "PRAGMA" | "VALUES" | "TABLE"
    ) {
        return true;
    }

    if first == "WITH" {
        return top_level
            .iter()
            .any(|w| *w == "SELECT" || *w == "RETURNING");
    }

    top_level.contains(&"RETURNING")
}

async fn execute_statement_on_conn(
    conn: &mut TabConnection,
    stmt: &str,
    row_limit: u32,
) -> Result<StatementOutcome, ExecError> {
    let returns_rows = statement_returns_rows(stmt);
    let cap = usize::try_from(row_limit).unwrap_or(1000);
    let take_limit = cap.saturating_add(1);

    match conn {
        TabConnection::Postgres { conn, .. } => {
            if returns_rows {
                let mut stream = sqlx::query(stmt).fetch(&mut **conn).take(take_limit);
                let mut columns: Vec<String> = Vec::new();
                let mut rows: Vec<Vec<DbCellValue>> = Vec::new();
                let mut truncated = false;

                while let Some(next_row) = stream.next().await {
                    let row = next_row.map_err(|err| ExecError {
                        fatal: is_connection_fatal_error(&err),
                        message: format!("PostgreSQL query failed: {err}"),
                    })?;
                    if rows.len() >= cap {
                        truncated = true;
                        break;
                    }
                    if columns.is_empty() {
                        columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    rows.push(decode_pg_row_cells(&row));
                }
                drop(stream);
                Ok(rows_outcome(columns, rows, truncated, row_limit))
            } else {
                let done = sqlx::query(stmt)
                    .execute(&mut **conn)
                    .await
                    .map_err(|err| ExecError {
                        fatal: is_connection_fatal_error(&err),
                        message: format!("PostgreSQL execution failed: {err}"),
                    })?;
                Ok(affected_outcome(done.rows_affected()))
            }
        }
        TabConnection::Mysql { conn, .. } => {
            if returns_rows {
                let mut stream = sqlx::query(stmt).fetch(&mut **conn).take(take_limit);
                let mut columns: Vec<String> = Vec::new();
                let mut rows: Vec<Vec<DbCellValue>> = Vec::new();
                let mut truncated = false;

                while let Some(next_row) = stream.next().await {
                    let row = next_row.map_err(|err| ExecError {
                        fatal: is_connection_fatal_error(&err),
                        message: format!("MySQL query failed: {err}"),
                    })?;
                    if rows.len() >= cap {
                        truncated = true;
                        break;
                    }
                    if columns.is_empty() {
                        columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    rows.push(decode_mysql_row_cells(&row));
                }
                drop(stream);
                Ok(rows_outcome(columns, rows, truncated, row_limit))
            } else {
                // Text protocol: BEGIN, LOCK TABLES, CREATE TRIGGER and others cannot be prepared.
                let done = sqlx::Executor::execute(&mut **conn, stmt)
                    .await
                    .map_err(|err| ExecError {
                        fatal: is_connection_fatal_error(&err),
                        message: format!("MySQL execution failed: {err}"),
                    })?;
                Ok(affected_outcome(done.rows_affected()))
            }
        }
        TabConnection::Sqlite { conn } => {
            if returns_rows {
                let mut stream = sqlx::query(stmt).fetch(&mut **conn).take(take_limit);
                let mut columns: Vec<String> = Vec::new();
                let mut rows: Vec<Vec<DbCellValue>> = Vec::new();
                let mut truncated = false;

                while let Some(next_row) = stream.next().await {
                    let row = next_row.map_err(|err| ExecError {
                        fatal: is_connection_fatal_error(&err),
                        message: format!("SQLite query failed: {err}"),
                    })?;
                    if rows.len() >= cap {
                        truncated = true;
                        break;
                    }
                    if columns.is_empty() {
                        columns = row.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    rows.push(decode_sqlite_row_cells(&row));
                }
                drop(stream);
                Ok(rows_outcome(columns, rows, truncated, row_limit))
            } else {
                let done = sqlx::query(stmt)
                    .execute(&mut **conn)
                    .await
                    .map_err(|err| ExecError {
                        fatal: is_connection_fatal_error(&err),
                        message: format!("SQLite execution failed: {err}"),
                    })?;
                Ok(affected_outcome(done.rows_affected()))
            }
        }
        TabConnection::Libsql { client } => {
            let res = client.execute(stmt, &[]).await.map_err(|err| ExecError {
                fatal: err.code == "DB_CONNECT_FAILED" || err.code == "DB_QUERY_TIMEOUT",
                message: err.detail.unwrap_or(err.message),
            })?;
            if returns_rows || !res.columns.is_empty() {
                let truncated = res.rows.len() > cap;
                let mut rows = res.rows;
                if truncated {
                    rows.truncate(cap);
                }
                Ok(rows_outcome(res.columns, rows, truncated, row_limit))
            } else {
                Ok(affected_outcome(res.affected_row_count))
            }
        }
    }
}

fn rows_outcome(
    columns: Vec<String>,
    rows: Vec<Vec<DbCellValue>>,
    truncated: bool,
    row_limit: u32,
) -> StatementOutcome {
    let count = rows.len();
    let message = if truncated {
        format!("Showing first {count} row(s) (truncated at {row_limit} row limit).")
    } else {
        format!("{count} row(s) returned.")
    };
    StatementOutcome {
        columns,
        rows,
        truncated,
        affected_rows: None,
        message: Some(message),
    }
}

fn affected_outcome(affected: u64) -> StatementOutcome {
    StatementOutcome {
        columns: Vec::new(),
        rows: Vec::new(),
        truncated: false,
        affected_rows: Some(affected),
        message: Some(format!("Command completed ({affected} row(s) affected).")),
    }
}

async fn take_or_acquire_for_script(
    manager: &DatabaseManager,
    tab_id: &str,
    conn_id: &str,
    db_name: Option<&str>,
    pool: &ActiveDbPool,
    statements: &[String],
) -> KeelResult<Option<PinnedTabConnection>> {
    let has_sql = statements.iter().any(|s| parse_meta_command(s).is_none());
    if !has_sql || matches!(pool, ActiveDbPool::Redis(_)) {
        return Ok(None);
    }

    if let Some(pinned) = manager.sql_sessions.take_tab_connection(tab_id).await {
        if pinned.conn_id == conn_id && pinned.db_name.as_deref() == db_name {
            return Ok(Some(pinned));
        }
        drop(pinned);
    }

    acquire_fresh_tab_connection(conn_id, db_name.map(str::to_string), pool).await
}

async fn acquire_fresh_tab_connection(
    conn_id: &str,
    db_name: Option<String>,
    pool: &ActiveDbPool,
) -> KeelResult<Option<PinnedTabConnection>> {
    let meta_timeout = Duration::from_secs(META_QUERY_TIMEOUT_SECS);
    let acquire_timeout = Duration::from_secs(META_QUERY_TIMEOUT_SECS * 2);
    match pool {
        ActiveDbPool::Postgres(pg) => {
            let mut conn = tokio::time::timeout(acquire_timeout, pg.acquire())
                .await
                .map_err(|_| {
                    KeelError::new(
                        "DB_CONNECT_TIMEOUT",
                        "Timed out acquiring PostgreSQL connection for SQL tab.",
                    )
                })?
                .map_err(|err| {
                    KeelError::with_detail(
                        "DB_CONNECT_FAILED",
                        "Failed to acquire PostgreSQL connection for SQL tab.",
                        err.to_string(),
                    )
                })?;
            let backend_pid = tokio::time::timeout(
                meta_timeout,
                sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut *conn),
            )
            .await
            .ok()
            .and_then(Result::ok);
            // Whatever the tab leaves behind (open transaction, locks, SET values, temp tables)
            // ends with the connection instead of leaking into the next pool user.
            conn.close_on_drop();

            Ok(Some(PinnedTabConnection {
                conn_id: conn_id.to_string(),
                db_name,
                conn: TabConnection::Postgres { conn, backend_pid },
            }))
        }
        ActiveDbPool::Mysql(my) => {
            let mut conn = tokio::time::timeout(acquire_timeout, my.acquire())
                .await
                .map_err(|_| {
                    KeelError::new(
                        "DB_CONNECT_TIMEOUT",
                        "Timed out acquiring MySQL connection for SQL tab.",
                    )
                })?
                .map_err(|err| {
                    KeelError::with_detail(
                        "DB_CONNECT_FAILED",
                        "Failed to acquire MySQL connection for SQL tab.",
                        err.to_string(),
                    )
                })?;
            let connection_id = tokio::time::timeout(
                meta_timeout,
                sqlx::query_scalar::<_, u64>("SELECT CONNECTION_ID()").fetch_one(&mut *conn),
            )
            .await
            .ok()
            .and_then(Result::ok);
            conn.close_on_drop();

            Ok(Some(PinnedTabConnection {
                conn_id: conn_id.to_string(),
                db_name,
                conn: TabConnection::Mysql {
                    conn,
                    connection_id,
                },
            }))
        }
        ActiveDbPool::Sqlite(sq) => {
            let mut conn = tokio::time::timeout(acquire_timeout, sq.acquire())
                .await
                .map_err(|_| {
                    KeelError::new(
                        "DB_CONNECT_TIMEOUT",
                        "Timed out acquiring SQLite connection for SQL tab.",
                    )
                })?
                .map_err(|err| {
                    KeelError::with_detail(
                        "DB_CONNECT_FAILED",
                        "Failed to acquire SQLite connection for SQL tab.",
                        err.to_string(),
                    )
                })?;
            // An in-memory database lives and dies with its connection.
            if !is_in_memory_sqlite(sq) {
                conn.close_on_drop();
            }
            Ok(Some(PinnedTabConnection {
                conn_id: conn_id.to_string(),
                db_name,
                conn: TabConnection::Sqlite { conn },
            }))
        }
        ActiveDbPool::Libsql(client) => Ok(Some(PinnedTabConnection {
            conn_id: conn_id.to_string(),
            db_name,
            conn: TabConnection::Libsql {
                client: client.clone(),
            },
        })),
        ActiveDbPool::Redis(_) | ActiveDbPool::Mongodb(_) => Ok(None),
    }
}

fn is_in_memory_sqlite(pool: &sqlx::SqlitePool) -> bool {
    let options = pool.connect_options();
    let name = options.get_filename().to_string_lossy();
    name.is_empty() || name.contains(":memory:") || name.contains("sqlx-in-memory")
}

pub(super) fn build_cancel_target(
    pool: &ActiveDbPool,
    pinned: Option<&PinnedTabConnection>,
) -> CancelTarget {
    match pool {
        ActiveDbPool::Postgres(pg) => {
            let backend_pid = match pinned {
                Some(PinnedTabConnection {
                    conn: TabConnection::Postgres { backend_pid, .. },
                    ..
                }) => *backend_pid,
                _ => None,
            };
            CancelTarget::Postgres {
                pool: pg.clone(),
                backend_pid,
            }
        }
        ActiveDbPool::Mysql(my) => {
            let connection_id = match pinned {
                Some(PinnedTabConnection {
                    conn: TabConnection::Mysql { connection_id, .. },
                    ..
                }) => *connection_id,
                _ => None,
            };
            CancelTarget::Mysql {
                pool: my.clone(),
                connection_id,
            }
        }
        ActiveDbPool::Sqlite(_) => CancelTarget::Sqlite,
        ActiveDbPool::Libsql(_) => CancelTarget::Libsql,
        ActiveDbPool::Mongodb(_) => CancelTarget::Mongodb,
        ActiveDbPool::Redis(_) => CancelTarget::Redis,
    }
}

/// Splits a Redis command string into arguments while respecting single/double quotes and escapes.
pub(crate) fn parse_redis_command_args(input: &str) -> KeelResult<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' {
                let Some(next) = chars.next() else {
                    return Err(KeelError::new(
                        "SQL_SYNTAX_ERROR",
                        "Unterminated escape sequence in Redis command.",
                    ));
                };
                match next {
                    'n' if q == '"' => current.push('\n'),
                    'r' if q == '"' => current.push('\r'),
                    't' if q == '"' => current.push('\t'),
                    other => current.push(other),
                }
            } else if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }

        if ch.is_whitespace() {
            if in_token {
                args.push(std::mem::take(&mut current));
                in_token = false;
            }
        } else if ch == '"' || ch == '\'' {
            in_token = true;
            quote = Some(ch);
        } else if ch == '\\' {
            in_token = true;
            if let Some(next) = chars.next() {
                current.push(next);
            } else {
                return Err(KeelError::new(
                    "SQL_SYNTAX_ERROR",
                    "Trailing backslash in Redis command.",
                ));
            }
        } else {
            in_token = true;
            current.push(ch);
        }
    }

    if quote.is_some() {
        return Err(KeelError::new(
            "SQL_SYNTAX_ERROR",
            "Unterminated quote in Redis command.",
        ));
    }

    if in_token {
        args.push(current);
    }

    Ok(args)
}

async fn execute_redis_command(
    client: &redis::Client,
    stmt: &str,
    row_limit: u32,
) -> KeelResult<StatementOutcome> {
    let parts = parse_redis_command_args(stmt)?;
    let Some(cmd_name) = parts.first() else {
        return Ok(StatementOutcome {
            columns: Vec::new(),
            rows: Vec::new(),
            truncated: false,
            affected_rows: None,
            message: Some("Empty Redis command.".to_string()),
        });
    };

    let mut conn = tokio::time::timeout(
        Duration::from_secs(META_QUERY_TIMEOUT_SECS),
        client.get_multiplexed_async_connection(),
    )
    .await
    .map_err(|_| KeelError::new("DB_CONNECT_TIMEOUT", "Timed out connecting to Redis."))?
    .map_err(|err| {
        KeelError::with_detail(
            "DB_CONNECT_FAILED",
            "Failed to reach Redis.",
            err.to_string(),
        )
    })?;

    let mut cmd = redis::cmd(&cmd_name.to_ascii_uppercase());
    for arg in parts.iter().skip(1) {
        cmd.arg(arg.as_str());
    }

    let value: redis::Value = tokio::time::timeout(
        Duration::from_secs(DEFAULT_SQL_TIMEOUT_SECS),
        cmd.query_async(&mut conn),
    )
    .await
    .map_err(|_| KeelError::new("DB_QUERY_TIMEOUT", "Redis command timed out."))?
    .map_err(|err| {
        KeelError::with_detail("SQL_EXEC_ERROR", "Redis command failed", err.to_string())
    })?;

    let mut rows = redis_value_to_rows(value);
    let cap = usize::try_from(row_limit).unwrap_or(1000);
    let truncated = rows.len() > cap;
    if truncated {
        rows.truncate(cap);
    }
    let count = rows.len();
    Ok(StatementOutcome {
        columns: vec!["result".to_string()],
        rows,
        truncated,
        affected_rows: None,
        message: Some(if truncated {
            format!("Redis command OK (showing first {count} item(s), truncated).")
        } else {
            format!("Redis command OK ({count} item(s)).")
        }),
    })
}

fn redis_value_to_rows(value: redis::Value) -> Vec<Vec<DbCellValue>> {
    match value {
        redis::Value::Nil => vec![vec![DbCellValue::Null]],
        redis::Value::Int(i) => vec![vec![DbCellValue::Int(i)]],
        redis::Value::BulkString(bytes) => {
            vec![vec![DbCellValue::String(
                String::from_utf8_lossy(&bytes).into_owned(),
            )]]
        }
        redis::Value::SimpleString(s) => vec![vec![DbCellValue::String(s)]],
        redis::Value::Okay => vec![vec![DbCellValue::String("OK".to_string())]],
        redis::Value::Array(items) => items.into_iter().flat_map(redis_value_to_rows).collect(),
        other => vec![vec![DbCellValue::String(format!("{other:?}"))]],
    }
}

fn format_keel_error(err: KeelError) -> String {
    match err.detail {
        Some(detail) if !detail.is_empty() => format!("{}: {}", err.message, detail),
        _ => err.message,
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn empty_response(
    tab_id: String,
    active_db: Option<String>,
    row_limit: u32,
    started: Instant,
    message: Option<String>,
) -> SqlExecuteResponse {
    SqlExecuteResponse {
        tab_id,
        active_db,
        switched_database: false,
        columns: Vec::new(),
        rows: Vec::new(),
        truncated: false,
        row_limit,
        affected_rows: None,
        duration_ms: elapsed_ms(started),
        message,
        error: None,
        requires_confirmation: false,
        destructive_warning: None,
        results: Vec::new(),
        results_truncated: false,
    }
}

fn error_response(
    tab_id: String,
    active_db: Option<String>,
    switched_database: bool,
    row_limit: u32,
    started: Instant,
    error: String,
) -> SqlExecuteResponse {
    SqlExecuteResponse {
        tab_id,
        active_db,
        switched_database,
        columns: Vec::new(),
        rows: Vec::new(),
        truncated: false,
        row_limit,
        affected_rows: None,
        duration_ms: elapsed_ms(started),
        message: None,
        error: Some(error),
        requires_confirmation: false,
        destructive_warning: None,
        results: Vec::new(),
        results_truncated: false,
    }
}

#[cfg(test)]
mod redis_arg_tests {
    use super::parse_redis_command_args;

    #[test]
    fn parses_quoted_redis_arguments_and_rejects_unterminated_quotes() {
        assert_eq!(
            parse_redis_command_args(r#"SET greeting "hello world""#).expect("double quotes"),
            vec!["SET", "greeting", "hello world"]
        );
        assert_eq!(
            parse_redis_command_args("SET note 'multi   space value'").expect("single quotes"),
            vec!["SET", "note", "multi   space value"]
        );
        assert_eq!(
            parse_redis_command_args(r#"SET empty """#).expect("empty quoted arg"),
            vec!["SET", "empty", ""]
        );
        assert_eq!(
            parse_redis_command_args(r#"SET esc "say \"hi\" \\ ok""#).expect("escaped quotes"),
            vec!["SET", "esc", "say \"hi\" \\ ok"]
        );
        assert_eq!(
            parse_redis_command_args("   ").expect("whitespace only"),
            Vec::<String>::new()
        );
        assert!(parse_redis_command_args(r#"SET bad "unclosed"#).is_err());
        assert!(parse_redis_command_args("SET bad 'unclosed").is_err());
    }
}
