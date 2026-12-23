use super::{
    clamp_import_batch_size, clamp_import_timeout, elapsed_ms, validate_import_file_path,
    ImportCommitMode, ImportProgress, ImportProgressSink, ImportResultSummary,
    IMPORT_PROGRESS_THROTTLE_MS, MAX_IMPORT_FILE_BYTES,
};
use crate::contracts::{DbColumnDef, KeelError, KeelResult};
use crate::databases::schema_crud::{
    get_table_structure, quote_ident_mysql, quote_ident_pg, quote_ident_sqlite, ActiveDbPool,
};
use crate::databases::sql_console::{resolve_pool_for_tab, ProgressThrottle};
use crate::databases::DatabaseManager;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

const MAX_CSV_RECORD_BYTES: usize = 4 * 1024 * 1024;
const PREVIEW_DEFAULT_ROWS: usize = 5;
const SQLITE_SAFE_MAX_PARAMS: usize = 900;

/// Mapping from a 0-based CSV column index to a target database table column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvColumnMapping {
    pub csv_index: usize,
    pub column_name: String,
}

/// Preview payload returned when inspecting a `.csv` file on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvPreview {
    pub headers: Vec<String>,
    pub preview_rows: Vec<Vec<String>>,
    pub file_size_bytes: u64,
}

/// Request payload for streaming a `.csv` file into a target table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvImportRequest {
    pub import_id: String,
    pub connection_id: String,
    pub db_name: Option<String>,
    pub schema: String,
    pub table: String,
    pub file_path: String,
    pub mappings: Vec<CsvColumnMapping>,
    #[serde(default = "default_true")]
    pub has_header: bool,
    #[serde(default = "default_true")]
    pub empty_as_null: bool,
    #[serde(default)]
    pub commit_mode: ImportCommitMode,
    #[serde(default)]
    pub batch_size: Option<u32>,
    #[serde(default)]
    pub batch_timeout_secs: Option<u64>,
}

fn default_true() -> bool {
    true
}

/// Parses one RFC 4180 CSV record from an async buffered reader.
///
/// Handles UTF-8 BOM (when `strip_bom` is `true`), CRLF/LF line endings,
/// quoted fields with embedded commas or newlines, and escaped doubled quotes (`""`).
/// Returns `Ok(None)` at clean EOF.
pub async fn parse_csv_record_from_reader<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    strip_bom: bool,
) -> KeelResult<Option<Vec<String>>> {
    let mut raw_buf = String::new();
    let mut fields: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut field_started = false;
    let mut just_closed_quote = false;
    let mut first_line = true;

    loop {
        raw_buf.clear();
        let bytes_read = reader.read_line(&mut raw_buf).await.map_err(|err| {
            KeelError::with_detail(
                "IMPORT_IO_ERROR",
                "Failed reading CSV stream.",
                err.to_string(),
            )
        })?;

        if bytes_read == 0 {
            if first_line && fields.is_empty() && current.is_empty() && !field_started {
                return Ok(None);
            }
            if in_quotes {
                return Err(KeelError::new(
                    "IMPORT_CSV_PARSE_ERROR",
                    "Unterminated quoted field at end of CSV file.",
                ));
            }
            fields.push(current);
            return Ok(Some(fields));
        }

        if current.len().saturating_add(raw_buf.len()) > MAX_CSV_RECORD_BYTES {
            return Err(KeelError::new(
                "IMPORT_RECORD_TOO_LARGE",
                "CSV record exceeds the 4 MiB maximum single-record limit.",
            ));
        }

        let mut slice = raw_buf.as_str();
        if first_line && strip_bom {
            slice = slice.strip_prefix('\u{FEFF}').unwrap_or(slice);
        }
        first_line = false;

        // Strip trailing line terminator when outside quotes; keep raw newline inside quotes
        let had_crlf = slice.ends_with("\r\n");
        let had_lf = !had_crlf && slice.ends_with('\n');
        let line_body = if had_crlf {
            &slice[..slice.len().saturating_sub(2)]
        } else if had_lf {
            &slice[..slice.len().saturating_sub(1)]
        } else {
            slice
        };

        let mut chars = line_body.chars().peekable();
        while let Some(ch) = chars.next() {
            if in_quotes {
                if ch == '"' {
                    if chars.peek() == Some(&'"') {
                        let _ = chars.next();
                        current.push('"');
                    } else {
                        in_quotes = false;
                        just_closed_quote = true;
                    }
                } else {
                    current.push(ch);
                }
            } else if ch == ',' {
                fields.push(std::mem::take(&mut current));
                field_started = false;
                just_closed_quote = false;
            } else if ch == '"' && !field_started {
                in_quotes = true;
                field_started = true;
                just_closed_quote = false;
            } else if just_closed_quote && ch == ' ' {
                // Tolerate trailing space after closing quote before comma/EOL
            } else {
                current.push(ch);
                field_started = true;
                just_closed_quote = false;
            }
        }

        if in_quotes {
            if had_crlf {
                current.push_str("\r\n");
            } else if had_lf {
                current.push('\n');
            }
            continue;
        }

        // Skip completely empty trailing lines only if nothing has been parsed yet
        if fields.is_empty() && current.is_empty() && !field_started {
            first_line = true;
            continue;
        }

        fields.push(current);
        return Ok(Some(fields));
    }
}

