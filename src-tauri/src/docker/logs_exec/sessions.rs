use super::{LogLine, LogRingBuffer};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// ============================================================================

pub(super) struct LogSessionHandle {
    token: CancellationToken,
    buffer: Arc<Mutex<LogRingBuffer>>,
}

pub(super) struct ExecSessionHandle {
    exec_id: String,
    token: CancellationToken,
    stdin_tx: mpsc::Sender<Vec<u8>>,
}

/// Manages active log streams and interactive PTY exec sessions with guaranteed
/// `CancellationToken` teardown on modal close or window destruction.
#[derive(Default)]
pub struct LogsExecManager {
    log_sessions: Mutex<HashMap<String, LogSessionHandle>>,
    exec_sessions: Mutex<HashMap<String, ExecSessionHandle>>,
}

impl LogsExecManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_log_session(
        &self,
        session_id: String,
        token: CancellationToken,
        buffer: Arc<Mutex<LogRingBuffer>>,
    ) {
        if let Ok(mut guard) = self.log_sessions.lock() {
            if let Some(prev) = guard.insert(session_id, LogSessionHandle { token, buffer }) {
                prev.token.cancel();
            }
        }
    }

    pub fn register_exec_session(
        &self,
        session_id: String,
        exec_id: String,
        token: CancellationToken,
        stdin_tx: mpsc::Sender<Vec<u8>>,
    ) {
        if let Ok(mut guard) = self.exec_sessions.lock() {
            if let Some(prev) = guard.insert(
                session_id,
                ExecSessionHandle {
                    exec_id,
                    token,
                    stdin_tx,
                },
            ) {
                prev.token.cancel();
            }
        }
    }

    pub fn stop_log_session(&self, session_id: &str) -> bool {
        if let Ok(mut guard) = self.log_sessions.lock() {
            if let Some(handle) = guard.remove(session_id) {
                handle.token.cancel();
                return true;
            }
        }
        false
    }

    pub fn stop_exec_session(&self, session_id: &str) -> bool {
        if let Ok(mut guard) = self.exec_sessions.lock() {
            if let Some(handle) = guard.remove(session_id) {
                handle.token.cancel();
                return true;
            }
        }
        false
    }

    /// Stops either a log stream or an exec session by `session_id`.
    pub fn stop_any(&self, session_id: &str) -> bool {
        let stopped_log = self.stop_log_session(session_id);
        let stopped_exec = self.stop_exec_session(session_id);
        stopped_log || stopped_exec
    }

    /// Cancels and removes all active log streams and exec sessions immediately.
    /// Invoked from `AppState::stop_background_ui_tasks()` on Destroy-on-Close or Quit.
    pub fn stop_all(&self) {
        if let Ok(mut guard) = self.log_sessions.lock() {
            for (_, handle) in guard.drain() {
                handle.token.cancel();
            }
        }
        if let Ok(mut guard) = self.exec_sessions.lock() {
            for (_, handle) in guard.drain() {
                handle.token.cancel();
            }
        }
    }

    pub fn get_log_snapshot(&self, session_id: &str) -> Option<Vec<LogLine>> {
        let buffer = self
            .log_sessions
            .lock()
            .ok()
            .and_then(|guard| guard.get(session_id).map(|h| Arc::clone(&h.buffer)))?;
        buffer.lock().ok().map(|ring| ring.snapshot())
    }

    pub fn get_exec_stdin(&self, session_id: &str) -> Option<mpsc::Sender<Vec<u8>>> {
        self.exec_sessions
            .lock()
            .ok()
            .and_then(|guard| guard.get(session_id).map(|h| h.stdin_tx.clone()))
    }

    pub fn get_exec_id(&self, session_id: &str) -> Option<String> {
        self.exec_sessions
            .lock()
            .ok()
            .and_then(|guard| guard.get(session_id).map(|h| h.exec_id.clone()))
    }

    pub fn active_log_count(&self) -> usize {
        self.log_sessions.lock().map_or(0, |guard| guard.len())
    }

    pub fn active_exec_count(&self) -> usize {
        self.exec_sessions.lock().map_or(0, |guard| guard.len())
    }
}

// ============================================================================
// Helper Validation & Window Emission
// ============================================================================
