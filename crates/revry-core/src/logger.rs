//! A small logger for the `log` crate: stderr, and a log file in the
//! state folder once [`to_file`] ran. The daemon and the UI use it.
//!
//! `REVRY_LOG` sets the level (`error`, `warn`, `info`, `debug`, `trace`).
//! The default is `info`. Records from other crates show only from `warn`
//! up: zbus logs each D-Bus call of the tray at `info`.
//!
//! The file is for bug reports, so it shows the home folder as `~`, which
//! hides the user name in paths.

use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use log::{LevelFilter, Log, Metadata, Record};

/// A file above this size moves to `<name>.old` when the program starts.
const ROTATE_BYTES: u64 = 1024 * 1024;

static FILE: OnceLock<Mutex<File>> = OnceLock::new();
static PREFIX: OnceLock<&'static str> = OnceLock::new();
static HOME: OnceLock<Option<String>> = OnceLock::new();

thread_local! {
    /// This thread is writing a record to the file.
    static WRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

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
        let prefix = PREFIX.get().copied().unwrap_or("revry");
        eprintln!("{prefix}: {} {}: {}", r.level(), r.target(), r.args());
        // A panic while this thread writes the file (the panic hook logs)
        // goes to stderr only, instead of waiting on its own lock.
        if let Some(file) = FILE.get()
            && !WRITING.replace(true)
        {
            // A panic elsewhere poisons the lock; the file is still fine.
            let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
            let now = jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S");
            let line = format!("{now} {} {}: {}", r.level(), r.target(), r.args());
            let _ = writeln!(file, "{}", redact(&line, home()));
            WRITING.set(false);
        }
    }

    fn flush(&self) {}
}

fn home() -> Option<&'static str> {
    HOME.get_or_init(|| {
        #[cfg(windows)]
        let var = "USERPROFILE";
        #[cfg(not(windows))]
        let var = "HOME";
        std::env::var(var).ok().filter(|h| h.len() > 1)
    })
    .as_deref()
}

/// `line` with the home folder shown as `~`. Windows paths match with
/// either slash and in any letter case.
fn redact(line: &str, home: Option<&str>) -> String {
    let Some(home) = home else {
        return line.to_string();
    };
    if !cfg!(windows) {
        return line.replace(home, "~");
    }
    let mut out = line.to_string();
    for form in [home.to_string(), home.replace('\\', "/")] {
        let lower = out.to_lowercase();
        let needle = form.to_lowercase();
        // Lowercasing keeps byte offsets for the ASCII of Windows paths;
        // skip a line where it does not.
        if needle.is_empty() || lower.len() != out.len() {
            continue;
        }
        let mut kept = String::with_capacity(out.len());
        let mut at = 0;
        while let Some(i) = lower[at..].find(&needle) {
            kept.push_str(&out[at..at + i]);
            kept.push('~');
            at += i + needle.len();
        }
        kept.push_str(&out[at..]);
        out = kept;
    }
    out
}

/// Install the logger, with `prefix` (the program name) on stderr, and
/// log panics with their place and backtrace. A second call does nothing.
pub fn init(prefix: &'static str) {
    let level = std::env::var("REVRY_LOG")
        .ok()
        .and_then(|v| v.parse::<LevelFilter>().ok())
        .unwrap_or(LevelFilter::Info);
    if log::set_logger(&Logger).is_err() {
        return;
    }
    let _ = PREFIX.set(prefix);
    log::set_max_level(level);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!(
            "panic: {info}\n{}",
            std::backtrace::Backtrace::force_capture()
        );
        crate::crash::note_panic();
        default(info);
    }));
}

/// Also write records to `name` in the state folder (a Windows program
/// started from the desktop has no stderr), and log what a bug report
/// needs. The file is appended to, so a second instance that exits at
/// once does not wipe the log of the running one. Logs a failure.
pub fn to_file(name: &str) {
    let path = crate::config::state_dir().join(name);
    let open = |path: &Path| -> std::io::Result<File> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::metadata(path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
            std::fs::rename(path, path.with_extension("log.old"))?;
        }
        File::options().create(true).append(true).open(path)
    };
    match open(&path) {
        Ok(file) => {
            let _ = FILE.set(Mutex::new(file));
            log::info!(
                "{} {} started: {}",
                PREFIX.get().copied().unwrap_or("revry"),
                env!("CARGO_PKG_VERSION"),
                system()
            );
        }
        Err(e) => log::warn!("log file {}: {e}", path.display()),
    }
}

/// The OS, the session and the package kind, for the first log line.
pub(crate) fn system() -> &'static str {
    static LINE: OnceLock<String> = OnceLock::new();
    LINE.get_or_init(system_line)
}

fn system_line() -> String {
    let package = if std::env::var_os("APPIMAGE").is_some() {
        "AppImage"
    } else if std::env::var_os("FLATPAK_ID").is_some() {
        "Flatpak"
    } else {
        "native"
    };
    format!("{}, {package}", os())
}

#[cfg(windows)]
fn os() -> String {
    use std::os::windows::process::CommandExt;
    // The GUI programs must not flash a console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("cmd")
        .args(["/C", "ver"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "Windows".into())
}

#[cfg(not(windows))]
fn os() -> String {
    let distro = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| std::env::consts::OS.into());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let var = |k| std::env::var(k).unwrap_or_else(|_| "unset".into());
    format!(
        "{distro}, kernel {kernel}, desktop {}, session {}",
        var("XDG_CURRENT_DESKTOP"),
        var("XDG_SESSION_TYPE")
    )
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn the_home_folder_shows_as_a_tilde() {
        assert_eq!(
            redact("clips go to /home/ann/Videos/Revry", Some("/home/ann")),
            "clips go to ~/Videos/Revry"
        );
        assert_eq!(redact("no path", None), "no path");
    }
}
