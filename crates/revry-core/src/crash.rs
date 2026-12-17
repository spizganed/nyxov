//! Crash records. Native crashes (a GPU driver, D3D, FFmpeg) leave a line
//! in the program log and, on Windows, a minidump in `<state>/crashes`.
//! An unclean exit leaves `<state>/<name>.running` behind; the next start
//! turns it into `<state>/last-crash.toml` for the UI to show.

use std::fmt::Write as _;
use std::fs::File;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::config::state_dir;

/// Newest dumps kept in `crashes/`.
#[cfg(windows)]
const KEEP_DUMPS: usize = 5;
/// Log lines copied into a report.
const TAIL_LINES: usize = 50;
const REPORT: &str = "last-crash.toml";

static LOG: OnceLock<File> = OnceLock::new();
/// The main thread panicked: the exit is not clean, even if `main` returns.
static PANICKED: AtomicBool = AtomicBool::new(false);

/// What the last unclean exit left behind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashReport {
    /// Program that closed: `revry-ui` or `revry-daemon`.
    pub app: String,
    /// Unix time the next start found the marker.
    pub time: u64,
    /// Last `crash:` or `panic:` line of the log, if any.
    pub line: Option<String>,
    /// Version and OS, for the bug report.
    pub version: String,
    pub os: String,
    /// The last lines of the program log.
    pub log_tail: String,
}

impl CrashReport {
    /// The report as text to copy into a bug report.
    pub fn text(&self) -> String {
        let when = i64::try_from(self.time)
            .ok()
            .and_then(|s| jiff::Timestamp::from_second(s).ok())
            .map_or_else(|| self.time.to_string(), |t| t.to_string());
        let mut out = format!(
            "{} {} closed unexpectedly at {when}\nOS: {}\n",
            self.app, self.version, self.os
        );
        if let Some(line) = &self.line {
            let _ = writeln!(out, "Last crash line: {line}");
        }
        let _ = write!(out, "\nLog tail:\n{}", self.log_tail);
        out
    }
}

/// The report of the last unclean exit, until [`dismiss_last_crash`].
pub fn last_crash() -> Option<CrashReport> {
    let text = std::fs::read_to_string(state_dir().join(REPORT)).ok()?;
    toml::from_str(&text).ok()
}

/// Forget the last report.
pub fn dismiss_last_crash() {
    let _ = std::fs::remove_file(state_dir().join(REPORT));
}

/// Marks a running program. Dropping it (a normal return) removes the
/// marker; hold it for the whole run.
#[must_use = "dropping the guard right away marks a clean exit"]
pub struct Guard(&'static str);

impl Drop for Guard {
    fn drop(&mut self) {
        end(self.0);
    }
}

/// Mark `name` as running. If the marker of an earlier run is still there
/// and its process is gone, that run crashed: write `last-crash.toml`.
pub fn begin(name: &'static str) -> Guard {
    let path = marker_path(name);
    let old = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| parse_marker(&s));
    let me = std::process::id();
    if let Some(old) = old {
        if is_stale(old.pid, me, pid_alive) {
            log::warn!("{name} closed unexpectedly last time (pid {})", old.pid);
            record(name);
        } else if old.pid != me {
            // Another instance runs: leave its marker alone.
            return Guard(name);
        }
    }
    let now = unix_now();
    if let Err(e) = std::fs::write(&path, format!("pid={me}\nstart={now}\n")) {
        log::warn!("cannot write {}: {e}", path.display());
    }
    Guard(name)
}

/// Remove the marker of `name` if this process wrote it, unless the main
/// thread panicked.
pub fn end(name: &str) {
    if PANICKED.load(Ordering::Relaxed) {
        return;
    }
    let path = marker_path(name);
    let mine = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| parse_marker(&s))
        .is_some_and(|m| m.pid == std::process::id());
    if mine {
        let _ = std::fs::remove_file(path);
    }
}