/// Reads the CSV header and up to `max_rows` sample rows from disk without loading the whole file.
pub async fn preview_csv_file(path: &Path, max_rows: Option<usize>) -> KeelResult<CsvPreview> {
    let file_size_bytes = validate_import_file_path(path, MAX_IMPORT_FILE_BYTES).await?;
    let file = tokio::fs::File::open(path).await.map_err(|err| {
        KeelError::with_detail(
            "IMPORT_IO_ERROR",
            "Failed to open CSV file for preview.",
            err.to_string(),
        )
    })?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let headers = parse_csv_record_from_reader(&mut reader, true)
        .await?
        .unwrap_or_default();

    let limit = max_rows.unwrap_or(PREVIEW_DEFAULT_ROWS).clamp(1, 50);
    let mut preview_rows = Vec::with_capacity(limit);
    for _ in 0..limit {
        match parse_csv_record_from_reader(&mut reader, false).await? {
            Some(row) => preview_rows.push(row),
            None => break,
        }
    }

    Ok(CsvPreview {
        headers,
        preview_rows,
        file_size_bytes,
    })
}

/// Validates CSV header-to-table-column mappings before any database writes occur.
pub fn validate_column_mapping(
    headers: &[String],
    table_columns: &[DbColumnDef],
    mappings: &[CsvColumnMapping],
) -> KeelResult<Vec<CsvColumnMapping>> {
    if mappings.is_empty() {
        return Err(KeelError::new(
            "IMPORT_HEADER_MISMATCH",
            "At least one CSV column must be mapped to a target table column.",
        ));
    }

    let valid_cols: HashSet<&str> = table_columns.iter().map(|c| c.name.as_str()).collect();
    let mut seen_targets: HashSet<&str> = HashSet::with_capacity(mappings.len());
    let mut unknown_cols: Vec<String> = Vec::new();

    for mapping in mappings {
        if !headers.is_empty() && mapping.csv_index >= headers.len() {
            return Err(KeelError::new(
                "IMPORT_HEADER_MISMATCH",
                format!(
                    "Mapped CSV column index {} is out of bounds for header count {}.",
                    mapping.csv_index,
                    headers.len()
                ),
            ));
        }

        let target = mapping.column_name.trim();
        if !valid_cols.contains(target) {
            unknown_cols.push(target.to_string());
            continue;
        }
        if !seen_targets.insert(target) {
            return Err(KeelError::new(
                "IMPORT_HEADER_MISMATCH",
                format!("Duplicate target column mapping for '{target}'."),
            ));
        }
    }

    if !unknown_cols.is_empty() {
        return Err(KeelError::new(
            "IMPORT_HEADER_MISMATCH",
            format!(
                "Mapped column(s) do not exist in target table: {}.",
                unknown_cols.join(", ")
            ),
        ));
    }

    Ok(mappings.to_vec())
}

/// Streams a `.csv` file from disk into the target table with live progress and cancellation.
pub async fn import_csv_file(
    manager: &DatabaseManager,
    request: CsvImportRequest,
    on_progress: Channel<ImportProgress>,
) -> KeelResult<ImportResultSummary> {
    let path = Path::new(&request.file_path);
    let _file_size = validate_import_file_path(path, MAX_IMPORT_FILE_BYTES).await?;
    let pool =
        resolve_pool_for_tab(manager, &request.connection_id, request.db_name.as_deref()).await?;

    let token = CancellationToken::new();
    manager
        .import_cancels
        .register(&request.import_id, token.clone())
        .await;

    let file = tokio::fs::File::open(path).await.map_err(|err| {
        KeelError::with_detail(
            "IMPORT_IO_ERROR",
            "Failed to open CSV file for import.",
            err.to_string(),
        )
    })?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let sink = ImportProgressSink::Channel(on_progress);

    let result = import_csv_on_pool(&pool, reader, &request, &token, &sink).await;
    manager.import_cancels.clear(&request.import_id).await;
    result
}

