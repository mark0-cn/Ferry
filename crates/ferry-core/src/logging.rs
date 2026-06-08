//! Logging setup: writes to a daily-rolling file (and stdout when a console is
//! attached). Keep the returned guard alive for the process lifetime.

use std::path::PathBuf;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{fmt, EnvFilter};

/// Directory where Ferry writes its log files.
pub fn log_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("dev", "ferry", "ferry")
        .map(|dirs| dirs.data_local_dir().join("logs"))
}

/// Initialise tracing to a rolling file plus stdout. The returned `WorkerGuard`
/// must be kept alive so buffered log lines are flushed.
pub fn init_logging() -> Option<WorkerGuard> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("ferry=info,ferry_core=info"));

    let (file_layer, guard) = match log_dir() {
        Some(dir) => {
            let _ = std::fs::create_dir_all(&dir);
            let appender = tracing_appender::rolling::daily(&dir, "ferry.log");
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let layer = fmt::layer().with_ansi(false).with_writer(writer);
            (Some(layer), Some(guard))
        }
        None => (None, None),
    };

    tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer())
        .with(file_layer)
        .init();

    guard
}
