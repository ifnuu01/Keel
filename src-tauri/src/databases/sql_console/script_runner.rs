use super::executor::{build_cancel_target, is_connection_fatal_error, resolve_pool_for_tab};
use super::sessions::{normalize_optional_db, send_server_side_cancel, ActiveCancelHandle};
use super::{detect_destructive_sql, split_sql_statements, DestructiveSqlWarning};
use crate::contracts::{KeelError, KeelResult};
use crate::databases::schema_crud::ActiveDbPool;
use crate::databases::DatabaseManager;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tauri::ipc::Channel;
use tokio_util::sync::CancellationToken;

pub const DEFAULT_SCRIPT_BATCH_SIZE: u32 = 500;
pub const MAX_SCRIPT_BATCH_SIZE: u32 = 2_000;
pub const DEFAULT_BATCH_TIMEOUT_SECS: u64 = 30;
pub const MIN_BATCH_TIMEOUT_SECS: u64 = 1;
pub const MAX_BATCH_TIMEOUT_SECS: u64 = 300;
pub const MAX_SINGLE_STATEMENT_BYTES: usize = 16 * 1024 * 1024;
const PROGRESS_THROTTLE_MS: u64 = 50;

/// Transaction commit strategy for batched SQL script execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ScriptCommitMode {
    /// Wrap the entire script in a single transaction; roll back all changes on error or cancel.
    #[default]
    Atomic,
    /// Commit every `statements` statements; roll back the current uncommitted batch on error or cancel.
    CommitEvery { statements: u32 },
}

/// Ordered progress event emitted during batched script execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum ScriptProgress {
    Started {
        total: u64,
    },
    Batch {
        done: u64,
        total: u64,
        #[serde(rename = "affectedRows")]
        affected_rows: u64,
    },
    Finished {
        #[serde(rename = "statementCount")]
        statement_count: u64,
        #[serde(rename = "affectedRows")]
        affected_rows: u64,
        #[serde(rename = "durationMs")]
        duration_ms: u64,
    },
    Failed {
        done: u64,
        total: u64,
        #[serde(rename = "failedStatementIndex")]
        failed_statement_index: Option<u64>,
        error: String,
        #[serde(rename = "rolledBack")]
        rolled_back: bool,
    },
}

/// Request payload for executing a multi-statement SQL script in batches with live progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptRunRequest {
    pub tab_id: String,
    pub connection_id: String,
    pub db_name: Option<String>,
    pub sql: String,
    #[serde(default)]
    pub confirmed_destructive: bool,
    #[serde(default)]
    pub commit_mode: ScriptCommitMode,
    #[serde(default)]
    pub batch_size: Option<u32>,
    #[serde(default)]
    pub batch_timeout_secs: Option<u64>,
}

/// Structured summary returned once a batched SQL script finishes, fails, or is cancelled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptRunSummary {
    pub tab_id: String,
    pub active_db: Option<String>,
    pub statement_count: u64,
    pub executed_statements: u64,
    pub affected_rows: u64,
    pub duration_ms: u64,
    pub rolled_back: bool,
    pub cancelled: bool,
    pub failed_statement_index: Option<u64>,
    pub error: Option<String>,
    pub requires_confirmation: bool,
    pub destructive_warning: Option<DestructiveSqlWarning>,
}

/// Destination for `ScriptProgress` events (Tauri IPC channel in production, collector in tests).
pub enum ScriptProgressSink {
    Channel(Channel<ScriptProgress>),
    Collector(Arc<StdMutex<Vec<ScriptProgress>>>),
    Noop,
}

