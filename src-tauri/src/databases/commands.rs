use crate::contracts::{
    CreateDatabaseRequest, CreateTableRequest, DbColumnDef, DbHealthStatus, DbRowPage,
    DbSchemaTable, DbTableStructure, DdlExecutionResult, DropDatabaseRequest, DropDatabaseResult,
    DropTableRequest, KeelResult, RedisScanPage, RedisScanRequest, SaveSqlSnippetInput,
    SqlExecutionStatus, SqlHistoryEntry, SqlSnippet, TruncateTableRequest,
};
use crate::databases::import::{
    import_csv_file, import_sql_file, preview_csv_file, CsvImportRequest, CsvPreview,
    ImportProgress, ImportResultSummary, SqlImportRequest,
};
use crate::databases::schema_crud::{
    delete_row, delete_rows_bulk, execute_create_database, execute_create_table,
    execute_drop_database, execute_drop_table, execute_truncate_table, export_table_csv,
    get_table_structure, insert_row, inspect_table_structure, list_tables, query_rows,
    scan_redis_keys, update_row, ActiveDbPool, DbCsvExportResult, DbRowQueryRequest,
};
use crate::databases::sql_console::{
    execute_sql_in_tab, explain_sql_in_tab, list_databases_for_connection, run_sql_script_in_tab,
    RecordHistoryInput, ScriptProgress, ScriptRunRequest, ScriptRunSummary, SqlExecuteRequest,
    SqlExecuteResponse, SqlExplainRequest, SqlExplainResponse, SqlTabSession,
};
use crate::databases::{
    DbBulkDeleteRowsRequest, DbConnectionProfile, DbDeleteRowRequest, DbExportCsvRequest,
    DbInsertRowRequest, DbUpdateRowRequest, ManualConnectionInput, PoolHealthOutcome,
};
use crate::state::AppState;
use std::path::Path;
use std::sync::Arc;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, State};

pub const DB_CONNECTION_EVENT: &str = "db:connection-event";

async fn resolve_healthy_pool(
    app: &AppHandle,
    state: &AppState,
    connection_id: &str,
) -> KeelResult<Arc<ActiveDbPool>> {
    let client = state.get_docker_client().await.ok();
    let (pool, outcome) = state
        .databases
        .get_pool_with_status(connection_id, client.as_ref())
        .await?;
    if outcome == PoolHealthOutcome::Reconnected {
        let _ = app.emit(
            DB_CONNECTION_EVENT,
            DbHealthStatus {
                connection_id: connection_id.to_string(),
                healthy: true,
                reconnected: true,
                code: "DB_RECONNECTED".to_string(),
                message: "Database connection was restored automatically.".to_string(),
            },
        );
    }
    Ok(pool)
}

async fn resolve_writable_pool(
    app: &AppHandle,
    state: &AppState,
    connection_id: &str,
    action: &str,
) -> KeelResult<Arc<ActiveDbPool>> {
    state
        .databases
        .ensure_writable(connection_id, action)
        .await?;
    resolve_healthy_pool(app, state, connection_id).await
}

#[tauri::command]
pub async fn db_set_read_only(
    state: State<'_, AppState>,
    connection_id: String,
    read_only: bool,
) -> KeelResult<DbConnectionProfile> {
    let client = state.get_docker_client().await.ok();
    state
        .databases
        .set_read_only(&connection_id, read_only, client.as_ref())
        .await
}

#[tauri::command]
pub async fn db_list_connections(
    state: State<'_, AppState>,
) -> KeelResult<Vec<DbConnectionProfile>> {
    let client = state.get_docker_client().await.ok();
    state.databases.list_connections(client.as_ref()).await
}

#[tauri::command]
pub async fn db_save_manual_connection(
    state: State<'_, AppState>,
    input: ManualConnectionInput,
) -> KeelResult<DbConnectionProfile> {
    state.databases.save_manual_connection(input).await
}

#[tauri::command]
pub async fn db_delete_manual_connection(
    state: State<'_, AppState>,
    connection_id: String,
) -> KeelResult<()> {
    state
        .databases
        .delete_manual_connection(&connection_id)
        .await
}

#[tauri::command]
pub async fn db_connect(
    state: State<'_, AppState>,
    connection_id: String,
) -> KeelResult<DbConnectionProfile> {
    let client = state.get_docker_client().await.ok();
    state
        .databases
        .connect_with_client(&connection_id, client.as_ref())
        .await
}

#[tauri::command]
pub async fn db_disconnect(state: State<'_, AppState>, connection_id: String) -> KeelResult<()> {
    state.databases.disconnect(&connection_id).await
}

