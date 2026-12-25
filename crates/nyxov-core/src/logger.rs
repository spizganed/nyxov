//! A small logger for the `log` crate: stderr, and a log file in the
//! state folder once [`to_file`] ran. The daemon and the UI use it.
//!
//! `NYXOV_LOG` sets the level (`error`, `warn`, `info`, `debug`, `trace`).
//! The default is `info`. Records from other crates show only from `warn`
//! up: zbus logs each D-Bus call of the tray at `info`.
//!
//! The file is for bug reports, so it shows the home folder as `~`, which
//! hides the user name in paths.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use log::{LevelFilter, Log, Metadata, Record};

/// A file above this size moves to `<name>.old`.
const ROTATE_BYTES: u64 = 1024 * 1024;

static FILE: OnceLock<Mutex<LogFile>> = OnceLock::new();
/// Set by [`allow_rotation`].
static ROTATE: AtomicBool = AtomicBool::new(false);
static PREFIX: OnceLock<&'static str> = OnceLock::new();
static HOME: OnceLock<Option<String>> = OnceLock::new();
static BASE_LEVEL: OnceLock<LevelFilter> = OnceLock::new();
static EXTRA_TRACE: OnceLock<&'static str> = OnceLock::new();
static EXTRA_TRACE_HITS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread is writing a record to the file.
    static WRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct LogFile {
    file: File,
    path: PathBuf,
    /// Bytes in the file, counted here so a record costs no `stat`.
    size: u64,
}

impl LogFile {
    fn open(path: PathBuf) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            crate::config::create_private_dir(dir)?;
        }
        let file = crate::config::private_options()
            .create(true)
            .append(true)
            .open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self { file, path, size })
    }

    fn write_line(&mut self, line: &str, rotate: bool) {
        if rotate && self.size > ROTATE_BYTES {
            // After a failure the count starts again, so the next try is
            // not at the next record.
            self.size = rotate_file(&self.path).unwrap_or_else(|e| {
                let _ = writeln!(self.file, "log rotation: {e}");
                0
            });
        }
        let line = format!("{line}\n");
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.size += line.len() as u64;
        }
    }
}

/// Copy the log at `path` to `<name>.old` and empty it. Returns its new
/// size. A rename would leave every other open handle (the crash handler, a
/// second instance) on the old file, and Windows can refuse it.
fn rotate_file(path: &Path) -> std::io::Result<u64> {
    // Another process may have emptied the file: keep its `.old`.
    let size = std::fs::metadata(path)?.len();
    if size <= ROTATE_BYTES {
        return Ok(size);
    }
    std::fs::copy(path, path.with_extension("log.old"))?;
    // A handle of its own: Windows cannot truncate through an append handle.
    std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)?;
    Ok(0)
}

struct Logger;

impl Log for Logger {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        let base = BASE_LEVEL.get().copied().unwrap_or(LevelFilter::Info);
        let max = if m.target().starts_with("nyxov") {
            base
        } else if EXTRA_TRACE.get().is_some_and(|p| m.target().starts_with(p)) {
            LevelFilter::Trace
        } else {
            base.min(LevelFilter::Warn)
        };
        m.level() <= max
    }

    fn log(&self, r: &Record<'_>) {
        if !self.enabled(r.metadata()) {
            return;
        }
        if r.level() == log::Level::Trace
            && EXTRA_TRACE.get().is_some_and(|p| r.target().starts_with(p))
        {
            EXTRA_TRACE_HITS.fetch_add(1, Ordering::Relaxed);
        }
        let prefix = PREFIX.get().copied().unwrap_or("nyxov");
        eprintln!("{prefix}: {} {}: {}", r.level(), r.target(), r.args());
        // A panic while this thread writes the file (the panic hook logs)
        // goes to stderr only, instead of waiting on its own lock.
        if let Some(file) = FILE.get()
            && !WRITING.replace(true)
        {
            // A panic elsewhere poisons the lock; the file is still fine.
            let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
            let now = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S");
            let line = format!("{now} {} {}: {}", r.level(), r.target(), r.args());
            file.write_line(&redact(&line, home()), ROTATE.load(Ordering::Relaxed));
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
    match home {
        None => line.to_string(),
        Some(home) if cfg!(windows) => redact_folded(line, home),
        Some(home) => line.replace(home, "~"),
    }
}

/// [`redact`] for Windows paths: compares char by char, ignoring case and
/// the slash kind, so a non-ASCII user name never splits a char.
fn redact_folded(line: &str, home: &str) -> String {
    let fold = |c: char| if c == '/' { '\\' } else { c };
    let same = |a: char, b: char| fold(a).to_lowercase().eq(fold(b).to_lowercase());
    // The byte length of the match of `home` at the start of `s`. A `\\`
    // (a path printed with `{:?}`) counts as one separator.
    let match_len = |s: &str| {
        let mut chars = s.char_indices().peekable();
        for h in home.chars() {
            let (_, c) = chars.next()?;
            if !same(c, h) {
                return None;
            }
            if c == '\\' && chars.peek().is_some_and(|&(_, n)| n == '\\') {
                chars.next();
            }
        }
        Some(chars.next().map_or(s.len(), |(i, _)| i))
    };
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let n = match match_len(rest) {
            Some(n) => {
                out.push('~');
                n
            }
            None => {
                out.push(c);
                c.len_utf8()
            }
        };
        rest = &rest[n..];
    }
    out
}

