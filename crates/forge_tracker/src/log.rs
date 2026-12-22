use std::path::Path;

use anyhow::Context;
use tracing::debug;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::prelude::*;
use tracing_subscriber::{self, Layer, filter};

/// Log level used when `FORGE_LOG` is not set.
const DEFAULT_LOG_FILTER: &str = "forge=info";

/// Prefix of the log files; the rotation date is appended to it.
const LOG_FILE_PREFIX: &str = "forge.log";

/// Number of daily log files kept on disk.
const MAX_LOG_FILES: usize = 7;

/// Initializes logging into daily files inside `log_path`.
///
/// Logs are never sent anywhere. The level can be changed with the `FORGE_LOG`
/// environment variable, and only the most recent files are retained.
///
/// # Arguments
/// * `log_path` - Directory in which the log files are created
///
/// # Errors
/// Returns an error if the log directory cannot be created or written to.
pub fn init_tracing(log_path: impl AsRef<Path>) -> anyhow::Result<Guard> {
    let log_path = log_path.as_ref();
    debug!(path = %log_path.display(), "Initializing logging system in JSON format");

    let (writer, guard) = tracing_appender::non_blocking(file_appender(log_path)?);

    // Create a filter that only allows logs from forge_ modules
    let filter = filter::filter_fn(|metadata| metadata.target().starts_with("forge_"));

    let fmt_layer = tracing_subscriber::fmt::layer()
        .json()
        .with_timer(tracing_subscriber::fmt::time::uptime())
        .with_thread_ids(false)
        .with_target(false)
        .with_file(true)
        .with_line_number(true)
        .with_writer(writer)
        .with_filter(filter);

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_env("FORGE_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER)),
        )
        .with(fmt_layer)
        .init();

    Ok(Guard(guard))
}

/// Creates the rolling appender and restricts the log directory to its owner,
/// since logs may contain fragments of prompts and tool output.
fn file_appender(log_path: &Path) -> anyhow::Result<RollingFileAppender> {
    std::fs::create_dir_all(log_path)
        .with_context(|| format!("Failed to create log directory {}", log_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Best effort: some filesystems do not support permissions
        let _ = std::fs::set_permissions(log_path, std::fs::Permissions::from_mode(0o700));
    }

    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_FILE_PREFIX)
        .max_log_files(MAX_LOG_FILES)
        .build(log_path)
        .with_context(|| format!("Failed to open a log file in {}", log_path.display()))
}

/// Flushes buffered log lines when dropped; keep it alive while logging.
pub struct Guard(#[allow(dead_code)] WorkerGuard);

#[cfg(test)]
mod tests {
    use std::io::Write;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn test_file_appender_writes_to_local_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let log_path = fixture.path().join("logs");

        let mut appender = file_appender(&log_path).unwrap();
        appender.write_all(b"entry").unwrap();

        let file = std::fs::read_dir(&log_path).unwrap().next().unwrap();
        let actual = std::fs::read_to_string(file.unwrap().path()).unwrap();
        let expected = "entry";
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_file_appender_keeps_limited_number_of_files() {
        let fixture = tempfile::tempdir().unwrap();
        for day in 10..30 {
            let path = fixture.path().join(format!("forge.log.2020-01-{day}"));
            std::fs::write(path, "old").unwrap();
        }

        let _appender = file_appender(fixture.path()).unwrap();

        let actual = std::fs::read_dir(fixture.path()).unwrap().count();
        assert!(actual <= MAX_LOG_FILES, "{actual} files left");
    }

    #[cfg(unix)]
    #[test]
    fn test_file_appender_restricts_directory_to_owner() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::tempdir().unwrap();
        let log_path = fixture.path().join("logs");

        let _appender = file_appender(&log_path).unwrap();

        let actual = std::fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
        let expected = 0o700;
        assert_eq!(actual, expected);
    }
}