/// Core streaming CSV import engine operating on any `AsyncBufRead` and `ActiveDbPool`.
pub async fn import_csv_on_pool<R: AsyncBufRead + Unpin>(
    pool: &ActiveDbPool,
    mut reader: R,
    request: &CsvImportRequest,
    cancel_token: &CancellationToken,
    sink: &ImportProgressSink,
) -> KeelResult<ImportResultSummary> {
    let started = Instant::now();
    let table_columns = get_table_structure(pool, &request.schema, &request.table).await?;
    if table_columns.is_empty() {
        return Err(KeelError::new(
            "IMPORT_TABLE_NOT_FOUND",
            format!("Target table '{}' has no visible columns.", request.table),
        ));
    }

    let mut first_data_row: Option<Vec<String>> = None;
    let headers = if request.has_header {
        parse_csv_record_from_reader(&mut reader, true)
            .await?
            .unwrap_or_default()
    } else {
        first_data_row = parse_csv_record_from_reader(&mut reader, true).await?;
        Vec::new()
    };

    let validated = validate_column_mapping(&headers, &table_columns, &request.mappings)?;
    let batch_size = clamp_import_batch_size(request.batch_size);
    let timeout = clamp_import_timeout(request.batch_timeout_secs);

    sink.emit(ImportProgress::Started { total: 0 });

    let ctx = CsvExecContext {
        import_id: &request.import_id,
        schema: &request.schema,
        table: &request.table,
        mappings: &validated,
        empty_as_null: request.empty_as_null,
        commit_mode: request.commit_mode,
        batch_size,
        timeout,
        started,
    };

    match pool {
        ActiveDbPool::Postgres(pg) => {
            import_csv_postgres(pg, &mut reader, first_data_row, &ctx, cancel_token, sink).await
        }
        ActiveDbPool::Mysql(my) => {
            import_csv_mysql(my, &mut reader, first_data_row, &ctx, cancel_token, sink).await
        }
        ActiveDbPool::Sqlite(sq) => {
            import_csv_sqlite(sq, &mut reader, first_data_row, &ctx, cancel_token, sink).await
        }
        ActiveDbPool::Libsql(client) => {
            import_csv_libsql(
                client,
                &mut reader,
                first_data_row,
                &ctx,
                cancel_token,
                sink,
            )
            .await
        }
        ActiveDbPool::Redis(_) | ActiveDbPool::Mongodb(_) => Err(KeelError::new(
            "DB_UNSUPPORTED_ENGINE",
            "CSV table import is not supported on Redis or MongoDB connections.",
        )),
    }
}

struct CsvExecContext<'a> {
    import_id: &'a str,
    schema: &'a str,
    table: &'a str,
    mappings: &'a [CsvColumnMapping],
    empty_as_null: bool,
    commit_mode: ImportCommitMode,
    batch_size: usize,
    timeout: Duration,
    started: Instant,
}

async fn read_next_batch<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    pending_first: &mut Option<Vec<String>>,
    limit: usize,
) -> KeelResult<Vec<Vec<String>>> {
    let mut batch = Vec::with_capacity(limit);
    if let Some(first) = pending_first.take() {
        batch.push(first);
    }
    while batch.len() < limit {
        match parse_csv_record_from_reader(reader, false).await? {
            Some(row) => batch.push(row),
            None => break,
        }
    }
    Ok(batch)
}

