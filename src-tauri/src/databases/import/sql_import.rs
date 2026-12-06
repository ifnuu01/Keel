use super::{
    clamp_import_batch_size, clamp_import_timeout, elapsed_ms, validate_import_file_path,
    ImportCommitMode, ImportProgress, ImportProgressSink, ImportResultSummary,
    IMPORT_PROGRESS_THROTTLE_MS, MAX_IMPORT_FILE_BYTES,
};
use crate::contracts::{KeelError, KeelResult};
use crate::databases::schema_crud::ActiveDbPool;
use crate::databases::sql_console::{
    resolve_pool_for_tab, ProgressThrottle, MAX_SINGLE_STATEMENT_BYTES,
};
use crate::databases::DatabaseManager;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

/// Request payload for streaming a `.sql` file in batches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlImportRequest {
    pub import_id: String,
    pub connection_id: String,
    pub db_name: Option<String>,
    pub file_path: String,
    #[serde(default)]
    pub commit_mode: ImportCommitMode,
    #[serde(default)]
    pub batch_size: Option<u32>,
    #[serde(default)]
    pub batch_timeout_secs: Option<u64>,
}

/// Incremental, bounded SQL statement splitter that reads line-by-line from a stream
/// without loading the entire `.sql` file into memory.
#[derive(Debug, Default)]
pub struct StreamingSqlSplitter {
    buf: String,
    state: LexState,
    first_chunk: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LexState {
    #[default]
    Normal,
    SingleQuote,
    DoubleQuote,
    BacktickQuote,
    BlockComment,
    DollarQuote,
}

impl StreamingSqlSplitter {
    pub fn new() -> Self {
        Self {
            buf: String::new(),
            state: LexState::Normal,
            first_chunk: true,
        }
    }

    /// Feeds one line (including trailing newline) and appends any completed statements to `out`.
    pub fn push_line(&mut self, raw_line: &str, out: &mut Vec<String>) -> KeelResult<()> {
        let line = if self.first_chunk {
            self.first_chunk = false;
            raw_line.strip_prefix('\u{FEFF}').unwrap_or(raw_line)
        } else {
            raw_line
        };

        let bytes = line.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        while i < len {
            let b = bytes[i];

            match self.state {
                LexState::Normal => {
                    if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
                        // Rest of line is a line comment; keep newline only
                        self.buf.push_str(&line[i..]);
                        break;
                    }
                    if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                        self.buf.push_str("/*");
                        self.state = LexState::BlockComment;
                        i += 2;
                        continue;
                    }
                    if b == b'$' && i + 1 < len && bytes[i + 1] == b'$' {
                        self.buf.push_str("$$");
                        self.state = LexState::DollarQuote;
                        i += 2;
                        continue;
                    }
                    if b == b'\'' {
                        self.buf.push('\'');
                        self.state = LexState::SingleQuote;
                        i += 1;
                        continue;
                    }
                    if b == b'"' {
                        self.buf.push('"');
                        self.state = LexState::DoubleQuote;
                        i += 1;
                        continue;
                    }
                    if b == b'`' {
                        self.buf.push('`');
                        self.state = LexState::BacktickQuote;
                        i += 1;
                        continue;
                    }
                    if b == b';' {
                        self.flush_buffer(out);
                        i += 1;
                        continue;
                    }
                    i = push_utf8_char(&mut self.buf, line, i);
                }
                LexState::SingleQuote => {
                    if b == b'\'' {
                        self.buf.push('\'');
                        if i + 1 < len && bytes[i + 1] == b'\'' {
                            self.buf.push('\'');
                            i += 2;
                        } else {
                            self.state = LexState::Normal;
                            i += 1;
                        }
                    } else if b == b'\\' && i + 1 < len {
                        self.buf.push('\\');
                        i = push_utf8_char(&mut self.buf, line, i + 1);
                    } else {
                        i = push_utf8_char(&mut self.buf, line, i);
                    }
                }
                LexState::DoubleQuote => {
                    if b == b'"' {
                        self.buf.push('"');
                        if i + 1 < len && bytes[i + 1] == b'"' {
                            self.buf.push('"');
                            i += 2;
                        } else {
                            self.state = LexState::Normal;
                            i += 1;
                        }
                    } else {
                        i = push_utf8_char(&mut self.buf, line, i);
                    }
                }
                LexState::BacktickQuote => {
                    if b == b'`' {
                        self.buf.push('`');
                        if i + 1 < len && bytes[i + 1] == b'`' {
                            self.buf.push('`');
                            i += 2;
                        } else {
                            self.state = LexState::Normal;
                            i += 1;
                        }
                    } else {
                        i = push_utf8_char(&mut self.buf, line, i);
                    }
                }
                LexState::BlockComment => {
                    if b == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                        self.buf.push_str("*/");
                        self.state = LexState::Normal;
                        i += 2;
                    } else {
                        i = push_utf8_char(&mut self.buf, line, i);
                    }
                }
                LexState::DollarQuote => {
                    if b == b'$' && i + 1 < len && bytes[i + 1] == b'$' {
                        self.buf.push_str("$$");
                        self.state = LexState::Normal;
                        i += 2;
                    } else {
                        i = push_utf8_char(&mut self.buf, line, i);
                    }
                }
            }