impl ScriptProgressSink {
    pub fn emit(&self, event: ScriptProgress) {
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

/// Throttles high-frequency `Batch` progress events so the UI is not flooded.
pub struct ProgressThrottle {
    interval: Duration,
    last_sent: Option<Instant>,
}

impl ProgressThrottle {
    pub fn new(interval_ms: u64) -> Self {
        Self {
            interval: Duration::from_millis(interval_ms),
            last_sent: None,
        }
    }

    pub fn should_emit(&mut self, force: bool) -> bool {
        if force {
            self.last_sent = Some(Instant::now());
            return true;
        }
        match self.last_sent {
            None => {
                self.last_sent = Some(Instant::now());
                true
            }
            Some(prev) if prev.elapsed() >= self.interval => {
                self.last_sent = Some(Instant::now());
                true
            }
            Some(_) => false,
        }
    }
}

/// Execution options for [`run_statements_batched`].
#[derive(Debug, Clone, Copy)]
pub struct ScriptBatchOptions {
    pub commit_mode: ScriptCommitMode,
    pub batch_size: usize,
    pub batch_timeout: Duration,
}

impl ScriptBatchOptions {
    pub fn from_request(
        commit_mode: ScriptCommitMode,
        batch_size: Option<u32>,
        batch_timeout_secs: Option<u64>,
    ) -> Self {
        let clamped_batch = batch_size
            .unwrap_or(DEFAULT_SCRIPT_BATCH_SIZE)
            .clamp(1, MAX_SCRIPT_BATCH_SIZE);
        let clamped_timeout = batch_timeout_secs
            .unwrap_or(DEFAULT_BATCH_TIMEOUT_SECS)
            .clamp(MIN_BATCH_TIMEOUT_SECS, MAX_BATCH_TIMEOUT_SECS);
        let normalized_mode = match commit_mode {
            ScriptCommitMode::Atomic => ScriptCommitMode::Atomic,
            ScriptCommitMode::CommitEvery { statements } => ScriptCommitMode::CommitEvery {
                statements: statements.max(1),
            },
        };
        Self {
            commit_mode: normalized_mode,
            batch_size: usize::try_from(clamped_batch).unwrap_or(500),
            batch_timeout: Duration::from_secs(clamped_timeout),
        }
    }
}

/// Splits a statement slice into bounded chunks of `batch_size`.
pub fn split_into_batches<T>(items: &[T], batch_size: usize) -> Vec<&[T]> {
    let size = batch_size.max(1);
    items.chunks(size).collect()
}

/// Executes a SQL script in batches inside a tab session, streaming progress over `on_progress`.
pub async fn run_sql_script_in_tab(
    manager: &DatabaseManager,
    request: ScriptRunRequest,
    on_progress: Channel<ScriptProgress>,
) -> KeelResult<ScriptRunSummary> {
    let started = Instant::now();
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

    let statements = split_sql_statements(&request.sql);
    if statements.is_empty() {
        return Ok(ScriptRunSummary {
            tab_id,
            active_db: current_session.db_name,
            statement_count: 0,
            executed_statements: 0,
            affected_rows: 0,
            duration_ms: elapsed_ms(started),
            rolled_back: false,
            cancelled: false,
            failed_statement_index: None,
            error: None,
            requires_confirmation: false,
            destructive_warning: None,
        });
    }

    validate_statement_sizes(&statements)?;

    if !request.confirmed_destructive {
        if let Some(warning) = detect_destructive_sql(&request.sql) {
            return Ok(ScriptRunSummary {
                tab_id,
                active_db: current_session.db_name,
                statement_count: u64::try_from(statements.len()).unwrap_or(u64::MAX),
                executed_statements: 0,
                affected_rows: 0,
                duration_ms: elapsed_ms(started),
                rolled_back: false,
                cancelled: false,
                failed_statement_index: None,
                error: None,
                requires_confirmation: true,
                destructive_warning: Some(warning),
            });
        }
    }

    let pool = resolve_pool_for_tab(
        manager,
        &request.connection_id,
        current_session.db_name.as_deref(),
    )
    .await?;

    let cancel_token = CancellationToken::new();
    let cancel_target = build_cancel_target(&pool, None);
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

    let opts = ScriptBatchOptions::from_request(
        request.commit_mode,
        request.batch_size,
        request.batch_timeout_secs,
    );
    let sink = ScriptProgressSink::Channel(on_progress);
    let outcome = run_statements_batched(&pool, &statements, opts, &cancel_token, &sink).await;

    manager.sql_sessions.clear_cancel(&tab_id).await;
    if outcome.timed_out {
        send_server_side_cancel(&cancel_target).await;
    }

    Ok(ScriptRunSummary {
        tab_id,
        active_db: current_session.db_name,
        statement_count: outcome.statement_count,
        executed_statements: outcome.executed_statements,
        affected_rows: outcome.affected_rows,
        duration_ms: outcome.duration_ms,
        rolled_back: outcome.rolled_back,
        cancelled: outcome.cancelled,
        failed_statement_index: outcome.failed_statement_index,
        error: outcome.error,
        requires_confirmation: false,
        destructive_warning: None,
    })
}

/// Validates that no individual statement exceeds [`MAX_SINGLE_STATEMENT_BYTES`].
pub fn validate_statement_sizes(statements: &[String]) -> KeelResult<()> {
    for (idx, stmt) in statements.iter().enumerate() {
        if stmt.len() > MAX_SINGLE_STATEMENT_BYTES {
            let stmt_num = idx.saturating_add(1);
            return Err(KeelError::new(
                "SQL_STATEMENT_TOO_LARGE",
                format!(
                    "Statement #{stmt_num} exceeds the maximum allowed size of {} MiB.",
                    MAX_SINGLE_STATEMENT_BYTES / (1024 * 1024)
                ),
            ));
        }
    }
    Ok(())
}

/// Internal outcome of batched script execution (testable directly on an in-memory pool).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchedRunOutcome {
    pub statement_count: u64,
    pub executed_statements: u64,
    pub affected_rows: u64,
    pub duration_ms: u64,
    pub rolled_back: bool,
    pub cancelled: bool,
    pub timed_out: bool,
    pub failed_statement_index: Option<u64>,
    pub error: Option<String>,
}

enum BatchConn {
    Postgres(sqlx::pool::PoolConnection<sqlx::Postgres>),
    Mysql(sqlx::pool::PoolConnection<sqlx::MySql>),
    Sqlite(sqlx::pool::PoolConnection<sqlx::Sqlite>),
}

impl BatchConn {
    async fn acquire(pool: &ActiveDbPool) -> KeelResult<Self> {
        match pool {
            ActiveDbPool::Postgres(pg) => pg.acquire().await.map(Self::Postgres).map_err(|err| {
                KeelError::with_detail(
                    "DB_CONNECT_FAILED",
                    "Failed to acquire PostgreSQL connection for script runner.",
                    err.to_string(),
                )
            }),
            ActiveDbPool::Mysql(my) => my.acquire().await.map(Self::Mysql).map_err(|err| {
                KeelError::with_detail(
                    "DB_CONNECT_FAILED",
                    "Failed to acquire MySQL connection for script runner.",
                    err.to_string(),
                )
            }),
            ActiveDbPool::Sqlite(sq) => sq.acquire().await.map(Self::Sqlite).map_err(|err| {
                KeelError::with_detail(
                    "DB_CONNECT_FAILED",
                    "Failed to acquire SQLite connection for script runner.",
                    err.to_string(),
                )
            }),
            ActiveDbPool::Redis(_) | ActiveDbPool::Mongodb(_) => Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "Batched SQL script runner is not supported on Redis or MongoDB connections.",
            )),
            ActiveDbPool::Libsql(_) => Err(KeelError::new(
                "DB_UNSUPPORTED_ENGINE",
                "libSQL scripts run through the Hrana HTTP batch executor.",
            )),
        }
    }

    async fn exec_one(&mut self, sql: &str) -> Result<u64, (String, bool)> {
        let res = match self {
            Self::Postgres(conn) => sqlx::query(sql)
                .execute(&mut **conn)
                .await
                .map(|r| r.rows_affected()),
            // Text protocol: BEGIN, LOCK TABLES, CREATE TRIGGER and others cannot be prepared.
            Self::Mysql(conn) => sqlx::Executor::execute(&mut **conn, sql)
                .await
                .map(|r| r.rows_affected()),
            Self::Sqlite(conn) => sqlx::query(sql)
                .execute(&mut **conn)
                .await
                .map(|r| r.rows_affected()),
        };
        res.map_err(|err| (err.to_string(), is_connection_fatal_error(&err)))
    }
}

