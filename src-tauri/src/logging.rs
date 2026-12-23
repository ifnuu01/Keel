//! File log for the desktop app. Release builds have no console, so without this every warning,
//! and every panic (`panic = "abort"`), disappears without a trace.

use std::path::Path;
use tracing::level_filters::LevelFilter;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

const MAX_LOG_FILES: usize = 7;

/// Starts writing `keel.<date>.log` under `<data_dir>/logs`, keeping the newest seven days.
///
/// The app runs without a log when the folder cannot be written.
pub fn init(data_dir: &Path) {
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("keel")
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(data_dir.join("logs"));
    let Ok(appender) = appender else {
        return;
    };
    let layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(appender));
    if tracing_subscriber::registry()
        .with(log_filter())
        .with(layer)
        .try_init()
        .is_err()
    {
        return;
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(panic = %info, "Keel panicked");
        default_hook(info);
    }));
}

/// sqlx reports slow statements with their full SQL text, which may hold the user's data.
fn log_filter() -> Targets {
    Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target("keel_lib", LevelFilter::INFO)
        .with_target("sqlx", LevelFilter::OFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::Level;

    #[test]
    fn keeps_app_messages_and_drops_user_sql() {
        let filter = log_filter();
        assert!(filter.would_enable("keel_lib::state", &Level::INFO));
        assert!(filter.would_enable("bollard", &Level::WARN));
        assert!(!filter.would_enable("bollard", &Level::INFO));
        assert!(!filter.would_enable("sqlx::query", &Level::WARN));
    }
}