#[tauri::command]
pub async fn db_switch_database(
    state: State<'_, AppState>,
    connection_id: String,
    database: String,
) -> KeelResult<DbConnectionProfile> {
    state
        .databases
        .switch_database(&connection_id, &database)
        .await
}

#[tauri::command]
pub async fn db_start_container_and_connect(
    state: State<'_, AppState>,
    connection_id: String,
) -> KeelResult<DbConnectionProfile> {
    let client = state.get_docker_client().await?;
    state
        .databases
        .start_container_and_connect(&connection_id, &client)
        .await
}

#[tauri::command]
pub async fn db_check_health(
    app: AppHandle,
    state: State<'_, AppState>,
    connection_id: String,
) -> KeelResult<DbHealthStatus> {
    let client = state.get_docker_client().await.ok();
    let status = state
        .databases
        .check_health(&connection_id, client.as_ref())
        .await?;
    if status.reconnected {
        let _ = app.emit(DB_CONNECTION_EVENT, &status);
    }
    Ok(status)
}

#[tauri::command]
pub async fn db_list_tables(
    app: AppHandle,
    state: State<'_, AppState>,
    connection_id: String,
) -> KeelResult<Vec<DbSchemaTable>> {
    let pool = resolve_healthy_pool(&app, &state, &connection_id).await?;
    list_tables(&pool).await
}

#[tauri::command]
pub async fn db_get_table_structure(
    app: AppHandle,
    state: State<'_, AppState>,
    connection_id: String,
    schema: String,
    table: String,
) -> KeelResult<Vec<DbColumnDef>> {
    let pool = resolve_healthy_pool(&app, &state, &connection_id).await?;
    get_table_structure(&pool, &schema, &table).await
}

#[tauri::command]
pub async fn db_inspect_table_structure(
    state: State<'_, AppState>,
    connection_id: String,
    schema: String,
    table: String,
) -> KeelResult<DbTableStructure> {
    let pool = state.databases.get_pool(&connection_id).await?;
    inspect_table_structure(&pool, &schema, &table).await
}

#[tauri::command]
pub async fn db_scan_redis_keys(
    state: State<'_, AppState>,
    connection_id: String,
    request: RedisScanRequest,
) -> KeelResult<RedisScanPage> {
    let pool = state.databases.get_pool(&connection_id).await?;
    scan_redis_keys(&pool, &request).await
}

#[tauri::command]
pub async fn db_query_rows(
    app: AppHandle,
    state: State<'_, AppState>,
    connection_id: String,
    request: DbRowQueryRequest,
) -> KeelResult<DbRowPage> {
    let pool = resolve_healthy_pool(&app, &state, &connection_id).await?;
    query_rows(&pool, &request).await
}

#[tauri::command]
pub async fn db_insert_row(
    app: AppHandle,
    state: State<'_, AppState>,
    request: DbInsertRowRequest,
) -> KeelResult<u64> {
    let pool = resolve_writable_pool(&app, &state, &request.connection_id, "insert row").await?;
    insert_row(&pool, &request.schema, &request.table, &request.values).await
}

#[tauri::command]
pub async fn db_update_row(
    app: AppHandle,
    state: State<'_, AppState>,
    request: DbUpdateRowRequest,
) -> KeelResult<u64> {
    let pool = resolve_writable_pool(&app, &state, &request.connection_id, "update row").await?;
    update_row(
        &pool,
        &request.schema,
        &request.table,
        &request.primary_keys,
        &request.updates,
    )
    .await
}

#[tauri::command]
pub async fn db_delete_row(
    app: AppHandle,
    state: State<'_, AppState>,
    request: DbDeleteRowRequest,
) -> KeelResult<u64> {
    let pool = resolve_writable_pool(&app, &state, &request.connection_id, "delete row").await?;
    delete_row(
        &pool,
        &request.schema,
        &request.table,
        &request.primary_keys,
    )
    .await
}

#[tauri::command]
pub async fn db_delete_rows_bulk(
    app: AppHandle,
    state: State<'_, AppState>,
    request: DbBulkDeleteRowsRequest,
) -> KeelResult<u64> {
    let pool = resolve_writable_pool(&app, &state, &request.connection_id, "delete rows").await?;
    delete_rows_bulk(&pool, &request.schema, &request.table, &request.rows).await
}

#[tauri::command]
pub async fn db_export_csv(
    app: AppHandle,
    state: State<'_, AppState>,
    request: DbExportCsvRequest,
) -> KeelResult<DbCsvExportResult> {
    let pool = resolve_healthy_pool(&app, &state, &request.connection_id).await?;
    export_table_csv(
        &pool,
        &request.schema,
        &request.table,
        request.where_clause,
        request.sort_column,
        request.sort_direction,
        request.limit,
    )
    .await
}