/// The pid of a marker whose process died without [`end`] (a crash or a
/// kill), for the daemon watchdog.
pub fn stale_pid(name: &str) -> Option<u32> {
    let m = parse_marker(&std::fs::read_to_string(marker_path(name)).ok()?)?;
    is_stale(m.pid, std::process::id(), pid_alive).then_some(m.pid)
}

/// The pid in the marker of `name`, if there is one.
pub fn marker_pid(name: &str) -> Option<u32> {
    parse_marker(&std::fs::read_to_string(marker_path(name)).ok()?).map(|m| m.pid)
}

/// Called by the panic hook. A panic on the main thread ends the program.
pub(crate) fn note_panic() {
    if std::thread::current().name() == Some("main") {
        PANICKED.store(true, Ordering::Relaxed);
    }
}

fn marker_path(name: &str) -> PathBuf {
    state_dir().join(format!("{name}.running"))
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Debug, PartialEq, Eq)]
struct Marker {
    pid: u32,
    start: u64,
}

fn parse_marker(text: &str) -> Option<Marker> {
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .and_then(|v| v.trim().parse().ok())
    };
    Some(Marker {
        pid: u32::try_from(field("pid")?).ok()?,
        start: field("start").unwrap_or(0),
    })
}

/// A marker pid that is not this process and no longer runs.
fn is_stale(pid: u32, me: u32, alive: impl Fn(u32) -> bool) -> bool {
    pid != me && !alive(pid)
}

/// The last `n` lines of `text`.
fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The last log line that records a native crash or a panic.
fn crash_line(tail: &str) -> Option<String> {
    tail.lines()
        .rev()
        .find(|l| l.contains("crash:") || l.contains("panic:"))
        .map(str::to_string)
}

fn record(name: &str) {
    let log = std::fs::read_to_string(state_dir().join(format!("{name}.log"))).unwrap_or_default();
    let log_tail = tail(&log, TAIL_LINES);
    let report = CrashReport {
        app: name.to_string(),
        time: unix_now(),
        line: crash_line(&log_tail),
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: crate::logger::system().to_string(),
        log_tail,
    };
    match toml::to_string(&report) {
        Ok(s) => {
            if let Err(e) = std::fs::write(state_dir().join(REPORT), s) {
                log::warn!("cannot write {REPORT}: {e}");
            }
        }
        Err(e) => log::warn!("cannot encode {REPORT}: {e}"),
    }
}

#[cfg(any(windows, test))]
/// Dump file names (`<name>-<unix time>.dmp`) to delete so `keep` remain,
/// oldest first by the time in the name.
fn stale_dumps(names: &[String], keep: usize) -> Vec<String> {
    let mut dumps: Vec<(u64, &String)> = names
        .iter()
        .filter_map(|n| {
            let t = n.strip_suffix(".dmp")?.rsplit('-').next()?.parse().ok()?;
            Some((t, n))
        })
        .collect();
    dumps.sort();
    let extra = dumps.len().saturating_sub(keep);
    dumps
        .into_iter()
        .take(extra)
        .map(|(_, n)| n.clone())
        .collect()
}

#[cfg(windows)]
fn prune_dumps(dir: &std::path::Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let names: Vec<String> = rd
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    for n in stale_dumps(&names, keep) {
        let _ = std::fs::remove_file(dir.join(n));
    }
}

/// A fixed buffer for `write!` where the crash handlers cannot allocate.
struct Buf {
    bytes: [u8; 256],
    len: usize,
}

