use super::{
    is_missing_shell_error, map_exec_error, normalize_exec_shell, split_log_chunk, ExecOutputEvent,
    ExecSessionInfo, ExecStatusEvent, LogBatchEvent, LogBatcher, LogLine, LogRingBuffer,
    LogStreamStatusEvent, StartLogsResponse, CONTAINER_LOGS_EVENT, CONTAINER_LOGS_STATUS_EVENT,
    DEFAULT_LOG_TAIL_LINES, EXEC_OUTPUT_EVENT, EXEC_STATUS_EVENT, LOG_BATCH_INTERVAL_MS,
    LOG_BATCH_MAX_LINES, MAIN_WINDOW_LABEL, MAX_EXEC_STDIN_BYTES, MAX_LOG_RING_LINES,
};
use crate::contracts::{KeelError, KeelResult};
use crate::docker::client::map_bollard_error;
use crate::state::AppState;
use bollard::container::{LogOutput, LogsOptions};
use bollard::exec::{CreateExecOptions, ResizeExecOptions, StartExecOptions, StartExecResults};
use futures_util::StreamExt;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;

pub(super) fn validate_id<'a>(field: &str, value: &'a str) -> KeelResult<&'a str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(KeelError::new(
            "INVALID_INPUT",
            format!("{field} cannot be empty"),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(KeelError::new(
            "INVALID_INPUT",
            format!("{field} contains invalid control characters"),
        ));
    }
    Ok(trimmed)
}

pub(super) fn emit_to_main<T: Serialize>(app: &AppHandle, event_name: &str, payload: &T) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        if let Err(err) = window.emit(event_name, payload) {
            warn!(event = event_name, error = %err, "Failed to emit event to main window");
        }
    }
}

#[tauri::command]
pub async fn start_container_logs(
    app: AppHandle,
    state: State<'_, AppState>,
    container_id: String,
    tail: Option<usize>,
) -> KeelResult<StartLogsResponse> {
    let cid = validate_id("container_id", &container_id)?.to_string();
    let tail_count = tail
        .unwrap_or(DEFAULT_LOG_TAIL_LINES)
        .min(MAX_LOG_RING_LINES);
    let client = state.get_docker_client().await?;

    // Verify container exists before spawning stream so 404 errors return synchronously
    client
        .docker()
        .inspect_container(&cid, None)
        .await
        .map_err(|err| map_bollard_error("inspect_container_for_logs", err))?;

    let session_id = Uuid::new_v4().to_string();
    let token = CancellationToken::new();
    let child_token = token.clone();
    let ring = Arc::new(Mutex::new(LogRingBuffer::new(MAX_LOG_RING_LINES)));

    state
        .logs_exec
        .register_log_session(session_id.clone(), token, Arc::clone(&ring));

    let spawned_session_id = session_id.clone();
    let spawned_cid = cid.clone();
    let app_handle = app.clone();

    tauri::async_runtime::spawn(async move {
        emit_to_main(
            &app_handle,
            CONTAINER_LOGS_STATUS_EVENT,
            &LogStreamStatusEvent {
                session_id: spawned_session_id.clone(),
                container_id: spawned_cid.clone(),
                status: "started".to_string(),
                message: None,
            },
        );

        let options = LogsOptions::<String> {
            follow: true,
            stdout: true,
            stderr: true,
            timestamps: true,
            tail: tail_count.to_string(),
            ..Default::default()
        };

        let mut stream = client.docker().logs(&spawned_cid, Some(options));
        let mut batcher = LogBatcher::new(LOG_BATCH_MAX_LINES);
        let mut flush_interval =
            tokio::time::interval(Duration::from_millis(LOG_BATCH_INTERVAL_MS));
        flush_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut seq_counter: u64 = 0;
        let mut final_status = "ended".to_string();
        let mut final_message: Option<String> = None;

        loop {
            tokio::select! {
                biased;
                () = child_token.cancelled() => {
                    debug!(session_id = %spawned_session_id, "Container log stream cancelled");
                    final_status = "stopped".to_string();
                    break;
                }
                _ = flush_interval.tick() => {
                    if !batcher.is_empty() {
                        let lines = batcher.drain();
                        let dropped_count = ring
                            .lock()
                            .map_or(0, |guard| guard.dropped_count());
                        emit_to_main(
                            &app_handle,
                            CONTAINER_LOGS_EVENT,
                            &LogBatchEvent {
                                session_id: spawned_session_id.clone(),
                                container_id: spawned_cid.clone(),
                                lines,
                                dropped_count,
                            },
                        );
                    }
                }
                item = stream.next() => {
                    match item {
                        Some(Ok(output)) => {
                            let parsed = split_log_chunk(output, &mut seq_counter, &ring);
                            for line in parsed {
                                batcher.push_bounded(line, MAX_LOG_RING_LINES);
                            }
                        }
                        Some(Err(err)) => {
                            let mapped = map_bollard_error("container_logs_stream", err);
                            final_status = "error".to_string();
                            final_message = Some(mapped.message);
                            break;
                        }
                        None => {
                            break;
                        }
                    }
                }
            }
        }

        // Flush any remaining lines before signalling stream end (unless explicitly cancelled)
        if !child_token.is_cancelled() && !batcher.is_empty() {
            let lines = batcher.drain();
            let dropped_count = ring.lock().map_or(0, |guard| guard.dropped_count());
            emit_to_main(
                &app_handle,
                CONTAINER_LOGS_EVENT,
                &LogBatchEvent {
                    session_id: spawned_session_id.clone(),
                    container_id: spawned_cid.clone(),
                    lines,
                    dropped_count,
                },
            );
        }

        emit_to_main(
            &app_handle,
            CONTAINER_LOGS_STATUS_EVENT,
            &LogStreamStatusEvent {
                session_id: spawned_session_id.clone(),
                container_id: spawned_cid,
                status: final_status,
                message: final_message,
            },
        );

        let app_state = app_handle.state::<AppState>();
        app_state.logs_exec.stop_log_session(&spawned_session_id);
    });

    Ok(StartLogsResponse {
        session_id,
        container_id: cid,
    })
}

