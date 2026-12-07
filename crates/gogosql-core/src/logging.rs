//! Logging set-up: a daily rolling file in the log folder keeping 14 files, written off the
//! calling thread, at debug level, plus the console at information level.

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::{EnvFilter, LevelFilter};
use tracing_subscriber::fmt::time::ChronoLocal;
use tracing_subscriber::prelude::*;

use crate::AppPaths;

/// How many daily files are kept: past that, the oldest is deleted when a new one starts.
pub const RETAINED_FILE_COUNT: usize = 14;

/// The environment variable overriding the file filter (`EnvFilter` syntax, e.g. `trace` or
/// `info,gogosql_data=trace`).
pub const FILTER_VARIABLE: &str = "GOGOSQL_LOG";

/// Keeps the background log writer alive; dropping it flushes what is still queued. Hold it for
/// the lifetime of the application.
#[must_use = "dropping the guard stops file logging"]
pub struct LoggingGuard {
    _file: Option<WorkerGuard>,
}

/// Installs the global subscriber. A file that cannot be opened (read-only folder) leaves
/// console logging only rather than failing the start; a second call, as in tests, is a no-op.
pub fn init_logging(paths: &AppPaths) -> LoggingGuard {
    let _ = std::fs::create_dir_all(paths.log_dir());
    let timer = ChronoLocal::new("%Y-%m-%d %H:%M:%S%.3f %:z".to_owned());

    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("gogosql")
        .filename_suffix("log")
        .max_log_files(RETAINED_FILE_COUNT)
        .build(paths.log_dir());

    let (file_layer, guard) = match appender {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let filter = EnvFilter::try_from_env(FILTER_VARIABLE)
                // Our own crates at debug; dependencies at info, or
                // the drivers' chatter would drown the file.
                .unwrap_or_else(|_| EnvFilter::new("info,gogosql=debug"));
            let layer = tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_ansi(false)
                .with_target(true)
                .with_timer(timer.clone())
                .with_filter(filter);
            (Some(layer), Some(guard))
        }
        Err(error) => {
            eprintln!("GoGoSql: the log file could not be opened: {error}");
            (None, None)
        }
    };

    let console_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_timer(timer)
        .with_filter(LevelFilter::INFO);

    let _ = tracing_subscriber::registry()
        .with(file_layer)
        .with(console_layer)
        .try_init();

    LoggingGuard { _file: guard }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logging_writes_into_the_log_folder() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_user_data_dir(dir.path());
        let guard = init_logging(&paths);
        tracing::info!(target: "gogosql_core::tests", "hello from the test");
        drop(guard);
        let files: Vec<_> = std::fs::read_dir(paths.log_dir())
            .unwrap()
            .flatten()
            .collect();
        assert!(!files.is_empty(), "no log file was created");
    }
}