async fn import_csv_postgres<R: AsyncBufRead + Unpin>(
    pool: &sqlx::PgPool,
    reader: &mut R,
    mut pending_first: Option<Vec<String>>,
    ctx: &CsvExecContext<'_>,
    cancel_token: &CancellationToken,
    sink: &ImportProgressSink,
) -> KeelResult<ImportResultSummary> {
    let mut conn = pool.acquire().await.map_err(|err| {
        KeelError::with_detail(
            "DB_CONNECT_FAILED",
            "Failed to acquire PostgreSQL connection for COPY import.",
            err.to_string(),
        )
    })?;

    let cols_sql = ctx
        .mappings
        .iter()
        .map(|m| quote_ident_pg(&m.column_name))
        .collect::<KeelResult<Vec<_>>>()?
        .join(", ");
    let table_sql = if ctx.schema.trim().is_empty() {
        quote_ident_pg(ctx.table)?
    } else {
        format!(
            "{}.{}",
            quote_ident_pg(ctx.schema)?,
            quote_ident_pg(ctx.table)?
        )
    };
    let null_clause = if ctx.empty_as_null { ", NULL ''" } else { "" };
    let copy_sql =
        format!("COPY {table_sql} ({cols_sql}) FROM STDIN WITH (FORMAT csv{null_clause})");

    sqlx::query("BEGIN")
        .execute(&mut *conn)
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "DB_TX_ERROR",
                "Failed to start transaction.",
                err.to_string(),
            )
        })?;

    let mut copy_in = conn.copy_in_raw(&copy_sql).await.map_err(|err| {
        KeelError::with_detail(
            "IMPORT_COPY_ERROR",
            "Failed to start PostgreSQL COPY.",
            err.to_string(),
        )
    })?;

    let mut done: u64 = 0;
    let mut throttle = ProgressThrottle::new(IMPORT_PROGRESS_THROTTLE_MS);
    let mut chunk_buf = String::with_capacity(64 * 1024);

    loop {
        if cancel_token.is_cancelled() {
            let _ = copy_in.abort("cancelled by user").await;
            let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
            return Ok(finish_failed(
                ctx,
                sink,
                done,
                None,
                "Import cancelled by user.".to_string(),
                rolled_back,
                true,
            ));
        }

        let batch = match read_next_batch(reader, &mut pending_first, ctx.batch_size).await {
            Ok(b) => b,
            Err(err) => {
                let _ = copy_in.abort("parse error").await;
                let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    Some(done.saturating_add(1)),
                    err.message,
                    rolled_back,
                    false,
                ));
            }
        };

        if batch.is_empty() {
            break;
        }

        chunk_buf.clear();
        for row in &batch {
            append_pg_copy_csv_row(&mut chunk_buf, row, ctx.mappings, ctx.empty_as_null);
        }

        let send_fut = copy_in.send(chunk_buf.as_bytes());
        let step = tokio::select! {
            biased;
            () = cancel_token.cancelled() => CopyStep::Cancelled,
            res = tokio::time::timeout(ctx.timeout, send_fut) => match res {
                Ok(Ok(_)) => CopyStep::Sent,
                Ok(Err(err)) => CopyStep::Err(err.to_string()),
                Err(_) => CopyStep::Err(format!("COPY batch timed out after {}s.", ctx.timeout.as_secs())),
            }
        };

        match step {
            CopyStep::Sent => {
                done = done.saturating_add(u64::try_from(batch.len()).unwrap_or(0));
                if throttle.should_emit(false) {
                    sink.emit(ImportProgress::Batch { done, total: done });
                }
            }
            CopyStep::Cancelled => {
                let _ = copy_in.abort("cancelled by user").await;
                let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    None,
                    "Import cancelled by user.".to_string(),
                    rolled_back,
                    true,
                ));
            }
            CopyStep::Err(msg) => {
                let _ = copy_in.abort("copy error").await;
                let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    Some(done.saturating_add(1)),
                    format!(
                        "Row #{} failed during PostgreSQL COPY: {msg}",
                        done.saturating_add(1)
                    ),
                    rolled_back,
                    false,
                ));
            }
        }
    }

    let rows_imported = match copy_in.finish().await {
        Ok(n) => n,
        Err(err) => {
            let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
            return Ok(finish_failed(
                ctx,
                sink,
                done,
                Some(done.saturating_add(1)),
                format!("PostgreSQL COPY failed: {err}"),
                rolled_back,
                false,
            ));
        }
    };

    if let Err(err) = sqlx::query("COMMIT").execute(&mut *conn).await {
        return Ok(finish_failed(
            ctx,
            sink,
            done,
            None,
            format!("Failed to commit transaction: {err}"),
            false,
            false,
        ));
    }

    Ok(finish_ok(ctx, sink, rows_imported))
}

enum CopyStep {
    Sent,
    Cancelled,
    Err(String),
}

fn append_pg_copy_csv_row(
    out: &mut String,
    row: &[String],
    mappings: &[CsvColumnMapping],
    empty_as_null: bool,
) {
    for (i, mapping) in mappings.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let val = row.get(mapping.csv_index).map_or("", String::as_str);
        if val.is_empty() && empty_as_null {
            // Unquoted empty field maps to NULL with `NULL ''`
            continue;
        }
        if val.is_empty() || val.contains([',', '"', '\n', '\r']) {
            out.push('"');
            for ch in val.chars() {
                if ch == '"' {
                    out.push_str("\"\"");
                } else {
                    out.push(ch);
                }
            }
            out.push('"');
        } else {
            out.push_str(val);
        }
    }
    out.push('\n');
}