            if self.buf.len() > MAX_SINGLE_STATEMENT_BYTES {
                return Err(KeelError::new(
                    "SQL_STATEMENT_TOO_LARGE",
                    format!(
                        "A single SQL statement exceeded the maximum allowed size of {} MiB.",
                        MAX_SINGLE_STATEMENT_BYTES / (1024 * 1024)
                    ),
                ));
            }
        }

        Ok(())
    }

    /// Flushes any trailing statement at EOF.
    pub fn finish(&mut self, out: &mut Vec<String>) {
        self.flush_buffer(out);
    }

    fn flush_buffer(&mut self, out: &mut Vec<String>) {
        let trimmed = self.buf.trim();
        if !trimmed.is_empty() && has_non_comment_sql(trimmed) {
            out.push(trimmed.to_string());
        }
        self.buf.clear();
    }
}

fn push_utf8_char(dst: &mut String, src: &str, byte_idx: usize) -> usize {
    if let Some(ch) = src.get(byte_idx..).and_then(|s| s.chars().next()) {
        dst.push(ch);
        byte_idx.saturating_add(ch.len_utf8())
    } else {
        src.len()
    }
}

fn has_non_comment_sql(mut s: &str) -> bool {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("--") {
            match rest.find('\n') {
                Some(nl) => s = rest.get(nl + 1..).unwrap_or(""),
                None => return false,
            }
            continue;
        }
        if let Some(rest) = s.strip_prefix("/*") {
            match rest.find("*/") {
                Some(end) => s = rest.get(end + 2..).unwrap_or(""),
                None => return false,
            }
            continue;
        }
        return !s.is_empty();
    }
}

/// Streams a `.sql` file from disk and executes it in batches inside a transaction.
pub async fn import_sql_file(
    manager: &DatabaseManager,
    request: SqlImportRequest,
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
            "Failed to open SQL file for import.",
            err.to_string(),
        )
    })?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let sink = ImportProgressSink::Channel(on_progress);

    let result = import_sql_reader_on_pool(&pool, reader, &request, &token, &sink).await;
    manager.import_cancels.clear(&request.import_id).await;
    result
}

enum SqlConn {
    Postgres(sqlx::pool::PoolConnection<sqlx::Postgres>),
    Mysql(sqlx::pool::PoolConnection<sqlx::MySql>),
    Sqlite(sqlx::pool::PoolConnection<sqlx::Sqlite>),
    Libsql(crate::databases::libsql_http::LibsqlClient),
}