/// Install the logger, with `prefix` (the program name) on stderr, and
/// log panics with their place and backtrace. A second call does nothing.
pub fn init(prefix: &'static str) {
    let level = std::env::var("NYXOV_LOG")
        .ok()
        .and_then(|v| v.parse::<LevelFilter>().ok())
        .unwrap_or(LevelFilter::Info);
    if log::set_logger(&Logger).is_err() {
        return;
    }
    let _ = PREFIX.set(prefix);
    let _ = BASE_LEVEL.set(level);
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

/// Allow `trace` records from a dependency target prefix (used by `--bench`
/// to observe `gpui_fast_windows::vsync` fallback events).
pub fn allow_trace_target(prefix: &'static str) {
    let _ = EXTRA_TRACE.set(prefix);
    log::set_max_level(LevelFilter::Trace);
}

/// Number of `trace` records seen from the target passed to [`allow_trace_target`].
pub fn extra_trace_hits() -> u64 {
    EXTRA_TRACE_HITS.load(Ordering::Relaxed)
}

/// Also write records to `name` in the state folder (a Windows program
/// started from the desktop has no stderr), and log what a bug report
/// needs. The file is appended to, so a second instance that exits at
/// once does not wipe the log of the running one. Logs a failure.
pub fn to_file(name: &str) {
    let path = crate::config::state_dir().join(name);
    match LogFile::open(path.clone()) {
        Ok(file) => {
            let _ = FILE.set(Mutex::new(file));
            log::info!(
                "{} {} started: {}",
                PREFIX.get().copied().unwrap_or("nyxov"),
                env!("CARGO_PKG_VERSION"),
                system()
            );
        }
        Err(e) => log::warn!("log file {}: {e}", path.display()),
    }
}

/// Let this process rotate its log file. Call once it is sure to stay (a
/// second starter must not touch the log of the running one) and after
/// `crash::begin`, which looks for the last crash in the file.
pub fn allow_rotation() {
    ROTATE.store(true, Ordering::Relaxed);
}

/// The OS, the session and the package kind, for the first log line.
pub(crate) fn system() -> &'static str {
    static LINE: OnceLock<String> = OnceLock::new();
    LINE.get_or_init(system_line)
}

fn system_line() -> String {
    // The same marks as `InstallKind` in the UI.
    let exe = std::env::current_exe().unwrap_or_default();
    let package = if std::env::var_os("APPIMAGE").is_some() {
        "AppImage"
    } else if std::env::var_os("FLATPAK_ID").is_some() {
        "Flatpak"
    } else if in_store() {
        "Store"
    } else if exe.with_file_name("unins000.exe").is_file() {
        "installer"
    } else if exe.with_file_name("nyxov-portable.txt").is_file() {
        "portable"
    } else if cfg!(debug_assertions) || exe.components().any(|c| c.as_os_str() == "target") {
        "dev"
    } else {
        "native"
    };
    format!("{}, {package}", os())
}

#[cfg(windows)]
fn in_store() -> bool {
    crate::store::folder().is_some()
}

#[cfg(not(windows))]
fn in_store() -> bool {
    false
}