async fn run_libsql_batched(
    client: &crate::databases::libsql_http::LibsqlClient,
    statements: &[String],
    opts: &ScriptBatchOptions,
    cancel_token: &CancellationToken,
    sink: &ScriptProgressSink,
    started: Instant,
) -> BatchedRunOutcome {
    let total = u64::try_from(statements.len()).unwrap_or(u64::MAX);
    sink.emit(ScriptProgress::Started { total });

    let chunk_len = match opts.commit_mode {
        ScriptCommitMode::Atomic => statements.len().max(1),
        ScriptCommitMode::CommitEvery { statements: every } => {
            usize::try_from(every).unwrap_or(usize::MAX).max(1)
        }
    };

    let mut done: u64 = 0;
    let mut total_affected: u64 = 0;
    let mut throttle = ProgressThrottle::new(PROGRESS_THROTTLE_MS);

    for chunk in statements.chunks(chunk_len) {
        if cancel_token.is_cancelled() {
            let err_text = "Script cancelled by user.".to_string();
            sink.emit(ScriptProgress::Failed {
                done,
                total,
                failed_statement_index: None,
                error: err_text.clone(),
                rolled_back: false,
            });
            return failed_outcome(
                total,
                done,
                total_affected,
                started,
                false,
                true,
                false,
                None,
                err_text,
            );
        }

        let items: Vec<(String, Vec<crate::contracts::DbCellValue>)> =
            chunk.iter().map(|sql| (sql.clone(), Vec::new())).collect();
        let res = tokio::select! {
            biased;
            () = cancel_token.cancelled() => None,
            timed = tokio::time::timeout(opts.batch_timeout, client.execute_batch(&items, true)) => Some(timed),
        };

        match res {
            None => {
                let err_text = "Script cancelled by user.".to_string();
                sink.emit(ScriptProgress::Failed {
                    done,
                    total,
                    failed_statement_index: None,
                    error: err_text.clone(),
                    rolled_back: false,
                });
                return failed_outcome(
                    total,
                    done,
                    total_affected,
                    started,
                    false,
                    true,
                    false,
                    None,
                    err_text,
                );
            }
            Some(Err(_)) => {
                let err_text = format!(
                    "Batch timed out after {}s at statement #{}.",
                    opts.batch_timeout.as_secs(),
                    done.saturating_add(1)
                );
                sink.emit(ScriptProgress::Failed {
                    done,
                    total,
                    failed_statement_index: Some(done.saturating_add(1)),
                    error: err_text.clone(),
                    rolled_back: false,
                });
                return failed_outcome(
                    total,
                    done,
                    total_affected,
                    started,
                    false,
                    false,
                    true,
                    Some(done.saturating_add(1)),
                    err_text,
                );
            }
            Some(Ok(Ok(results))) => {
                let chunk_count = u64::try_from(chunk.len()).unwrap_or(0);
                done = done.saturating_add(chunk_count);
                for r in results {
                    total_affected = total_affected.saturating_add(r.affected_row_count);
                }
                if throttle.should_emit(done >= total) {
                    sink.emit(ScriptProgress::Batch {
                        done,
                        total,
                        affected_rows: total_affected,
                    });
                }
            }
            Some(Ok(Err(err))) => {
                let detail_msg = err.detail.unwrap_or(err.message);
                let err_text = format!(
                    "Batch failed near statement #{}: {detail_msg} (transaction rolled back)",
                    done.saturating_add(1)
                );
                sink.emit(ScriptProgress::Failed {
                    done,
                    total,
                    failed_statement_index: Some(done.saturating_add(1)),
                    error: err_text.clone(),
                    rolled_back: true,
                });
                return failed_outcome(
                    total,
                    done,
                    total_affected,
                    started,
                    true,
                    false,
                    false,
                    Some(done.saturating_add(1)),
                    err_text,
                );
            }
        }
    }

    let duration_ms = elapsed_ms(started);
    sink.emit(ScriptProgress::Finished {
        statement_count: total,
        affected_rows: total_affected,
        duration_ms,
    });
    BatchedRunOutcome {
        statement_count: total,
        executed_statements: done,
        affected_rows: total_affected,
        duration_ms,
        rolled_back: false,
        cancelled: false,
        timed_out: false,
        failed_statement_index: None,
        error: None,
    }
}

