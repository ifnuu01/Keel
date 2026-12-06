use super::{ALLOWED_EXEC_SHELLS, DEFAULT_EXEC_SHELL, LOG_BATCH_MAX_LINES, MAX_LOG_RING_LINES};
use crate::contracts::{KeelError, KeelResult};
use crate::docker::client::map_bollard_error;
use bollard::container::LogOutput;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogSeverity {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogStreamKind {
    Stdout,
    Stderr,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogLine {
    pub seq: u64,
    pub timestamp: Option<String>,
    pub stream: LogStreamKind,
    pub severity: LogSeverity,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogBatchEvent {
    pub session_id: String,
    pub container_id: String,
    pub lines: Vec<LogLine>,
    pub dropped_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogStreamStatusEvent {
    pub session_id: String,
    pub container_id: String,
    pub status: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartLogsResponse {
    pub session_id: String,
    pub container_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecSessionInfo {
    pub session_id: String,
    pub exec_id: String,
    pub container_id: String,
    pub shell: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecOutputEvent {
    pub session_id: String,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecStatusEvent {
    pub session_id: String,
    pub container_id: String,
    pub status: String,
    pub message: Option<String>,
    pub code: Option<String>,
}

// ============================================================================
// Bounded 1,000-Line Ring Buffer & 50ms / 64-Line Batcher
// ============================================================================

/// Fixed-capacity ring buffer that drops the oldest lines once capacity is reached.
#[derive(Debug, Clone)]
pub struct LogRingBuffer {
    capacity: usize,
    entries: VecDeque<LogLine>,
    dropped_count: u64,
}

impl Default for LogRingBuffer {
    fn default() -> Self {
        Self::new(MAX_LOG_RING_LINES)
    }
}

impl LogRingBuffer {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            entries: VecDeque::with_capacity(cap),
            dropped_count: 0,
        }
    }

    pub fn push(&mut self, line: LogLine) {
        if self.entries.len() >= self.capacity {
            let _ = self.entries.pop_front();
            self.dropped_count = self.dropped_count.saturating_add(1);
        }
        self.entries.push_back(line);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped_count
    }

    pub fn snapshot(&self) -> Vec<LogLine> {
        self.entries.iter().cloned().collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Accumulates log lines up to `max_batch` (default 64) or bounded timer flushes.
#[derive(Debug, Clone)]
pub struct LogBatcher {
    max_batch: usize,
    pending: VecDeque<LogLine>,
}

impl Default for LogBatcher {
    fn default() -> Self {
        Self::new(LOG_BATCH_MAX_LINES)
    }
}

impl LogBatcher {
    pub fn new(max_batch: usize) -> Self {
        let cap = max_batch.max(1);
        Self {
            max_batch: cap,
            pending: VecDeque::with_capacity(cap),
        }
    }

    /// Pushes a line and returns `Some(batch)` immediately if the batch reached `max_batch`.
    pub fn push(&mut self, line: LogLine) -> Option<Vec<LogLine>> {
        self.pending.push_back(line);
        if self.pending.len() >= self.max_batch {
            Some(self.drain())
        } else {
            None
        }
    }

    /// Buffers up to `max_pending` lines between timer flushes, dropping the oldest queued line
    /// when a burst overflows so high-volume live streams never flood IPC or RAM.
    pub fn push_bounded(&mut self, line: LogLine, max_pending: usize) {
        let cap = max_pending.max(1);
        while self.pending.len() >= cap {
            let _ = self.pending.pop_front();
        }
        self.pending.push_back(line);
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn drain(&mut self) -> Vec<LogLine> {
        std::mem::replace(&mut self.pending, VecDeque::with_capacity(self.max_batch))
            .into_iter()
            .collect()
    }
}

// ============================================================================
// Log Parsing, ANSI Stripping & Severity Classification
// ============================================================================

/// Strips ANSI CSI/OSC escape sequences so severity matching is unaffected by terminal colors.
pub fn strip_ansi_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let _ = chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(ch);
        }
    }

    out
}

/// Splits Docker's optional RFC3339 timestamp prefix (`2026-12-02T12:34:56.123456789Z msg`).
pub fn parse_docker_timestamp(raw_line: &str) -> (Option<String>, String) {
    let trimmed = raw_line.trim_end_matches(&['\r', '\n'][..]);
    if let Some((first, rest)) = trimmed.split_once(' ') {
        if looks_like_rfc3339_timestamp(first) {
            return (Some(first.to_string()), rest.to_string());
        }
    }
    (None, trimmed.to_string())
}

pub(super) fn looks_like_rfc3339_timestamp(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.len() < 20 {
        return false;
    }
    bytes[4] == b'-'
        && bytes[7] == b'-'
        && (bytes[10] == b'T' || bytes[10] == b't')
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[0..4].iter().all(u8::is_ascii_digit)
}

/// Detects `Info`, `Warn`, or `Error` severity from log text and stream origin.
pub fn detect_log_severity(stream: LogStreamKind, message: &str) -> LogSeverity {
    let clean = strip_ansi_codes(message);
    let upper = clean.to_ascii_uppercase();

    // MongoDB structured JSON logs encode severity in `"s":"I"|"W"|"E"|"F"|"D1".."D5"`.
    // Inspect that field first so nested JSON messages mentioning "error" stay Info.
    if contains_any_substr(
        &upper,
        &["\"S\":\"E\"", "\"S\": \"E\"", "\"S\":\"F\"", "\"S\": \"F\""],
    ) {
        return LogSeverity::Error;
    }
    if contains_any_substr(&upper, &["\"S\":\"W\"", "\"S\": \"W\""]) {
        return LogSeverity::Warn;
    }
    if contains_any_substr(
        &upper,
        &["\"S\":\"I\"", "\"S\": \"I\"", "\"S\":\"D", "\"S\": \"D"],
    ) {
        return LogSeverity::Info;
    }

    // Structured JSON / key=value markers first (most specific)
    if contains_any_substr(
        &upper,
        &[
            "\"LEVEL\":\"ERROR\"",
            "\"LEVEL\": \"ERROR\"",
            "\"LEVEL\":\"FATAL\"",
            "\"LEVEL\": \"FATAL\"",
            "\"LEVEL\":\"CRITICAL\"",
            "\"LVL\":\"ERROR\"",
            "LEVEL=ERROR",
            "LEVEL=FATAL",
            "LEVEL=CRIT",
        ],
    ) {
        return LogSeverity::Error;
    }
    if contains_any_substr(
        &upper,
        &[
            "\"LEVEL\":\"WARN\"",
            "\"LEVEL\": \"WARN\"",
            "\"LEVEL\":\"WARNING\"",
            "\"LEVEL\": \"WARNING\"",
            "\"LVL\":\"WARN\"",
            "LEVEL=WARN",
            "LEVEL=WARNING",
        ],
    ) {
        return LogSeverity::Warn;
    }
    if contains_any_substr(
        &upper,
        &[
            "\"LEVEL\":\"INFO\"",
            "\"LEVEL\": \"INFO\"",
            "\"LEVEL\":\"DEBUG\"",
            "\"LEVEL\":\"TRACE\"",
            "\"LVL\":\"INFO\"",
            "LEVEL=INFO",
            "LEVEL=DEBUG",
        ],
    ) {
        return LogSeverity::Info;
    }

    // Token-based severity detection
    for token in upper.split(|c: char| !c.is_ascii_alphanumeric()) {
        match token {
            "ERROR" | "ERR" | "FATAL" | "PANIC" | "CRITICAL" | "CRIT" | "EMERG" | "ALERT"
            | "EXCEPTION" | "TRACEBACK" => return LogSeverity::Error,
            "WARN" | "WARNING" => return LogSeverity::Warn,
            "INFO" | "DEBUG" | "TRACE" | "NOTICE" => return LogSeverity::Info,
            _ => {}
        }
    }

    // Bracketed short severity forms like `[E]` or `[W]`
    if upper.contains("[E]") || upper.contains("[ERR]") {
        return LogSeverity::Error;
    }
    if upper.contains("[W]") || upper.contains("[WRN]") {
        return LogSeverity::Warn;
    }
    if upper.contains("[I]") || upper.contains("[INF]") {
        return LogSeverity::Info;
    }

    // Default fallback: stderr lines without an explicit info/warn marker surface as Error
    match stream {
        LogStreamKind::Stderr => LogSeverity::Error,
        LogStreamKind::Stdout | LogStreamKind::System => LogSeverity::Info,
    }
}

pub(super) fn contains_any_substr(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Validates and normalizes the requested interactive shell binary.
pub fn normalize_exec_shell(shell: Option<&str>) -> KeelResult<String> {
    let candidate = shell.map(str::trim).filter(|s| !s.is_empty());
    let chosen = candidate.unwrap_or(DEFAULT_EXEC_SHELL);
    if ALLOWED_EXEC_SHELLS.contains(&chosen) {
        Ok(chosen.to_string())
    } else {
        Err(KeelError::new(
            "INVALID_SHELL",
            format!("Unsupported shell '{chosen}'. Use /bin/sh or /bin/bash."),
        ))
    }
}

/// Detects whether a Docker error or PTY output indicates a missing shell binary (e.g. distroless).
pub fn is_missing_shell_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("executable file not found")
        || lower.contains("no such file or directory")
        || lower.contains("oci runtime exec failed")
        || lower.contains("stat /bin/sh")
        || lower.contains("stat /bin/bash")
        || lower.contains("not found in $path")
}

/// Detects whether a Docker error indicates a stopped or paused container.
pub fn is_container_not_running_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("is not running")
        || lower.contains("is paused")
        || lower.contains("container is restarting")
}

/// Maps Docker exec errors into clear, actionable [`KeelError`] codes.
pub fn map_exec_error(operation: &str, err: bollard::errors::Error) -> KeelError {
    let raw = err.to_string();
    if is_missing_shell_error(&raw) {
        return KeelError::with_detail(
            "SHELL_NOT_FOUND",
            "Shell binary not found in container",
            raw,
        );
    }
    if is_container_not_running_error(&raw) {
        return KeelError::with_detail(
            "CONTAINER_NOT_RUNNING",
            "Container is not running. Start the container or view Logs instead.",
            raw,
        );
    }
    map_bollard_error(operation, err)
}

pub(super) fn split_log_chunk(
    output: LogOutput,
    seq_counter: &mut u64,
    ring: &Arc<Mutex<LogRingBuffer>>,
) -> Vec<LogLine> {
    let (stream, raw_bytes) = match output {
        LogOutput::StdOut { message } | LogOutput::StdIn { message } => {
            (LogStreamKind::Stdout, message)
        }
        LogOutput::StdErr { message } => (LogStreamKind::Stderr, message),
        LogOutput::Console { message } => (LogStreamKind::System, message),
    };

    let text = String::from_utf8_lossy(raw_bytes.as_ref());
    let mut produced = Vec::new();

    for raw_line in text.split('\n') {
        let stripped = raw_line.trim_end_matches('\r');
        if stripped.is_empty() {
            continue;
        }
        *seq_counter = seq_counter.saturating_add(1);
        let (timestamp, message) = parse_docker_timestamp(stripped);
        let severity = detect_log_severity(stream, &message);
        let entry = LogLine {
            seq: *seq_counter,
            timestamp,
            stream,
            severity,
            message,
        };
        if let Ok(mut guard) = ring.lock() {
            guard.push(entry.clone());
        }
        produced.push(entry);
    }

    produced
}