async fn import_csv_sqlite<R: AsyncBufRead + Unpin>(
    pool: &sqlx::SqlitePool,
    reader: &mut R,
    mut pending_first: Option<Vec<String>>,
    ctx: &CsvExecContext<'_>,
    cancel_token: &CancellationToken,
    sink: &ImportProgressSink,
) -> KeelResult<ImportResultSummary> {
    let mut conn = pool.acquire().await.map_err(|err| {
        KeelError::with_detail(
            "DB_CONNECT_FAILED",
            "Failed to acquire SQLite connection for CSV import.",
            err.to_string(),
        )
    })?;

    let cols_sql = ctx
        .mappings
        .iter()
        .map(|m| quote_ident_sqlite(&m.column_name))
        .collect::<KeelResult<Vec<_>>>()?
        .join(", ");
    let table_sql = quote_ident_sqlite(ctx.table)?;
    let max_per_insert = (SQLITE_SAFE_MAX_PARAMS / ctx.mappings.len().max(1)).max(1);
    let chunk_rows = ctx.batch_size.min(max_per_insert);

    sqlx::query("BEGIN")
        .execute(&mut *conn)
        .await
        .map_err(|err| {
            KeelError::with_detail(
                "DB_TX_ERROR",
                "Failed to start transaction.",
                err.to_string(),
            )
        })?;

    let mut done: u64 = 0;
    let mut since_commit: u32 = 0;
    let mut throttle = ProgressThrottle::new(IMPORT_PROGRESS_THROTTLE_MS);

    loop {
        if cancel_token.is_cancelled() {
            let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
            return Ok(finish_failed(
                ctx,
                sink,
                done,
                None,
                "Import cancelled by user.".to_string(),
                rolled_back,
                true,
            ));
        }

        let batch = match read_next_batch(reader, &mut pending_first, chunk_rows).await {
            Ok(b) => b,
            Err(err) => {
                let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    Some(done.saturating_add(1)),
                    err.message,
                    rolled_back,
                    false,
                ));
            }
        };

        if batch.is_empty() {
            break;
        }

        let sql =
            build_multi_row_insert_sql(&table_sql, &cols_sql, ctx.mappings.len(), batch.len());
        let exec_fut =
            exec_sqlite_insert_batch(&mut conn, &sql, &batch, ctx.mappings, ctx.empty_as_null);

        let step = tokio::select! {
            biased;
            () = cancel_token.cancelled() => BatchInsertStep::Cancelled,
            res = tokio::time::timeout(ctx.timeout, exec_fut) => match res {
                Ok(Ok(())) => BatchInsertStep::Ok,
                Ok(Err(err)) => BatchInsertStep::Err(err),
                Err(_) => BatchInsertStep::Err(format!("Insert batch timed out after {}s.", ctx.timeout.as_secs())),
            }
        };

        match step {
            BatchInsertStep::Ok => {
                let n = u64::try_from(batch.len()).unwrap_or(0);
                done = done.saturating_add(n);
                since_commit = since_commit.saturating_add(u32::try_from(n).unwrap_or(u32::MAX));

                if let ImportCommitMode::CommitEvery { rows } = ctx.commit_mode {
                    if since_commit >= rows.max(1) {
                        if let Err(err) = sqlx::query("COMMIT").execute(&mut *conn).await {
                            return Ok(finish_failed(
                                ctx,
                                sink,
                                done,
                                Some(done),
                                format!("Failed to commit batch: {err}"),
                                false,
                                false,
                            ));
                        }
                        if let Err(err) = sqlx::query("BEGIN").execute(&mut *conn).await {
                            return Ok(finish_failed(
                                ctx,
                                sink,
                                done,
                                None,
                                format!("Failed to start next batch transaction: {err}"),
                                false,
                                false,
                            ));
                        }
                        since_commit = 0;
                    }
                }

                if throttle.should_emit(false) {
                    sink.emit(ImportProgress::Batch { done, total: done });
                }
            }
            BatchInsertStep::Cancelled => {
                let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    None,
                    "Import cancelled by user.".to_string(),
                    rolled_back,
                    true,
                ));
            }
            BatchInsertStep::Err(msg) => {
                let failing_row = pinpoint_sqlite_failing_row(
                    &mut conn,
                    &table_sql,
                    &cols_sql,
                    &batch,
                    done,
                    ctx.mappings,
                    ctx.empty_as_null,
                )
                .await
                .unwrap_or_else(|| done.saturating_add(1));

                let rolled_back = sqlx::query("ROLLBACK").execute(&mut *conn).await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    Some(failing_row),
                    format!("Row #{failing_row} failed: {msg}"),
                    rolled_back,
                    false,
                ));
            }
        }
    }

    if let Err(err) = sqlx::query("COMMIT").execute(&mut *conn).await {
        return Ok(finish_failed(
            ctx,
            sink,
            done,
            None,
            format!("Failed to commit transaction: {err}"),
            false,
            false,
        ));
    }

    Ok(finish_ok(ctx, sink, done))
}