#[cfg(windows)]
fn os() -> String {
    let build = registry_string(windows::core::w!("CurrentBuildNumber"));
    let name = registry_string(windows::core::w!("DisplayVersion"));
    match (build, name) {
        // Windows 11 still calls itself Windows 10 in the registry.
        (Some(build), name) => {
            let version = if build.parse().unwrap_or(0) >= 22000 {
                11
            } else {
                10
            };
            let name = name.unwrap_or_default();
            format!("Windows {version} {name} (build {build})").replace("  ", " ")
        }
        _ => "Windows".into(),
    }
}

/// A text value of the Windows version key. `cmd /C ver` started a process
/// for this at each start.
#[cfg(windows)]
fn registry_string(value: windows::core::PCWSTR) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

    let mut buf = [0u16; 64];
    let mut bytes = size_of_val(&buf) as u32;
    // SAFETY: both names are NUL-terminated, `buf` holds `bytes` bytes, and
    // the call ends the text with a NUL.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows::core::w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .ok()
    .ok()?;
    let len = buf.iter().position(|&c| c == 0)?;
    Some(String::from_utf16_lossy(&buf[..len]))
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

static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Log the time since the first call (the start of `main`) for a startup
/// phase. The daemon and the UI use it; a bug report shows where a slow
/// start spends its time.
pub fn startup_mark(phase: &str) {
    let ms = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis();
    log::info!("startup: {phase} {ms} ms");
}

#[cfg(test)]
mod tests {
    use super::{LogFile, ROTATE_BYTES, redact, redact_folded};
    use std::io::Write as _;

    #[cfg(windows)]
    #[test]
    fn the_windows_version_has_a_build() {
        let os = super::os();
        assert!(os.contains("(build "), "{os}");
    }

    #[test]
    fn a_full_log_rotates_while_open_only_when_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.log");
        let old = dir.path().join("x.log.old");
        let read = |p| std::fs::read_to_string(p).unwrap();
        std::fs::write(&path, "a".repeat(ROTATE_BYTES as usize)).unwrap();
        let mut log = LogFile::open(path.clone()).unwrap();
        // The crash handler keeps its own handle.
        let mut crash = std::fs::File::options().append(true).open(&path).unwrap();

        log.write_line("second starter", false);
        log.write_line("second starter", false);
        assert!(!old.exists());

        log.write_line("after", true);
        writeln!(crash, "crash").unwrap();
        log.write_line("last", true);
        assert_eq!(read(&path), "after\ncrash\nlast\n");
        assert!(read(&old).ends_with("second starter\nsecond starter\n"));

        // Emptied by another process: the count is too high, `.old` stays.
        log.size = ROTATE_BYTES + 1;
        log.write_line("more", true);
        assert_eq!(read(&path), "after\ncrash\nlast\nmore\n");
        assert!(read(&old).ends_with("second starter\n"));
        assert_eq!(log.size, read(&path).len() as u64);
    }

    #[test]
    fn the_home_folder_shows_as_a_tilde() {
        assert_eq!(
            redact("clips go to /home/ann/Videos/Nyxov", Some("/home/ann")),
            "clips go to ~/Videos/Nyxov"
        );
        assert_eq!(redact("no path", None), "no path");
    }

    #[test]
    fn a_windows_home_matches_any_case_and_slash() {
        let home = r"C:\Users\Ann";
        assert_eq!(
            redact_folded(r"saved c:\users\ANN\Videos and C:/Users/Ann/x", home),
            r"saved ~\Videos and ~/x"
        );
    }

    #[test]
    fn a_non_ascii_windows_home_is_redacted() {
        // `İ` lowercases to two chars, so a lowercased copy of the line
        // has other byte offsets.
        let home = r"C:\Users\İrem Öz";
        assert_eq!(
            redact_folded(r"x C:\USERS\İREM öz\Videos ü", home),
            r"x ~\Videos ü"
        );
        assert_eq!(
            redact_folded("ünïcödé İ no home", home),
            "ünïcödé İ no home"
        );
        assert_eq!(redact_folded(r"C:\Users\İre", home), r"C:\Users\İre");
    }

    #[test]
    fn a_debug_printed_windows_home_is_redacted() {
        let path = std::path::PathBuf::from(r"C:\Users\Ann\Videos\Nyxov");
        let line = format!("config: Config {{ save_dir: {path:?} }}");
        assert_eq!(
            redact_folded(&line, r"C:\Users\Ann"),
            r#"config: Config { save_dir: "~\\Videos\\Nyxov" }"#
        );
    }
}
