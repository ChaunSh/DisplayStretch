//! Small offline file logger. No network, no telemetry, and captured frames
//! are never logged or written anywhere.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

struct FileLogger {
    file: Mutex<File>,
    started: Instant,
}

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let elapsed = self.started.elapsed().as_millis();
        let message = record.args().to_string().replace(['\r', '\n'], " ");
        let line = format!(
            "ts_unix_ms={now} elapsed_ms={elapsed} level={} target={} message={message}\n",
            record.level(),
            record.target()
        );
        if let Ok(mut file) = self.file.lock() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
        // Debug builds also echo to stderr; release builds are windowless and
        // rely on the log file plus the in-app status/event console.
        if cfg!(debug_assertions) {
            eprint!("{line}");
        }
    }

    fn flush(&self) {
        if let Ok(mut file) = self.file.lock() {
            let _ = file.flush();
        }
    }
}

static LOGGER: OnceLock<FileLogger> = OnceLock::new();

/// Initialize the process-wide logger. Calling this twice is harmless.
pub fn init_logging(log_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(log_dir)
        .with_context(|| format!("无法创建日志目录 {}", log_dir.display()))?;
    let log_path = log_dir.join("displaystretch.log");

    // Archive an oversized previous log instead of deleting it.
    if let Ok(metadata) = fs::metadata(&log_path) {
        if metadata.len() > 4 * 1024 * 1024 {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let archive = log_dir.join(format!("displaystretch-{stamp}.log"));
            let _ = fs::rename(&log_path, archive);
        }
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("无法打开日志文件 {}", log_path.display()))?;

    let logger = LOGGER.get_or_init(|| FileLogger {
        file: Mutex::new(file),
        started: Instant::now(),
    });
    // `set_logger` may fail only when embedding this library into another
    // binary that already installed a logger; logging is non-critical.
    let _ = log::set_logger(logger);
    log::set_max_level(log::LevelFilter::Info);
    Ok(log_path)
}

/// Absolute path helper for diagnostics.
pub fn logs_are_local(path: &Path) -> bool {
    path.is_absolute() || path.starts_with(".")
}