async fn import_csv_libsql<R: AsyncBufRead + Unpin>(
    client: &crate::databases::libsql_http::LibsqlClient,
    reader: &mut R,
    mut pending_first: Option<Vec<String>>,
    ctx: &CsvExecContext<'_>,
    cancel_token: &CancellationToken,
    sink: &ImportProgressSink,
) -> KeelResult<ImportResultSummary> {
    let cols_sql = ctx
        .mappings
        .iter()
        .map(|m| quote_ident_sqlite(&m.column_name))
        .collect::<KeelResult<Vec<_>>>()?
        .join(", ");
    let table_sql = quote_ident_sqlite(ctx.table)?;
    let max_per_insert = (SQLITE_SAFE_MAX_PARAMS / ctx.mappings.len().max(1)).max(1);
    let chunk_rows = ctx.batch_size.min(max_per_insert);

    let mut done: u64 = 0;
    let mut throttle = ProgressThrottle::new(IMPORT_PROGRESS_THROTTLE_MS);

    loop {
        if cancel_token.is_cancelled() {
            return Ok(finish_failed(
                ctx,
                sink,
                done,
                None,
                "Import cancelled by user.".to_string(),
                false,
                true,
            ));
        }

        let batch = match read_next_batch(reader, &mut pending_first, chunk_rows).await {
            Ok(rows) => rows,
            Err(err) => {
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    Some(done.saturating_add(1)),
                    err.detail.unwrap_or(err.message),
                    false,
                    false,
                ));
            }
        };

        if batch.is_empty() {
            break;
        }

        let sql =
            build_multi_row_insert_sql(&table_sql, &cols_sql, ctx.mappings.len(), batch.len());
        let mut args = Vec::with_capacity(batch.len() * ctx.mappings.len());
        for row in &batch {
            for mapping in ctx.mappings {
                let raw = row.get(mapping.csv_index).map(String::as_str);
                let cell = match raw {
                    Some("") if ctx.empty_as_null => crate::contracts::DbCellValue::Null,
                    Some(s) => crate::contracts::DbCellValue::String(s.to_string()),
                    None => crate::contracts::DbCellValue::Null,
                };
                args.push(cell);
            }
        }

        let batch_items = [(sql, args)];
        let step = tokio::select! {
            biased;
            () = cancel_token.cancelled() => BatchInsertStep::Cancelled,
            res = tokio::time::timeout(ctx.timeout, client.execute_batch(&batch_items, true)) => match res {
                Ok(Ok(_)) => BatchInsertStep::Ok,
                Ok(Err(err)) => BatchInsertStep::Err(err.detail.unwrap_or(err.message)),
                Err(_) => BatchInsertStep::Err(format!("Insert batch timed out after {}s.", ctx.timeout.as_secs())),
            }
        };

        match step {
            BatchInsertStep::Ok => {
                let n = u64::try_from(batch.len()).unwrap_or(0);
                done = done.saturating_add(n);
                if throttle.should_emit(false) {
                    sink.emit(ImportProgress::Batch { done, total: done });
                }
            }
            BatchInsertStep::Cancelled => {
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    None,
                    "Import cancelled by user.".to_string(),
                    false,
                    true,
                ));
            }
            BatchInsertStep::Err(msg) => {
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    Some(done.saturating_add(1)),
                    format!("Batch insert failed: {msg}"),
                    false,
                    false,
                ));
            }
        }
    }

    Ok(finish_ok(ctx, sink, done))
}

/// MySQL rejects `BEGIN` in the prepared statement protocol (error 1295), so it is sent as text.
async fn mysql_tx_control(
    conn: &mut sqlx::MySqlConnection,
    sql: &str,
) -> Result<sqlx::mysql::MySqlQueryResult, sqlx::Error> {
    sqlx::Executor::execute(conn, sql).await
}