/// Runs `statements` in batches on `pool` with transaction management, per-batch timeouts,
/// cooperative cancellation, and throttled progress reporting.
pub async fn run_statements_batched(
    pool: &ActiveDbPool,
    statements: &[String],
    opts: ScriptBatchOptions,
    cancel_token: &CancellationToken,
    sink: &ScriptProgressSink,
) -> BatchedRunOutcome {
    let started = Instant::now();
    if let ActiveDbPool::Libsql(client) = pool {
        return run_libsql_batched(client, statements, &opts, cancel_token, sink, started).await;
    }
    let total = u64::try_from(statements.len()).unwrap_or(u64::MAX);

    let mut conn = match BatchConn::acquire(pool).await {
        Ok(c) => c,
        Err(err) => {
            let msg = match err.detail {
                Some(d) => format!("{}: {d}", err.message),
                None => err.message,
            };
            sink.emit(ScriptProgress::Failed {
                done: 0,
                total,
                failed_statement_index: None,
                error: msg.clone(),
                rolled_back: false,
            });
            return failed_outcome(total, 0, 0, started, false, false, false, None, msg);
        }
    };

    sink.emit(ScriptProgress::Started { total });

    if let Err((msg, _)) = conn.exec_one("BEGIN").await {
        let err_text = format!("Failed to start transaction: {msg}");
        sink.emit(ScriptProgress::Failed {
            done: 0,
            total,
            failed_statement_index: None,
            error: err_text.clone(),
            rolled_back: false,
        });
        return failed_outcome(total, 0, 0, started, false, false, false, None, err_text);
    }

    let mut done: u64 = 0;
    let mut total_affected: u64 = 0;
    let mut since_commit: u32 = 0;
    let mut throttle = ProgressThrottle::new(PROGRESS_THROTTLE_MS);
    let batches = split_into_batches(statements, opts.batch_size);

    for batch in batches {
        if cancel_token.is_cancelled() {
            let rolled_back = conn.exec_one("ROLLBACK").await.is_ok();
            let err_text = "Script cancelled by user.".to_string();
            sink.emit(ScriptProgress::Failed {
                done,
                total,
                failed_statement_index: None,
                error: err_text.clone(),
                rolled_back,
            });
            return failed_outcome(
                total,
                done,
                total_affected,
                started,
                rolled_back,
                true,
                false,
                None,
                err_text,
            );
        }

        let batch_fut = execute_batch_slice(&mut conn, batch, done);
        let batch_res = tokio::select! {
            biased;
            () = cancel_token.cancelled() => BatchStep::Cancelled,
            timed = tokio::time::timeout(opts.batch_timeout, batch_fut) => {
                match timed {
                    Ok(Ok(stats)) => BatchStep::Ok(stats),
                    Ok(Err(err)) => BatchStep::Err(err),
                    Err(_) => BatchStep::TimedOut,
                }
            }
        };

        match batch_res {
            BatchStep::Ok(stats) => {
                done = done.saturating_add(stats.executed);
                total_affected = total_affected.saturating_add(stats.affected);
                since_commit =
                    since_commit.saturating_add(u32::try_from(stats.executed).unwrap_or(u32::MAX));

                if let ScriptCommitMode::CommitEvery { statements: every } = opts.commit_mode {
                    if since_commit >= every && done < total {
                        if let Err((msg, _)) = conn.exec_one("COMMIT").await {
                            let err_text = format!("Failed to commit batch: {msg}");
                            sink.emit(ScriptProgress::Failed {
                                done,
                                total,
                                failed_statement_index: Some(done),
                                error: err_text.clone(),
                                rolled_back: false,
                            });
                            return failed_outcome(
                                total,
                                done,
                                total_affected,
                                started,
                                false,
                                false,
                                false,
                                Some(done),
                                err_text,
                            );
                        }
                        if let Err((msg, _)) = conn.exec_one("BEGIN").await {
                            let err_text = format!("Failed to start next batch transaction: {msg}");
                            sink.emit(ScriptProgress::Failed {
                                done,
                                total,
                                failed_statement_index: None,
                                error: err_text.clone(),
                                rolled_back: false,
                            });
                            return failed_outcome(
                                total,
                                done,
                                total_affected,
                                started,
                                false,
                                false,
                                false,
                                None,
                                err_text,
                            );
                        }
                        since_commit = 0;
                    }
                }

                if throttle.should_emit(done >= total) {
                    sink.emit(ScriptProgress::Batch {
                        done,
                        total,
                        affected_rows: total_affected,
                    });
                }
            }
            BatchStep::Cancelled => {
                let rolled_back = conn.exec_one("ROLLBACK").await.is_ok();
                let err_text = "Script cancelled by user.".to_string();
                sink.emit(ScriptProgress::Failed {
                    done,
                    total,
                    failed_statement_index: None,
                    error: err_text.clone(),
                    rolled_back,
                });
                return failed_outcome(
                    total,
                    done,
                    total_affected,
                    started,
                    rolled_back,
                    true,
                    false,
                    None,
                    err_text,
                );
            }
            BatchStep::TimedOut => {
                let rolled_back = conn.exec_one("ROLLBACK").await.is_ok();
                let err_text = format!(
                    "Batch timed out after {}s at statement #{}.",
                    opts.batch_timeout.as_secs(),
                    done.saturating_add(1)
                );
                sink.emit(ScriptProgress::Failed {
                    done,
                    total,
                    failed_statement_index: Some(done.saturating_add(1)),
                    error: err_text.clone(),
                    rolled_back,
                });
                return failed_outcome(
                    total,
                    done,
                    total_affected,
                    started,
                    rolled_back,
                    false,
                    true,
                    Some(done.saturating_add(1)),
                    err_text,
                );
            }
            BatchStep::Err(err) => {
                let rolled_back = if err.fatal {
                    false
                } else {
                    conn.exec_one("ROLLBACK").await.is_ok()
                };
                let rollback_note = if rolled_back {
                    " (transaction rolled back)"
                } else {
                    ""
                };
                let err_text = format!(
                    "Statement #{} failed: {}{rollback_note}",
                    err.statement_index, err.message
                );
                sink.emit(ScriptProgress::Failed {
                    done: err.executed_before_failure,
                    total,
                    failed_statement_index: Some(err.statement_index),
                    error: err_text.clone(),
                    rolled_back,
                });
                return failed_outcome(
                    total,
                    err.executed_before_failure,
                    total_affected.saturating_add(err.affected_before_failure),
                    started,
                    rolled_back,
                    false,
                    false,
                    Some(err.statement_index),
                    err_text,
                );
            }
        }
    }

    if let Err((msg, _)) = conn.exec_one("COMMIT").await {
        let err_text = format!("Failed to commit transaction: {msg}");
        sink.emit(ScriptProgress::Failed {
            done,
            total,
            failed_statement_index: None,
            error: err_text.clone(),
            rolled_back: false,
        });
        return failed_outcome(
            total,
            done,
            total_affected,
            started,
            false,
            false,
            false,
            None,
            err_text,
        );
    }

    let duration_ms = elapsed_ms(started);
    sink.emit(ScriptProgress::Finished {
        statement_count: total,
        affected_rows: total_affected,
        duration_ms,
    });

    BatchedRunOutcome {
        statement_count: total,
        executed_statements: done,
        affected_rows: total_affected,
        duration_ms,
        rolled_back: false,
        cancelled: false,
        timed_out: false,
        failed_statement_index: None,
        error: None,
    }
}