impl SqlConn {
    async fn acquire(pool: &ActiveDbPool) -> KeelResult<Self> {
        match pool {
            ActiveDbPool::Postgres(pg) => pg.acquire().await.map(Self::Postgres).map_err(|err| {
                KeelError::with_detail(
                    "DB_CONNECT_FAILED",
                    "Failed to acquire PostgreSQL connection.",
                    err.to_string(),
                )
            }),
            ActiveDbPool::Mysql(my) => my.acquire().await.map(Self::Mysql).map_err(|err| {
                KeelError::with_detail(
                    "DB_CONNECT_FAILED",
                    "Failed to acquire MySQL connection.",
                    err.to_string(),
                )
            }),
            ActiveDbPool::Sqlite(sq) => sq.acquire().await.map(Self::Sqlite).map_err(|err| {
                KeelError::with_detail(
                    "DB_CONNECT_FAILED",
                    "Failed to acquire SQLite connection.",
                    err.to_string(),
                )
            }),
            ActiveDbPool::Libsql(client) => Ok(Self::Libsql(client.clone())),
            ActiveDbPool::Redis(_) | ActiveDbPool::Mongodb(_) => Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "SQL file import is not supported on Redis or MongoDB connections.",
            )),
        }
    }

    async fn exec(&mut self, sql: &str) -> Result<u64, String> {
        let res = match self {
            Self::Postgres(c) => sqlx::query(sql)
                .execute(&mut **c)
                .await
                .map(|r| r.rows_affected()),
            Self::Mysql(c) => sqlx::query(sql)
                .execute(&mut **c)
                .await
                .map(|r| r.rows_affected()),
            Self::Sqlite(c) => sqlx::query(sql)
                .execute(&mut **c)
                .await
                .map(|r| r.rows_affected()),
            Self::Libsql(client) => {
                let upper = sql.trim();
                if matches!(upper, "BEGIN" | "COMMIT" | "ROLLBACK") {
                    return Ok(0);
                }
                return client
                    .execute(sql, &[])
                    .await
                    .map(|r| r.affected_row_count)
                    .map_err(|e| e.detail.unwrap_or(e.message));
            }
        };
        res.map_err(|err| err.to_string())
    }
}