async fn import_csv_mysql<R: AsyncBufRead + Unpin>(
    pool: &sqlx::MySqlPool,
    reader: &mut R,
    mut pending_first: Option<Vec<String>>,
    ctx: &CsvExecContext<'_>,
    cancel_token: &CancellationToken,
    sink: &ImportProgressSink,
) -> KeelResult<ImportResultSummary> {
    let mut conn = pool.acquire().await.map_err(|err| {
        KeelError::with_detail(
            "DB_CONNECT_FAILED",
            "Failed to acquire MySQL connection for CSV import.",
            err.to_string(),
        )
    })?;

    let cols_sql = ctx
        .mappings
        .iter()
        .map(|m| quote_ident_mysql(&m.column_name))
        .collect::<KeelResult<Vec<_>>>()?
        .join(", ");
    let table_sql = if ctx.schema.trim().is_empty() {
        quote_ident_mysql(ctx.table)?
    } else {
        format!(
            "{}.{}",
            quote_ident_mysql(ctx.schema)?,
            quote_ident_mysql(ctx.table)?
        )
    };

    mysql_tx_control(&mut conn, "BEGIN").await.map_err(|err| {
        KeelError::with_detail(
            "DB_TX_ERROR",
            "Failed to start transaction.",
            err.to_string(),
        )
    })?;

    let mut done: u64 = 0;
    let mut since_commit: u32 = 0;
    let mut throttle = ProgressThrottle::new(IMPORT_PROGRESS_THROTTLE_MS);

    loop {
        if cancel_token.is_cancelled() {
            let rolled_back = mysql_tx_control(&mut conn, "ROLLBACK").await.is_ok();
            return Ok(finish_failed(
                ctx,
                sink,
                done,
                None,
                "Import cancelled by user.".to_string(),
                rolled_back,
                true,
            ));
        }

        let batch = match read_next_batch(reader, &mut pending_first, ctx.batch_size).await {
            Ok(b) => b,
            Err(err) => {
                let rolled_back = mysql_tx_control(&mut conn, "ROLLBACK").await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    Some(done.saturating_add(1)),
                    err.message,
                    rolled_back,
                    false,
                ));
            }
        };

        if batch.is_empty() {
            break;
        }

        let sql =
            build_multi_row_insert_sql(&table_sql, &cols_sql, ctx.mappings.len(), batch.len());
        let exec_fut =
            exec_mysql_insert_batch(&mut conn, &sql, &batch, ctx.mappings, ctx.empty_as_null);

        let step = tokio::select! {
            biased;
            () = cancel_token.cancelled() => BatchInsertStep::Cancelled,
            res = tokio::time::timeout(ctx.timeout, exec_fut) => match res {
                Ok(Ok(())) => BatchInsertStep::Ok,
                Ok(Err(err)) => BatchInsertStep::Err(err),
                Err(_) => BatchInsertStep::Err(format!("Insert batch timed out after {}s.", ctx.timeout.as_secs())),
            }
        };

        match step {
            BatchInsertStep::Ok => {
                let n = u64::try_from(batch.len()).unwrap_or(0);
                done = done.saturating_add(n);
                since_commit = since_commit.saturating_add(u32::try_from(n).unwrap_or(u32::MAX));

                if let ImportCommitMode::CommitEvery { rows } = ctx.commit_mode {
                    if since_commit >= rows.max(1) {
                        if let Err(err) = mysql_tx_control(&mut conn, "COMMIT").await {
                            return Ok(finish_failed(
                                ctx,
                                sink,
                                done,
                                Some(done),
                                format!("Failed to commit batch: {err}"),
                                false,
                                false,
                            ));
                        }
                        if let Err(err) = mysql_tx_control(&mut conn, "BEGIN").await {
                            return Ok(finish_failed(
                                ctx,
                                sink,
                                done,
                                None,
                                format!("Failed to start next batch transaction: {err}"),
                                false,
                                false,
                            ));
                        }
                        since_commit = 0;
                    }
                }

                if throttle.should_emit(false) {
                    sink.emit(ImportProgress::Batch { done, total: done });
                }
            }
            BatchInsertStep::Cancelled => {
                let rolled_back = mysql_tx_control(&mut conn, "ROLLBACK").await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    None,
                    "Import cancelled by user.".to_string(),
                    rolled_back,
                    true,
                ));
            }
            BatchInsertStep::Err(msg) => {
                let failing_row = done.saturating_add(1);
                let rolled_back = mysql_tx_control(&mut conn, "ROLLBACK").await.is_ok();
                return Ok(finish_failed(
                    ctx,
                    sink,
                    done,
                    Some(failing_row),
                    format!("Row #{failing_row} failed: {msg}"),
                    rolled_back,
                    false,
                ));
            }
        }
    }

    if let Err(err) = mysql_tx_control(&mut conn, "COMMIT").await {
        return Ok(finish_failed(
            ctx,
            sink,
            done,
            None,
            format!("Failed to commit transaction: {err}"),
            false,
            false,
        ));
    }

    Ok(finish_ok(ctx, sink, done))
}

