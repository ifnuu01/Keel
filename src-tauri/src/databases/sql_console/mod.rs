mod decode;
mod executor;
pub mod explain;
pub mod history;
mod parser;
pub mod script_runner;
mod sessions;

pub use decode::*;
pub use executor::*;
pub use explain::*;
pub use history::*;
pub use parser::*;
pub use script_runner::*;
pub use sessions::*;

use crate::contracts::DbCellValue;
use serde::{Deserialize, Serialize};

const MAX_PREVIEW_CHARS: usize = 280;

pub const DEFAULT_SQL_ROW_LIMIT: u32 = 1000;
pub const MAX_SQL_ROW_LIMIT: u32 = 10_000;
pub const DEFAULT_SQL_TIMEOUT_SECS: u64 = 30;
pub const MIN_SQL_TIMEOUT_SECS: u64 = 1;
pub const MAX_SQL_TIMEOUT_SECS: u64 = 300;
pub const MAX_RESULT_SETS: usize = 10;

/// Clamps a caller-supplied row limit into `[1, MAX_SQL_ROW_LIMIT]`.
pub fn clamp_row_limit(limit: Option<u32>) -> u32 {
    limit
        .unwrap_or(DEFAULT_SQL_ROW_LIMIT)
        .clamp(1, MAX_SQL_ROW_LIMIT)
}

/// Clamps a caller-supplied execution timeout into `[MIN_SQL_TIMEOUT_SECS, MAX_SQL_TIMEOUT_SECS]`.
pub fn clamp_timeout_secs(timeout_secs: Option<u64>) -> u64 {
    timeout_secs
        .unwrap_or(DEFAULT_SQL_TIMEOUT_SECS)
        .clamp(MIN_SQL_TIMEOUT_SECS, MAX_SQL_TIMEOUT_SECS)
}

/// Transaction wrapping mode for SQL Console execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TxMode {
    #[default]
    Auto,
    Transaction,
}

/// Isolated database context owned by a single SQL Console tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlTabSession {
    pub tab_id: String,
    pub conn_id: String,
    pub db_name: Option<String>,
}

/// Classification of high-risk SQL statements requiring explicit confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DestructiveSqlKind {
    Drop,
    Truncate,
    UnfilteredDelete,
    UnfilteredUpdate,
}

/// Guardrail warning returned before running destructive SQL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestructiveSqlWarning {
    pub kind: DestructiveSqlKind,
    pub reason: String,
    pub statement_preview: String,
}

/// Request payload for executing SQL inside an isolated tab session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlExecuteRequest {
    pub tab_id: String,
    pub connection_id: String,
    pub db_name: Option<String>,
    pub sql: String,
    #[serde(default)]
    pub confirmed_destructive: bool,
    #[serde(default)]
    pub row_limit: Option<u32>,
    #[serde(default)]
    pub tx_mode: TxMode,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Single row-returning statement result inside a multi-statement [`SqlExecuteResponse`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlStatementResult {
    pub statement_index: usize,
    pub statement_preview: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbCellValue>>,
    pub truncated: bool,
    pub affected_rows: Option<u64>,
    pub duration_ms: u64,
    pub message: Option<String>,
}

/// Execution result returned to the SQL Console tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlExecuteResponse {
    pub tab_id: String,
    pub active_db: Option<String>,
    pub switched_database: bool,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<DbCellValue>>,
    pub truncated: bool,
    pub row_limit: u32,
    pub affected_rows: Option<u64>,
    pub duration_ms: u64,
    pub message: Option<String>,
    pub error: Option<String>,
    pub requires_confirmation: bool,
    pub destructive_warning: Option<DestructiveSqlWarning>,
    #[serde(default)]
    pub results: Vec<SqlStatementResult>,
    #[serde(default)]
    pub results_truncated: bool,
}

#[cfg(test)]
mod tests;