#[tauri::command]
pub async fn db_sql_execute(
    state: State<'_, AppState>,
    request: SqlExecuteRequest,
) -> KeelResult<SqlExecuteResponse> {
    let connection_id = request.connection_id.clone();
    let requested_db = request.db_name.clone();
    let sql = request.sql.clone();

    let result = execute_sql_in_tab(&state.databases, request).await;
    match &result {
        Ok(resp)
            if !resp.requires_confirmation
                && !sql.trim().is_empty()
                && resp.message.as_deref() != Some("Nothing to execute.") =>
        {
            let status = if resp.error.is_none() {
                SqlExecutionStatus::Success
            } else {
                SqlExecutionStatus::Error
            };
            let row_count = if resp.columns.is_empty() {
                None
            } else {
                Some(u64::try_from(resp.rows.len()).unwrap_or(u64::MAX))
            };
            let _ = state
                .databases
                .sql_history
                .record_execution(RecordHistoryInput {
                    connection_id: &connection_id,
                    db_name: resp.active_db.clone().or(requested_db),
                    sql: &sql,
                    duration_ms: resp.duration_ms,
                    status,
                    row_count,
                    affected_rows: resp.affected_rows,
                    error: resp.error.clone(),
                })
                .await;
        }
        Err(err) if !sql.trim().is_empty() => {
            let _ = state
                .databases
                .sql_history
                .record_execution(RecordHistoryInput {
                    connection_id: &connection_id,
                    db_name: requested_db,
                    sql: &sql,
                    duration_ms: 0,
                    status: SqlExecutionStatus::Error,
                    row_count: None,
                    affected_rows: None,
                    error: Some(err.to_string()),
                })
                .await;
        }
        _ => {}
    }
    result
}

#[tauri::command]
pub async fn db_sql_cancel(state: State<'_, AppState>, tab_id: String) -> KeelResult<bool> {
    Ok(state.databases.sql_sessions.cancel_tab_query(&tab_id).await)
}

#[tauri::command]
pub async fn db_sql_list_databases(
    state: State<'_, AppState>,
    connection_id: String,
) -> KeelResult<Vec<String>> {
    list_databases_for_connection(&state.databases, &connection_id).await
}

#[tauri::command]
pub async fn db_sql_set_tab_database(
    state: State<'_, AppState>,
    tab_id: String,
    connection_id: String,
    db_name: Option<String>,
) -> KeelResult<SqlTabSession> {
    Ok(state
        .databases
        .sql_sessions
        .set_tab_database(&tab_id, &connection_id, db_name)
        .await)
}

#[tauri::command]
pub async fn db_sql_close_tab(state: State<'_, AppState>, tab_id: String) -> KeelResult<()> {
    state.databases.sql_sessions.close_tab(&tab_id).await;
    Ok(())
}

#[tauri::command]
pub async fn db_sql_run_script(
    state: State<'_, AppState>,
    request: ScriptRunRequest,
    on_progress: Channel<ScriptProgress>,
) -> KeelResult<ScriptRunSummary> {
    let connection_id = request.connection_id.clone();
    let requested_db = request.db_name.clone();
    let sql = request.sql.clone();

    let result = run_sql_script_in_tab(&state.databases, request, on_progress).await;
    if let Ok(ref summary) = result {
        if !summary.requires_confirmation && summary.statement_count > 0 && !sql.trim().is_empty() {
            let status = if summary.error.is_none() && !summary.cancelled {
                SqlExecutionStatus::Success
            } else {
                SqlExecutionStatus::Error
            };
            let _ = state
                .databases
                .sql_history
                .record_execution(RecordHistoryInput {
                    connection_id: &connection_id,
                    db_name: summary.active_db.clone().or(requested_db),
                    sql: &sql,
                    duration_ms: summary.duration_ms,
                    status,
                    row_count: None,
                    affected_rows: Some(summary.affected_rows),
                    error: summary.error.clone(),
                })
                .await;
        }
    }
    result
}

#[tauri::command]
pub async fn db_sql_list_history(
    state: State<'_, AppState>,
    connection_id: String,
    search: Option<String>,
    limit: Option<u32>,
) -> KeelResult<Vec<SqlHistoryEntry>> {
    let parsed_limit = limit.map(|l| usize::try_from(l).unwrap_or(usize::MAX));
    Ok(state
        .databases
        .sql_history
        .list_history(&connection_id, search.as_deref(), parsed_limit)
        .await)
}