enum BatchInsertStep {
    Ok,
    Cancelled,
    Err(String),
}

fn build_multi_row_insert_sql(
    quoted_table: &str,
    quoted_cols: &str,
    col_count: usize,
    row_count: usize,
) -> String {
    let single_row_placeholders = vec!["?"; col_count].join(", ");
    let mut sql = String::with_capacity(
        quoted_table.len()
            + quoted_cols.len()
            + row_count.saturating_mul(single_row_placeholders.len() + 4)
            + 32,
    );
    sql.push_str("INSERT INTO ");
    sql.push_str(quoted_table);
    sql.push_str(" (");
    sql.push_str(quoted_cols);
    sql.push_str(") VALUES ");
    for row_idx in 0..row_count {
        if row_idx > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        sql.push_str(&single_row_placeholders);
        sql.push(')');
    }
    sql
}

async fn exec_sqlite_insert_batch(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    sql: &str,
    batch: &[Vec<String>],
    mappings: &[CsvColumnMapping],
    empty_as_null: bool,
) -> Result<(), String> {
    let mut query = sqlx::query(sql);
    for row in batch {
        for mapping in mappings {
            let val = row.get(mapping.csv_index).map(String::as_str);
            let bound = match val {
                Some("") if empty_as_null => None,
                other => other,
            };
            query = query.bind(bound);
        }
    }
    query
        .execute(&mut **conn)
        .await
        .map(|_| ())
        .map_err(|err| err.to_string())
}

async fn pinpoint_sqlite_failing_row(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    quoted_table: &str,
    quoted_cols: &str,
    batch: &[Vec<String>],
    base_done: u64,
    mappings: &[CsvColumnMapping],
    empty_as_null: bool,
) -> Option<u64> {
    if batch.len() <= 1 {
        return Some(base_done.saturating_add(1));
    }
    if sqlx::query("SAVEPOINT keel_row_probe")
        .execute(&mut **conn)
        .await
        .is_err()
    {
        return None;
    }
    let single_sql = build_multi_row_insert_sql(quoted_table, quoted_cols, mappings.len(), 1);
    let mut found = None;
    for (idx, row) in batch.iter().enumerate() {
        let slice = std::slice::from_ref(row);
        if exec_sqlite_insert_batch(conn, &single_sql, slice, mappings, empty_as_null)
            .await
            .is_err()
        {
            found = Some(
                base_done
                    .saturating_add(u64::try_from(idx).unwrap_or(0))
                    .saturating_add(1),
            );
            break;
        }
    }
    let _ = sqlx::query("ROLLBACK TO SAVEPOINT keel_row_probe")
        .execute(&mut **conn)
        .await;
    found
}

async fn exec_mysql_insert_batch(
    conn: &mut sqlx::pool::PoolConnection<sqlx::MySql>,
    sql: &str,
    batch: &[Vec<String>],
    mappings: &[CsvColumnMapping],
    empty_as_null: bool,
) -> Result<(), String> {
    let mut query = sqlx::query(sql);
    for row in batch {
        for mapping in mappings {
            let val = row.get(mapping.csv_index).map(String::as_str);
            let bound = match val {
                Some("") if empty_as_null => None,
                other => other,
            };
            query = query.bind(bound);
        }
    }
    query
        .execute(&mut **conn)
        .await
        .map(|_| ())
        .map_err(|err| err.to_string())
}

fn finish_ok(
    ctx: &CsvExecContext<'_>,
    sink: &ImportProgressSink,
    rows_imported: u64,
) -> ImportResultSummary {
    let duration_ms = elapsed_ms(ctx.started);
    sink.emit(ImportProgress::Finished {
        rows_imported,
        duration_ms,
    });
    ImportResultSummary {
        import_id: ctx.import_id.to_string(),
        rows_imported,
        duration_ms,
        rolled_back: false,
        cancelled: false,
        failed_row: None,
        error: None,
    }
}

fn finish_failed(
    ctx: &CsvExecContext<'_>,
    sink: &ImportProgressSink,
    done: u64,
    failed_row: Option<u64>,
    error: String,
    rolled_back: bool,
    cancelled: bool,
) -> ImportResultSummary {
    sink.emit(ImportProgress::Failed {
        done,
        total: done,
        failed_row,
        error: error.clone(),
        rolled_back,
    });
    ImportResultSummary {
        import_id: ctx.import_id.to_string(),
        rows_imported: done,
        duration_ms: elapsed_ms(ctx.started),
        rolled_back,
        cancelled,
        failed_row,
        error: Some(error),
    }
}
