//! A small logger for the `log` crate: stderr, and the log file once
//! [`to_file`] ran.
//!
//! `REVRY_LOG` sets the level (`error`, `warn`, `info`, `debug`, `trace`).
//! The default is `info`. Records from other crates show only from `warn`
//! up: zbus logs each D-Bus call of the tray at `info`.

use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use log::{LevelFilter, Log, Metadata, Record};

/// A file above this size moves to `<name>.old` when the daemon starts.
const ROTATE_BYTES: u64 = 1024 * 1024;

static FILE: OnceLock<Mutex<File>> = OnceLock::new();

struct Logger;

impl Log for Logger {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        let max = if m.target().starts_with("revry") {
            log::max_level()
        } else {
            log::max_level().min(LevelFilter::Warn)
        };
        m.level() <= max
    }

    fn log(&self, r: &Record<'_>) {
        if !self.enabled(r.metadata()) {
            return;
        }
        eprintln!("revry-daemon: {} {}: {}", r.level(), r.target(), r.args());
        if let Some(file) = FILE.get()
            && let Ok(mut file) = file.lock()
        {
            let now = jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(file, "{now} {} {}: {}", r.level(), r.target(), r.args());
        }
    }

    fn flush(&self) {}
}

/// Install the logger. A second call does nothing.
pub fn init() {
    let level = std::env::var("REVRY_LOG")
        .ok()
        .and_then(|v| v.parse::<LevelFilter>().ok())
        .unwrap_or(LevelFilter::Info);
    if log::set_logger(&Logger).is_ok() {
        log::set_max_level(level);
    }
}

/// Also write records to `path` (the Windows daemon has no stderr). The
/// file is appended to, so a second daemon that exits at once does not
/// wipe the log of the running one. Logs a failure.
pub fn to_file(path: &Path) {
    let open = || -> std::io::Result<File> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::metadata(path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
            std::fs::rename(path, path.with_extension("log.old"))?;
        }
        File::options().create(true).append(true).open(path)
    };
    match open() {
        Ok(file) => {
            let _ = FILE.set(Mutex::new(file));
            log::info!("revry-daemon {} started", env!("CARGO_PKG_VERSION"));
        }
        Err(e) => log::warn!("log file {}: {e}", path.display()),
    }
}
