use super::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn make_line(seq: u64, msg: &str) -> LogLine {
    LogLine {
        seq,
        timestamp: None,
        stream: LogStreamKind::Stdout,
        severity: LogSeverity::Info,
        message: msg.to_string(),
    }
}

#[test]
fn ring_buffer_enforces_1000_line_bound_and_tracks_drops() {
    let mut ring = LogRingBuffer::new(MAX_LOG_RING_LINES);
    for seq in 1..=1_500u64 {
        ring.push(make_line(seq, &format!("line-{seq}")));
    }

    assert_eq!(ring.len(), MAX_LOG_RING_LINES);
    assert_eq!(ring.dropped_count(), 500);
    let snap = ring.snapshot();
    assert_eq!(snap.len(), 1_000);
    assert_eq!(snap.first().map(|l| l.seq), Some(501));
    assert_eq!(snap.last().map(|l| l.seq), Some(1_500));
}

#[test]
fn ring_buffer_clear_empties_entries_cleanly() {
    let mut ring = LogRingBuffer::new(10);
    for seq in 1..=12u64 {
        ring.push(make_line(seq, "hello"));
    }
    assert_eq!(ring.len(), 10);
    assert_eq!(ring.dropped_count(), 2);

    ring.clear();
    assert!(ring.is_empty());
    assert_eq!(ring.len(), 0);
}

#[test]
fn batcher_flushes_on_64_line_threshold_and_drains_remainder() {
    let mut batcher = LogBatcher::new(LOG_BATCH_MAX_LINES);
    let mut emitted_batches = 0usize;

    for seq in 1..=130u64 {
        if let Some(batch) = batcher.push(make_line(seq, "burst")) {
            assert_eq!(batch.len(), 64);
            emitted_batches += 1;
        }
    }

    assert_eq!(emitted_batches, 2);
    assert_eq!(batcher.pending_len(), 2);
    let remainder = batcher.drain();
    assert_eq!(remainder.len(), 2);
    assert!(batcher.is_empty());
}

#[test]
fn severity_parser_classifies_info_warn_error_and_ansi_lines() {
    assert_eq!(
        detect_log_severity(LogStreamKind::Stdout, "2026-12-02 INFO Server listening"),
        LogSeverity::Info
    );
    assert_eq!(
        detect_log_severity(
            LogStreamKind::Stdout,
            "\x1b[33mWARN\x1b[0m Slow query detected"
        ),
        LogSeverity::Warn
    );
    assert_eq!(
        detect_log_severity(
            LogStreamKind::Stdout,
            "\x1b[31m[ERROR]\x1b[0m Connection refused"
        ),
        LogSeverity::Error
    );
    assert_eq!(
        detect_log_severity(
            LogStreamKind::Stdout,
            r#"{"level":"warn","msg":"retrying"}"#
        ),
        LogSeverity::Warn
    );
    assert_eq!(
        detect_log_severity(
            LogStreamKind::Stderr,
            "INFO: PostgreSQL database system is ready"
        ),
        LogSeverity::Info
    );
    assert_eq!(
        detect_log_severity(
            LogStreamKind::Stderr,
            "Unhandled rejection at /app/index.js"
        ),
        LogSeverity::Error
    );
}

#[test]
fn docker_timestamp_parser_extracts_rfc3339_prefix() {
    let (ts, msg) =
        parse_docker_timestamp("2026-12-02T12:34:56.789012345Z INFO Ready on :8080\r\n");
    assert_eq!(ts.as_deref(), Some("2026-12-02T12:34:56.789012345Z"));
    assert_eq!(msg, "INFO Ready on :8080");

    let (no_ts, plain) = parse_docker_timestamp("plain log line without timestamp");
    assert!(no_ts.is_none());
    assert_eq!(plain, "plain log line without timestamp");
}

#[test]
fn shell_validation_and_error_classification() {
    assert_eq!(normalize_exec_shell(None).ok().as_deref(), Some("/bin/sh"));
    assert_eq!(
        normalize_exec_shell(Some("/bin/bash")).ok().as_deref(),
        Some("/bin/bash")
    );
    assert!(normalize_exec_shell(Some("/usr/bin/evil")).is_err());

    assert!(is_missing_shell_error(
            "OCI runtime exec failed: exec failed: unable to start container process: exec: \"/bin/sh\": stat /bin/sh: no such file or directory"
        ));
    assert!(is_container_not_running_error(
        "Container abc123 is not running"
    ));
    assert!(is_container_not_running_error("Container abc123 is paused"));
}

#[tokio::test]
async fn cancellation_token_tears_down_log_and_exec_tasks_with_zero_zombies() {
    let manager = LogsExecManager::new();
    let log_token = CancellationToken::new();
    let log_child = log_token.clone();
    let exec_token = CancellationToken::new();
    let exec_child = exec_token.clone();

    let (tx, _rx) = mpsc::channel::<Vec<u8>>(4);
    manager.register_log_session(
        "log-1".to_string(),
        log_token,
        Arc::new(Mutex::new(LogRingBuffer::default())),
    );
    manager.register_exec_session("exec-1".to_string(), "eid-1".to_string(), exec_token, tx);

    assert_eq!(manager.active_log_count(), 1);
    assert_eq!(manager.active_exec_count(), 1);

    let log_task = tokio::spawn(async move {
        log_child.cancelled().await;
        true
    });
    let exec_task = tokio::spawn(async move {
        exec_child.cancelled().await;
        true
    });

    manager.stop_all();

    assert_eq!(manager.active_log_count(), 0);
    assert_eq!(manager.active_exec_count(), 0);

    let log_res = tokio::time::timeout(Duration::from_secs(1), log_task).await;
    let exec_res = tokio::time::timeout(Duration::from_secs(1), exec_task).await;
    assert!(matches!(log_res, Ok(Ok(true))));
    assert!(matches!(exec_res, Ok(Ok(true))));
}

#[test]
fn severity_parser_prioritizes_mongodb_structured_json_severity() {
    assert_eq!(
        detect_log_severity(
            LogStreamKind::Stderr,
            r#"{"t":{"$date":"2026-12-06T09:18:28.582+00:00"},"s":"I","c":"EXECUTOR","msg":"no error here"}"#
        ),
        LogSeverity::Info
    );
    assert_eq!(
        detect_log_severity(
            LogStreamKind::Stdout,
            r#"{"s":"W","c":"STORAGE","msg":"slow disk"}"#
        ),
        LogSeverity::Warn
    );
    assert_eq!(
        detect_log_severity(
            LogStreamKind::Stdout,
            r#"{"s":"F","c":"CONTROL","msg":"fatal shutdown"}"#
        ),
        LogSeverity::Error
    );
}

#[test]
fn batcher_push_bounded_caps_burst_without_unbounded_growth() {
    let mut batcher = LogBatcher::new(LOG_BATCH_MAX_LINES);
    for seq in 1..=10_000u64 {
        batcher.push_bounded(make_line(seq, "spam"), MAX_LOG_RING_LINES);
    }

    assert_eq!(batcher.pending_len(), MAX_LOG_RING_LINES);
    let drained = batcher.drain();
    assert_eq!(drained.len(), MAX_LOG_RING_LINES);
    assert_eq!(drained.first().map(|l| l.seq), Some(9_001));
    assert_eq!(drained.last().map(|l| l.seq), Some(10_000));
}