/// Core streaming `.sql` importer operating on any `AsyncBufRead` and `ActiveDbPool`.
pub async fn import_sql_reader_on_pool<R: AsyncBufRead + Unpin>(
    pool: &ActiveDbPool,
    mut reader: R,
    request: &SqlImportRequest,
    cancel_token: &CancellationToken,
    sink: &ImportProgressSink,
) -> KeelResult<ImportResultSummary> {
    let started = Instant::now();
    let batch_size = clamp_import_batch_size(request.batch_size);
    let timeout = clamp_import_timeout(request.batch_timeout_secs);
    let mut conn = SqlConn::acquire(pool).await?;

    sink.emit(ImportProgress::Started { total: 0 });
    conn.exec("BEGIN").await.map_err(|err| {
        KeelError::with_detail(
            "DB_TX_ERROR",
            "Failed to start SQL import transaction.",
            err,
        )
    })?;

    let mut splitter = StreamingSqlSplitter::new();
    let mut line = String::new();
    let mut pending: Vec<String> = Vec::with_capacity(batch_size);
    let mut done: u64 = 0;
    let mut since_commit: u32 = 0;
    let mut throttle = ProgressThrottle::new(IMPORT_PROGRESS_THROTTLE_MS);
    let mut eof = false;

    loop {
        if cancel_token.is_cancelled() {
            let rolled_back = conn.exec("ROLLBACK").await.is_ok();
            return Ok(sql_failed(
                &request.import_id,
                sink,
                started,
                done,
                None,
                "SQL import cancelled by user.".to_string(),
                rolled_back,
                true,
            ));
        }

        while !eof && pending.len() < batch_size {
            line.clear();
            let read_res = reader.read_line(&mut line).await;
            match read_res {
                Ok(0) => {
                    splitter.finish(&mut pending);
                    eof = true;
                }
                Ok(_) => {
                    if let Err(err) = splitter.push_line(&line, &mut pending) {
                        let rolled_back = conn.exec("ROLLBACK").await.is_ok();
                        return Ok(sql_failed(
                            &request.import_id,
                            sink,
                            started,
                            done,
                            Some(done.saturating_add(1)),
                            err.message,
                            rolled_back,
                            false,
                        ));
                    }
                }
                Err(err) => {
                    let rolled_back = conn.exec("ROLLBACK").await.is_ok();
                    return Ok(sql_failed(
                        &request.import_id,
                        sink,
                        started,
                        done,
                        None,
                        format!("Failed reading SQL file: {err}"),
                        rolled_back,
                        false,
                    ));
                }
            }
        }

        if pending.is_empty() {
            break;
        }

        let batch = std::mem::take(&mut pending);
        let step = run_sql_batch(&mut conn, &batch, done, timeout, cancel_token).await;
        match step {
            SqlBatchStep::Ok(count) => {
                done = done.saturating_add(count);
                since_commit =
                    since_commit.saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
                if let ImportCommitMode::CommitEvery { rows } = request.commit_mode {
                    if since_commit >= rows.max(1) && !eof {
                        if let Err(err) = conn.exec("COMMIT").await {
                            return Ok(sql_failed(
                                &request.import_id,
                                sink,
                                started,
                                done,
                                Some(done),
                                format!("Failed to commit SQL batch: {err}"),
                                false,
                                false,
                            ));
                        }
                        if let Err(err) = conn.exec("BEGIN").await {
                            return Ok(sql_failed(
                                &request.import_id,
                                sink,
                                started,
                                done,
                                None,
                                format!("Failed to start next SQL batch transaction: {err}"),
                                false,
                                false,
                            ));
                        }
                        since_commit = 0;
                    }
                }
                if throttle.should_emit(eof) {
                    sink.emit(ImportProgress::Batch { done, total: done });
                }
            }
            SqlBatchStep::Cancelled => {
                let rolled_back = conn.exec("ROLLBACK").await.is_ok();
                return Ok(sql_failed(
                    &request.import_id,
                    sink,
                    started,
                    done,
                    None,
                    "SQL import cancelled by user.".to_string(),
                    rolled_back,
                    true,
                ));
            }
            SqlBatchStep::Err { stmt_idx, message } => {
                let rolled_back = conn.exec("ROLLBACK").await.is_ok();
                return Ok(sql_failed(
                    &request.import_id,
                    sink,
                    started,
                    done,
                    Some(stmt_idx),
                    format!("Statement #{stmt_idx} failed: {message}"),
                    rolled_back,
                    false,
                ));
            }
        }
    }

    if let Err(err) = conn.exec("COMMIT").await {
        return Ok(sql_failed(
            &request.import_id,
            sink,
            started,
            done,
            None,
            format!("Failed to commit SQL import transaction: {err}"),
            false,
            false,
        ));
    }

    let duration_ms = elapsed_ms(started);
    sink.emit(ImportProgress::Finished {
        rows_imported: done,
        duration_ms,
    });
    Ok(ImportResultSummary {
        import_id: request.import_id.clone(),
        rows_imported: done,
        duration_ms,
        rolled_back: false,
        cancelled: false,
        failed_row: None,
        error: None,
    })
}

enum SqlBatchStep {
    Ok(u64),
    Cancelled,
    Err { stmt_idx: u64, message: String },
}

async fn run_sql_batch(
    conn: &mut SqlConn,
    batch: &[String],
    base_done: u64,
    timeout: Duration,
    cancel_token: &CancellationToken,
) -> SqlBatchStep {
    let fut = async {
        let mut count: u64 = 0;
        for stmt in batch {
            let idx = base_done.saturating_add(count).saturating_add(1);
            if let Err(msg) = conn.exec(stmt).await {
                return Err((idx, msg));
            }
            count = count.saturating_add(1);
        }
        Ok(count)
    };

    tokio::select! {
        biased;
        () = cancel_token.cancelled() => SqlBatchStep::Cancelled,
        res = tokio::time::timeout(timeout, fut) => match res {
            Ok(Ok(count)) => SqlBatchStep::Ok(count),
            Ok(Err((stmt_idx, message))) => SqlBatchStep::Err { stmt_idx, message },
            Err(_) => SqlBatchStep::Err {
                stmt_idx: base_done.saturating_add(1),
                message: format!("SQL import batch timed out after {}s.", timeout.as_secs()),
            },
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal helper for ImportResultSummary failure construction"
)]
fn sql_failed(
    import_id: &str,
    sink: &ImportProgressSink,
    started: Instant,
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
        import_id: import_id.to_string(),
        rows_imported: done,
        duration_ms: elapsed_ms(started),
        rolled_back,
        cancelled,
        failed_row,
        error: Some(error),
    }
}