#[tauri::command]
pub async fn db_sql_delete_history_entry(
    state: State<'_, AppState>,
    connection_id: String,
    entry_id: String,
) -> KeelResult<bool> {
    state
        .databases
        .sql_history
        .delete_history_entry(&connection_id, &entry_id)
        .await
}

#[tauri::command]
pub async fn db_sql_clear_history(
    state: State<'_, AppState>,
    connection_id: Option<String>,
) -> KeelResult<u64> {
    state
        .databases
        .sql_history
        .clear_history(connection_id.as_deref())
        .await
}

#[tauri::command]
pub async fn db_sql_list_snippets(
    state: State<'_, AppState>,
    connection_id: Option<String>,
    search: Option<String>,
) -> KeelResult<Vec<SqlSnippet>> {
    Ok(state
        .databases
        .sql_history
        .list_snippets(connection_id.as_deref(), search.as_deref())
        .await)
}

#[tauri::command]
pub async fn db_sql_save_snippet(
    state: State<'_, AppState>,
    input: SaveSqlSnippetInput,
) -> KeelResult<SqlSnippet> {
    state.databases.sql_history.save_snippet(input).await
}

#[tauri::command]
pub async fn db_sql_delete_snippet(
    state: State<'_, AppState>,
    snippet_id: String,
) -> KeelResult<bool> {
    state
        .databases
        .sql_history
        .delete_snippet(&snippet_id)
        .await
}

#[tauri::command]
pub async fn db_sql_explain(
    state: State<'_, AppState>,
    request: SqlExplainRequest,
) -> KeelResult<SqlExplainResponse> {
    explain_sql_in_tab(&state.databases, request).await
}

#[tauri::command]
pub async fn db_import_preview_csv(
    file_path: String,
    max_rows: Option<usize>,
) -> KeelResult<CsvPreview> {
    preview_csv_file(Path::new(&file_path), max_rows).await
}

#[tauri::command]
pub async fn db_import_csv(
    state: State<'_, AppState>,
    request: CsvImportRequest,
    on_progress: Channel<ImportProgress>,
) -> KeelResult<ImportResultSummary> {
    state
        .databases
        .ensure_writable(&request.connection_id, "import CSV")
        .await?;
    import_csv_file(&state.databases, request, on_progress).await
}

#[tauri::command]
pub async fn db_import_sql(
    state: State<'_, AppState>,
    request: SqlImportRequest,
    on_progress: Channel<ImportProgress>,
) -> KeelResult<ImportResultSummary> {
    state
        .databases
        .ensure_writable(&request.connection_id, "import SQL")
        .await?;
    import_sql_file(&state.databases, request, on_progress).await
}

#[tauri::command]
pub async fn db_import_cancel(state: State<'_, AppState>, import_id: String) -> KeelResult<bool> {
    Ok(state.databases.import_cancels.cancel(&import_id).await)
}

#[tauri::command]
pub async fn db_create_table(
    app: AppHandle,
    state: State<'_, AppState>,
    request: CreateTableRequest,
) -> KeelResult<DdlExecutionResult> {
    let pool = resolve_writable_pool(&app, &state, &request.connection_id, "create table").await?;
    execute_create_table(&pool, &request).await
}

#[tauri::command]
pub async fn db_truncate_table(
    app: AppHandle,
    state: State<'_, AppState>,
    request: TruncateTableRequest,
) -> KeelResult<DdlExecutionResult> {
    let pool =
        resolve_writable_pool(&app, &state, &request.connection_id, "truncate table").await?;
    execute_truncate_table(&pool, &request).await
}

#[tauri::command]
pub async fn db_drop_table(
    app: AppHandle,
    state: State<'_, AppState>,
    request: DropTableRequest,
) -> KeelResult<DdlExecutionResult> {
    let pool = resolve_writable_pool(&app, &state, &request.connection_id, "drop table").await?;
    execute_drop_table(&pool, &request).await
}

#[tauri::command]
pub async fn db_create_database(
    app: AppHandle,
    state: State<'_, AppState>,
    request: CreateDatabaseRequest,
) -> KeelResult<DdlExecutionResult> {
    let pool =
        resolve_writable_pool(&app, &state, &request.connection_id, "create database").await?;
    execute_create_database(&pool, &request).await
}

#[tauri::command]
pub async fn db_drop_database(
    app: AppHandle,
    state: State<'_, AppState>,
    request: DropDatabaseRequest,
) -> KeelResult<DropDatabaseResult> {
    let _ = resolve_writable_pool(&app, &state, &request.connection_id, "drop database").await?;
    execute_drop_database(&state.databases, &request).await
}