impl Buf {
    fn new() -> Self {
        Self {
            bytes: [0; 256],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl std::fmt::Write for Buf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Catch native crashes of this program: a line in `<name>.log`, and a
/// minidump on Windows. Call after `logger::to_file`.
pub fn install(name: &'static str) {
    let dir = state_dir();
    if let Ok(f) = File::options()
        .create(true)
        .append(true)
        .open(dir.join(format!("{name}.log")))
    {
        let _ = LOG.set(f);
    }
    sys::install(name, &dir);
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: plain handle calls; the handle is closed.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == STILL_ACTIVE
    }
}

#[cfg(unix)]
mod sys {
    use std::os::fd::AsRawFd;
    use std::path::Path;

    use super::{Buf, LOG};

    const SIGNALS: [libc::c_int; 5] = [
        libc::SIGSEGV,
        libc::SIGBUS,
        libc::SIGILL,
        libc::SIGFPE,
        libc::SIGABRT,
    ];

    /// Async-signal-safe: a stack buffer, `write`, `signal`, `raise`.
    extern "C" fn on_signal(sig: libc::c_int) {
        use std::fmt::Write as _;
        if let Some(f) = LOG.get() {
            let mut b = Buf::new();
            let _ = writeln!(b, "crash: signal {sig}");
            // SAFETY: the fd stays open for the life of the process.
            unsafe {
                libc::write(
                    f.as_raw_fd(),
                    b.as_bytes().as_ptr().cast(),
                    b.as_bytes().len(),
                )
            };
        }
        // SAFETY: restore the default action and take it.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
    }

    pub fn install(_name: &str, _dir: &Path) {
        for sig in SIGNALS {
            // SAFETY: a zeroed sigaction with a handler that only calls
            // async-signal-safe functions.
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                sa.sa_flags = libc::SA_NODEFER | libc::SA_RESETHAND;
                libc::sigemptyset(&mut sa.sa_mask);
                libc::sigaction(sig, &sa, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::fmt::Write as _;
    use std::io::Write as _;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Diagnostics::Debug::{
        EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpNormal, MiniDumpWriteDump,
        SetUnhandledExceptionFilter,
    };
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
    };
    use windows::core::PCWSTR;

    use super::{Buf, KEEP_DUMPS, LOG, prune_dumps, unix_now};

    static DIR: OnceLock<PathBuf> = OnceLock::new();
    static NAME: OnceLock<&'static str> = OnceLock::new();
    static ENTERED: AtomicBool = AtomicBool::new(false);

    pub fn install(name: &'static str, dir: &Path) {
        let crashes = dir.join("crashes");
        let _ = std::fs::create_dir_all(&crashes);
        prune_dumps(&crashes, KEEP_DUMPS);
        let _ = DIR.set(crashes);
        let _ = NAME.set(name);
        // SAFETY: the filter is an `extern "system"` function of this crate.
        unsafe { SetUnhandledExceptionFilter(Some(filter)) };
    }

    /// Runs in a broken process: the log line comes first and needs no
    /// allocation; the dump may allocate a little.
    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        const EXECUTE_HANDLER: i32 = 1;
        if ENTERED.swap(true, Ordering::SeqCst) {
            return EXECUTE_HANDLER;
        }
        // SAFETY: Windows passes valid pointers (checked for null).
        let (code, addr) = unsafe {
            let rec = info
                .as_ref()
                .map_or(std::ptr::null(), |i| i.ExceptionRecord);
            rec.as_ref().map_or((0, 0), |r| {
                (r.ExceptionCode.0 as u32, r.ExceptionAddress as usize)
            })
        };
        let mut b = Buf::new();
        let _ = write!(b, "crash: exception {code:#010x} at {addr:#x}");
        module(addr, &mut b);
        let _ = writeln!(b);
        if let Some(mut f) = LOG.get() {
            let _ = f.write_all(b.as_bytes());
        }
        dump(info);
        EXECUTE_HANDLER
    }

    /// Append ` in <module file name>` for the module that holds `addr`.
    fn module(addr: usize, b: &mut Buf) {
        let mut path = [0u16; 260];
        // SAFETY: `addr` is only looked up, the refcount stays unchanged.
        let len = unsafe {
            let mut m = Default::default();
            let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
            if GetModuleHandleExW(flags, PCWSTR(addr as *const u16), &mut m).is_err() {
                return;
            }
            GetModuleFileNameW(Some(m), &mut path) as usize
        };
        let path = &path[..len.min(260)];
        let base = path
            .iter()
            .rposition(|&c| c == u16::from(b'\\'))
            .map_or(0, |i| i + 1);
        let _ = b.write_str(" in ");
        for c in char::decode_utf16(path[base..].iter().copied()) {
            let _ = b.write_char(c.unwrap_or('?'));
        }
    }

    fn dump(info: *const EXCEPTION_POINTERS) {
        let (Some(dir), Some(name)) = (DIR.get(), NAME.get()) else {
            return;
        };
        let Ok(file) = std::fs::File::create(dir.join(format!("{name}-{}.dmp", unix_now()))) else {
            return;
        };
        let ex = MINIDUMP_EXCEPTION_INFORMATION {
            // SAFETY: plain thread id query.
            ThreadId: unsafe { GetCurrentThreadId() },
            ExceptionPointers: info.cast_mut(),
            ClientPointers: false.into(),
        };
        // SAFETY: the process and file handles are valid; `ex` outlives the call.
        let _ = unsafe {
            MiniDumpWriteDump(
                GetCurrentProcess(),
                GetCurrentProcessId(),
                HANDLE(file.as_raw_handle()),
                MiniDumpNormal,
                Some(&ex),
                None,
                None,
            )
        };
        drop(file);
        prune_dumps(dir, KEEP_DUMPS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> CrashReport {
        CrashReport {
            app: "revry-ui".into(),
            time: 1_700_000_000,
            line: Some("crash: signal 11".into()),
            version: "1.2.3".into(),
            os: "Test OS".into(),
            log_tail: "a\nb".into(),
        }
    }

    #[test]
    fn marker_parsing() {
        assert_eq!(
            parse_marker("pid=42\nstart=1700\n"),
            Some(Marker {
                pid: 42,
                start: 1700
            })
        );
        assert_eq!(parse_marker("pid=7"), Some(Marker { pid: 7, start: 0 }));
        assert_eq!(parse_marker("start=1"), None);
        assert_eq!(parse_marker("pid=x"), None);
    }

    #[test]
    fn a_dead_pid_means_a_crash() {
        assert!(is_stale(10, 99, |_| false));
        assert!(!is_stale(10, 99, |_| true));
        // Same pid: an exec restart, not a crash.
        assert!(!is_stale(99, 99, |_| false));
    }

    #[test]
    fn this_process_is_alive() {
        assert!(pid_alive(std::process::id()));
    }

    #[test]
    fn dumps_keep_the_newest() {
        let names: Vec<String> = (1..=8)
            .map(|t| format!("revry-ui-{}.dmp", t * 100))
            .chain(["notes.txt".to_string()])
            .collect();
        assert_eq!(
            stale_dumps(&names, 5),
            ["revry-ui-100.dmp", "revry-ui-200.dmp", "revry-ui-300.dmp"]
        );
        assert!(stale_dumps(&names, 20).is_empty());
    }

    #[test]
    fn tail_and_crash_line() {
        let log = "one\ntwo\ncrash: signal 11\nthree";
        assert_eq!(tail(log, 2), "crash: signal 11\nthree");
        assert_eq!(crash_line(log).as_deref(), Some("crash: signal 11"));
        assert_eq!(crash_line("fine"), None);
    }

    #[test]
    fn report_text_has_version_os_and_tail() {
        let t = report().text();
        assert!(t.contains("revry-ui 1.2.3 closed unexpectedly"));
        assert!(t.contains("OS: Test OS"));
        assert!(t.contains("Last crash line: crash: signal 11"));
        assert!(t.ends_with("a\nb"));
    }

    #[test]
    fn report_round_trips_through_toml() {
        let r = report();
        let back: CrashReport = toml::from_str(&toml::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }
}
