mod buffers;
mod commands;
mod sessions;

pub use buffers::*;
pub use commands::*;
pub use sessions::*;

/// Maximum number of log lines retained in the bounded ring buffer per session.
pub const MAX_LOG_RING_LINES: usize = 1_000;

/// Default tail line count requested from Docker Engine when opening logs.
pub const DEFAULT_LOG_TAIL_LINES: usize = 500;

/// Maximum number of log lines buffered before forcing an immediate IPC batch emission.
pub const LOG_BATCH_MAX_LINES: usize = 64;

/// Interval (in milliseconds) at which pending log lines are flushed to the UI.
pub const LOG_BATCH_INTERVAL_MS: u64 = 50;

/// Maximum allowed exec stdin chunk size per write (64 KiB).
pub const MAX_EXEC_STDIN_BYTES: usize = 65_536;

/// Default interactive PTY shell binary.
pub const DEFAULT_EXEC_SHELL: &str = "/bin/sh";

/// Allowed shell binaries for interactive container exec sessions.
pub const ALLOWED_EXEC_SHELLS: &[&str] = &["/bin/sh", "/bin/bash", "sh", "bash"];

/// Tauri event name for batched container log lines.
pub const CONTAINER_LOGS_EVENT: &str = "docker:container-logs";

/// Tauri event name for container log stream lifecycle changes.
pub const CONTAINER_LOGS_STATUS_EVENT: &str = "docker:container-logs-status";

/// Tauri event name for interactive PTY exec stdout/stderr data.
pub const EXEC_OUTPUT_EVENT: &str = "docker:exec-output";

/// Tauri event name for interactive PTY exec lifecycle changes.
pub const EXEC_STATUS_EVENT: &str = "docker:exec-status";

const MAIN_WINDOW_LABEL: &str = "main";

#[cfg(test)]
mod tests;