struct BatchStats {
    executed: u64,
    affected: u64,
}

struct BatchError {
    statement_index: u64,
    executed_before_failure: u64,
    affected_before_failure: u64,
    message: String,
    fatal: bool,
}

enum BatchStep {
    Ok(BatchStats),
    Cancelled,
    TimedOut,
    Err(BatchError),
}

async fn execute_batch_slice(
    conn: &mut BatchConn,
    batch: &[String],
    base_done: u64,
) -> Result<BatchStats, BatchError> {
    let mut executed: u64 = 0;
    let mut affected: u64 = 0;

    for stmt in batch {
        let stmt_index = base_done.saturating_add(executed).saturating_add(1);
        match conn.exec_one(stmt).await {
            Ok(rows) => {
                executed = executed.saturating_add(1);
                affected = affected.saturating_add(rows);
            }
            Err((message, fatal)) => {
                return Err(BatchError {
                    statement_index: stmt_index,
                    executed_before_failure: base_done.saturating_add(executed),
                    affected_before_failure: affected,
                    message,
                    fatal,
                });
            }
        }
    }

    Ok(BatchStats { executed, affected })
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal constructor for BatchedRunOutcome error states"
)]
fn failed_outcome(
    statement_count: u64,
    executed_statements: u64,
    affected_rows: u64,
    started: Instant,
    rolled_back: bool,
    cancelled: bool,
    timed_out: bool,
    failed_statement_index: Option<u64>,
    error: String,
) -> BatchedRunOutcome {
    BatchedRunOutcome {
        statement_count,
        executed_statements,
        affected_rows,
        duration_ms: elapsed_ms(started),
        rolled_back,
        cancelled,
        timed_out,
        failed_statement_index,
        error: Some(error),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
