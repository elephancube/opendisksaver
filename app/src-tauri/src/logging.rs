//! Application logging.
//!
//! Privacy policy: at `info` level and above, file paths and file names are
//! never logged; they may appear only at `debug`/`trace`. No telemetry is
//! collected or sent anywhere; logs stay on the local machine.
//!
//! Logs rotate daily and the newest 7 files are kept. The default level is
//! `info`, overridable with `RUST_LOG`.

use std::path::{Path, PathBuf};

use tracing::Subscriber;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{Builder, Rotation};
use tracing_subscriber::{EnvFilter, Layer, fmt, layer::SubscriberExt};

const MAX_LOG_FILES: usize = 7;

/// Holds the background writer; drop flushes pending log lines.
pub struct LogGuard {
    _worker: WorkerGuard,
}

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Default log directory for the current platform.
pub fn default_log_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("OpenDiskSaver")
            .join("logs")
    }
    #[cfg(target_os = "macos")]
    {
        match std::env::var_os("HOME") {
            Some(h) => PathBuf::from(h).join("Library/Logs/OpenDiskSaver"),
            None => std::env::temp_dir().join("OpenDiskSaver").join("logs"),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
            .unwrap_or_else(std::env::temp_dir);
        base.join("opendisksaver").join("logs")
    }
}

/// Builds the subscriber and its guard without installing it globally.
pub fn build_subscriber(log_dir: &Path) -> Result<(impl Subscriber + Send + Sync, LogGuard)> {
    std::fs::create_dir_all(log_dir)?;
    let appender = Builder::new()
        .rotation(Rotation::DAILY)
        .filename_prefix("opendisksaver")
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(log_dir)?;
    let (writer, worker) = tracing_appender::non_blocking(appender);

    let filter = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let file_layer = fmt::layer()
        .with_ansi(false)
        .with_writer(writer)
        .with_filter(filter());
    let stderr_layer = cfg!(debug_assertions).then(|| {
        fmt::layer()
            .with_writer(std::io::stderr)
            .with_filter(filter())
    });

    let subscriber = tracing_subscriber::registry()
        .with(file_layer)
        .with(stderr_layer);
    Ok((subscriber, LogGuard { _worker: worker }))
}

/// Installs the global subscriber. Call once, early; hold the guard in `main`.
pub fn init(log_dir: &Path) -> Result<LogGuard> {
    let (subscriber, guard) = build_subscriber(log_dir)?;
    tracing::subscriber::set_global_default(subscriber)?;
    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_event_to_log_file() {
        let dir = std::env::temp_dir().join(format!("ods-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (subscriber, guard) = build_subscriber(&dir).unwrap();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("hello-logging-test");
        });
        drop(guard);
        let found = std::fs::read_dir(&dir).unwrap().any(|e| {
            std::fs::read_to_string(e.unwrap().path())
                .map(|c| c.contains("hello-logging-test"))
                .unwrap_or(false)
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(found);
    }
}