#[tauri::command]
pub async fn stop_container_logs(state: State<'_, AppState>, session_id: String) -> KeelResult<()> {
    let sid = validate_id("session_id", &session_id)?;
    state.logs_exec.stop_log_session(sid);
    Ok(())
}

#[tauri::command]
pub async fn get_container_logs_snapshot(
    state: State<'_, AppState>,
    session_id: String,
) -> KeelResult<Vec<LogLine>> {
    let sid = validate_id("session_id", &session_id)?;
    Ok(state.logs_exec.get_log_snapshot(sid).unwrap_or_default())
}

// ============================================================================
// Tauri IPC Commands — Interactive PTY /exec Terminal
// ============================================================================

#[tauri::command]
pub async fn start_exec_session(
    app: AppHandle,
    state: State<'_, AppState>,
    container_id: String,
    shell: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
) -> KeelResult<ExecSessionInfo> {
    let cid = validate_id("container_id", &container_id)?.to_string();
    let chosen_shell = normalize_exec_shell(shell.as_deref())?;
    let client = state.get_docker_client().await?;

    // Check container state upfront so stopped/paused containers receive a crisp diagnostic
    let inspected = client
        .docker()
        .inspect_container(&cid, None)
        .await
        .map_err(|err| map_exec_error("inspect_container_for_exec", err))?;

    let is_running = inspected
        .state
        .as_ref()
        .and_then(|s| s.running)
        .unwrap_or(false);
    let is_paused = inspected
        .state
        .as_ref()
        .and_then(|s| s.paused)
        .unwrap_or(false);

    if !is_running || is_paused {
        return Err(KeelError::new(
            "CONTAINER_NOT_RUNNING",
            if is_paused {
                "Container is paused. Unpause the container or open Logs instead."
            } else {
                "Container is stopped. Start the container or open Logs instead."
            },
        ));
    }

    let container_label = inspected
        .name
        .as_deref()
        .map(|n| n.trim_start_matches('/'))
        .filter(|n| !n.is_empty())
        .map_or_else(|| cid.chars().take(12).collect::<String>(), str::to_string);

    let prompt_env = if chosen_shell.ends_with("bash") {
        r"PS1=\[\e[1;36m\]\u@\h\[\e[0m\] \[\e[1;34m\]\w\[\e[0m\] \[\e[1;32m\]❯\[\e[0m\] "
            .to_string()
    } else {
        format!("PS1=\x1b[1;36m{container_label}\x1b[0m \x1b[1;32m❯\x1b[0m ")
    };

    let create_opts = CreateExecOptions {
        attach_stdin: Some(true),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        tty: Some(true),
        cmd: Some(vec![chosen_shell.clone()]),
        env: Some(vec![
            "TERM=xterm-256color".to_string(),
            "COLORTERM=truecolor".to_string(),
            "CLICOLOR=1".to_string(),
            "CLICOLOR_FORCE=1".to_string(),
            "LSCOLORS=GxFxCxDxBxegedabagaced".to_string(),
            prompt_env,
        ]),
        ..Default::default()
    };

    let created = client
        .docker()
        .create_exec(&cid, create_opts)
        .await
        .map_err(|err| map_exec_error("create_exec", err))?;

    let exec_id = created.id;

    let started = client
        .docker()
        .start_exec(
            &exec_id,
            Some(StartExecOptions {
                detach: false,
                tty: true,
                output_capacity: None,
            }),
        )
        .await
        .map_err(|err| map_exec_error("start_exec", err))?;

    let (mut output_stream, mut input_writer) = match started {
        StartExecResults::Attached { output, input } => (output, input),
        StartExecResults::Detached => {
            return Err(KeelError::new(
                "EXEC_DETACHED",
                "Docker exec session started in detached mode unexpectedly",
            ));
        }
    };

    // Apply initial PTY geometry if provided
    if let (Some(width), Some(height)) = (cols, rows) {
        if width > 0 && height > 0 {
            let _ = client
                .docker()
                .resize_exec(&exec_id, ResizeExecOptions { height, width })
                .await;
        }
    }

    let session_id = Uuid::new_v4().to_string();
    let token = CancellationToken::new();
    let output_token = token.clone();
    let stdin_token = token.clone();
    let (stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(128);

    state
        .logs_exec
        .register_exec_session(session_id.clone(), exec_id.clone(), token, stdin_tx);

    let spawned_session_id = session_id.clone();
    let spawned_cid = cid.clone();
    let spawned_exec_id = exec_id.clone();
    let app_handle = app.clone();

    // Task 1: Forward stdin bytes from IPC to the attached Docker PTY writer
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                biased;
                () = stdin_token.cancelled() => {
                    break;
                }
                maybe_bytes = stdin_rx.recv() => {
                    match maybe_bytes {
                        Some(bytes) => {
                            if input_writer.write_all(&bytes).await.is_err() {
                                break;
                            }
                            if input_writer.flush().await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
        }
    });

    // Task 2: Stream PTY output back to xterm.js and detect missing-shell errors cleanly
    tauri::async_runtime::spawn(async move {
        emit_to_main(
            &app_handle,
            EXEC_STATUS_EVENT,
            &ExecStatusEvent {
                session_id: spawned_session_id.clone(),
                container_id: spawned_cid.clone(),
                status: "running".to_string(),
                message: None,
                code: None,
            },
        );

        let mut final_status = "exited".to_string();
        let mut final_message: Option<String> = None;
        let mut final_code: Option<String> = None;
        let mut seen_output_bytes: usize = 0;

        loop {
            tokio::select! {
                biased;
                () = output_token.cancelled() => {
                    debug!(session_id = %spawned_session_id, "Exec PTY session cancelled");
                    final_status = "stopped".to_string();
                    break;
                }
                chunk = output_stream.next() => {
                    match chunk {
                        Some(Ok(log_out)) => {
                            let bytes = match log_out {
                                LogOutput::StdOut { message }
                                | LogOutput::StdErr { message }
                                | LogOutput::Console { message }
                                | LogOutput::StdIn { message } => message,
                            };
                            let text = String::from_utf8_lossy(bytes.as_ref()).into_owned();
                            if seen_output_bytes < 1024 && is_missing_shell_error(&text) {
                                final_status = "error".to_string();
                                final_code = Some("SHELL_NOT_FOUND".to_string());
                                final_message = Some("Shell binary not found in container".to_string());
                                break;
                            }
                            seen_output_bytes = seen_output_bytes.saturating_add(text.len());
                            if !text.is_empty() {
                                emit_to_main(
                                    &app_handle,
                                    EXEC_OUTPUT_EVENT,
                                    &ExecOutputEvent {
                                        session_id: spawned_session_id.clone(),
                                        data: text,
                                    },
                                );
                            }
                        }
                        Some(Err(err)) => {
                            let mapped = map_exec_error("exec_output_stream", err);
                            final_status = "error".to_string();
                            final_code = Some(mapped.code);
                            final_message = Some(mapped.message);
                            break;
                        }
                        None => {
                            // Inspect exit code when the shell exits immediately with no output (distroless)
                            if seen_output_bytes == 0 {
                                if let Ok(inspect) = client.docker().inspect_exec(&spawned_exec_id).await {
                                    if matches!(inspect.exit_code, Some(126 | 127)) {
                                        final_status = "error".to_string();
                                        final_code = Some("SHELL_NOT_FOUND".to_string());
                                        final_message =
                                            Some("Shell binary not found in container".to_string());
                                    }
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }

        emit_to_main(
            &app_handle,
            EXEC_STATUS_EVENT,
            &ExecStatusEvent {
                session_id: spawned_session_id.clone(),
                container_id: spawned_cid,
                status: final_status,
                message: final_message,
                code: final_code,
            },
        );

        let app_state = app_handle.state::<AppState>();
        app_state.logs_exec.stop_exec_session(&spawned_session_id);
    });

    Ok(ExecSessionInfo {
        session_id,
        exec_id,
        container_id: cid,
        shell: chosen_shell,
    })
}

#[tauri::command]
pub async fn write_exec_stdin(
    state: State<'_, AppState>,
    session_id: String,
    data: String,
) -> KeelResult<()> {
    let sid = validate_id("session_id", &session_id)?;
    let bytes = data.into_bytes();
    if bytes.len() > MAX_EXEC_STDIN_BYTES {
        return Err(KeelError::new(
            "PAYLOAD_TOO_LARGE",
            "Exec stdin payload exceeds maximum chunk size",
        ));
    }

    let sender = state.logs_exec.get_exec_stdin(sid).ok_or_else(|| {
        KeelError::new(
            "EXEC_SESSION_CLOSED",
            "Terminal session is no longer active",
        )
    })?;

    sender.send(bytes).await.map_err(|_| {
        KeelError::new(
            "EXEC_SESSION_CLOSED",
            "Terminal session input stream has closed",
        )
    })
}

#[tauri::command]
pub async fn resize_exec_session(
    state: State<'_, AppState>,
    session_id: String,
    cols: u16,
    rows: u16,
) -> KeelResult<()> {
    let sid = validate_id("session_id", &session_id)?;
    if cols == 0 || rows == 0 {
        return Ok(());
    }

    let Some(exec_id) = state.logs_exec.get_exec_id(sid) else {
        return Ok(());
    };

    let client = state.get_docker_client().await?;
    client
        .docker()
        .resize_exec(
            &exec_id,
            ResizeExecOptions {
                height: rows,
                width: cols,
            },
        )
        .await
        .map_err(|err| map_exec_error("resize_exec", err))
}

#[tauri::command]
pub async fn stop_exec_session(state: State<'_, AppState>, session_id: String) -> KeelResult<()> {
    let sid = validate_id("session_id", &session_id)?;
    state.logs_exec.stop_exec_session(sid);
    Ok(())
}

/// Unified stream teardown command that stops either a log stream or an exec PTY session.
#[tauri::command]
pub async fn stop_stream(state: State<'_, AppState>, session_id: String) -> KeelResult<()> {
    let sid = validate_id("session_id", &session_id)?;
    state.logs_exec.stop_any(sid);
    Ok(())
}
