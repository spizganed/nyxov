//! Crash records. Native crashes (a GPU driver, D3D, FFmpeg) leave a line
//! in the program log and, on Windows, a minidump in `<state>/crashes`.
//! An unclean exit leaves `<state>/<name>.running` behind. If the log has
//! a `crash: pid <pid> ...` line of that process (a panic on the main
//! thread, a fatal signal, a Windows exception), the next start turns it
//! into `<state>/last-crash.toml` for the UI to show. A process that was
//! only killed (SIGTERM, SIGKILL, logout) leaves no such line: no notice.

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
    /// Program that closed: `nyxov-ui` or `nyxov-daemon`.
    pub app: String,
    /// Unix time the next start found the marker.
    pub time: u64,
    /// The `crash:` line of the dead process.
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

/// Mark `name` as running. If the marker of an earlier run is still there,
/// its process is gone and the log holds its crash line, write
/// `last-crash.toml`.
pub fn begin(name: &'static str) -> Guard {
    let path = marker_path(name);
    let old = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| parse_marker(&s));
    let me = std::process::id();
    if let Some(old) = old {
        if is_stale(old.pid, me, pid_alive) {
            if record(name, old.pid) {
                log::warn!("{name} crashed last time (pid {})", old.pid);
            } else {
                log::info!("{name} was killed last time (pid {})", old.pid);
            }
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
        log::error!("crash: pid {} main thread panicked", std::process::id());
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

/// The last log line that records a crash of process `pid`.
fn crash_line(tail: &str, pid: u32) -> Option<String> {
    let key = format!("crash: pid {pid} ");
    tail.lines()
        .rev()
        .find(|l| l.contains(&key))
        .map(str::to_string)
}

/// Write `last-crash.toml` if the log shows that `pid` crashed. Returns
/// whether it did.
fn record(name: &str, pid: u32) -> bool {
    // A crash can cut a character in two.
    let log = std::fs::read(state_dir().join(format!("{name}.log"))).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    let log_tail = tail(&log, TAIL_LINES);
    let Some(line) = crash_line(&log_tail, pid) else {
        return false;
    };
    let report = CrashReport {
        app: name.to_string(),
        time: unix_now(),
        line: Some(line),
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: crate::logger::system().to_string(),
        log_tail,
    };
    match toml::to_string(&report) {
        Ok(s) => {
            let write = crate::config::private_options()
                .write(true)
                .create(true)
                .truncate(true)
                .open(state_dir().join(REPORT))
                .and_then(|mut f| std::io::Write::write_all(&mut f, s.as_bytes()));
            if let Err(e) = write {
                log::warn!("cannot write {REPORT}: {e}");
            }
        }
        Err(e) => log::warn!("cannot encode {REPORT}: {e}"),
    }
    true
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
    if let Ok(f) = crate::config::private_options()
        .create(true)
        .append(true)
        .open(dir.join(format!("{name}.log")))
    {
        let _ = LOG.set(f);
    }
    sys::install(name, &dir);
}

/// After a crash, start this program again with the argument `arg`, if it ran
/// for a minute by then. Call it once at the start.
#[cfg(windows)]
pub fn restart_with(arg: &'static str) {
    match std::env::current_exe() {
        Ok(exe) => {
            let _ = sys::RESTART.set((exe, arg, std::time::Instant::now()));
        }
        Err(e) => log::warn!("no restart after a crash: {e}"),
    }
}

/// The program is about to end: a crash from now on does not start it again.
#[cfg(windows)]
pub fn no_restart() {
    sys::STOPPING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Nyxov runs with this pid. After a restart of the PC, the pid of an old
/// marker can belong to any other program.
#[cfg(target_os = "linux")]
fn pid_alive(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/comm")).is_ok_and(|name| is_ours(&name))
}

#[cfg(any(target_os = "linux", windows))]
fn is_ours(program: &[u8]) -> bool {
    program
        .to_ascii_lowercase()
        .windows(5)
        .any(|w| w == b"nyxov")
}

#[cfg(all(unix, not(target_os = "linux")))]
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
        GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: plain handle calls; the handle is closed.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let name = windows::core::PWSTR(path.as_mut_ptr());
        let named = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, name, &mut len).is_ok();
        let _ = CloseHandle(h);
        let path = String::from_utf16_lossy(&path[..len as usize]);
        let program = path.rsplit('\\').next().unwrap_or_default();
        ok && code == STILL_ACTIVE && named && is_ours(program.as_bytes())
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
            // SAFETY: getpid is async-signal-safe.
            let pid = unsafe { libc::getpid() };
            let _ = writeln!(b, "crash: pid {pid} signal {sig}");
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
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::{Duration, Instant};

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
    /// The thread that crashed first, 0 before.
    static CRASHED: AtomicU32 = AtomicU32::new(0);
    /// See [`super::restart_with`].
    pub static RESTART: OnceLock<(PathBuf, &'static str, Instant)> = OnceLock::new();
    /// See [`super::no_restart`].
    pub static STOPPING: AtomicBool = AtomicBool::new(false);
    /// A program that crashes earlier is not started again: no endless loop.
    pub const MIN_RUN: Duration = Duration::from_secs(60);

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
        // SAFETY: plain thread id query.
        let me = unsafe { GetCurrentThreadId() };
        match CRASHED.compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => {}
            // This handler crashed itself.
            Err(first) if first == me => return EXECUTE_HANDLER,
            // Another thread crashed too: its return would end the process
            // before the first one has written all. With a limit: this thread
            // can hold the heap lock that the first one waits for.
            Err(_) => {
                std::thread::sleep(Duration::from_secs(10));
                return EXECUTE_HANDLER;
            }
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
        let pid = std::process::id();
        let _ = write!(b, "crash: pid {pid} exception {code:#010x} at {addr:#x}");
        module(addr, &mut b);
        let _ = writeln!(b);
        if let Some(mut f) = LOG.get() {
            let _ = f.write_all(b.as_bytes());
        }
        dump(info);
        if let Some((exe, arg, started)) = RESTART.get()
            && started.elapsed() >= MIN_RUN
            && !STOPPING.load(Ordering::SeqCst)
        {
            let _ = Command::new(exe)
                .arg(arg)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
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
            app: "nyxov-ui".into(),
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
        // Another program with the pid of an old marker.
        #[cfg(target_os = "linux")]
        {
            let mut other = std::process::Command::new("sleep")
                .arg("5")
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            let alive = pid_alive(other.id());
            let _ = other.kill();
            let _ = other.wait();
            assert!(!alive);
        }
    }

    #[test]
    fn dumps_keep_the_newest() {
        let names: Vec<String> = (1..=8)
            .map(|t| format!("nyxov-ui-{}.dmp", t * 100))
            .chain(["notes.txt".to_string()])
            .collect();
        assert_eq!(
            stale_dumps(&names, 5),
            ["nyxov-ui-100.dmp", "nyxov-ui-200.dmp", "nyxov-ui-300.dmp"]
        );
        assert!(stale_dumps(&names, 20).is_empty());
    }

    #[test]
    fn tail_and_crash_line() {
        let log = "one\ntwo\ncrash: pid 12 signal 11\nthree";
        assert_eq!(tail(log, 2), "crash: pid 12 signal 11\nthree");
        assert_eq!(
            crash_line(log, 12).as_deref(),
            Some("crash: pid 12 signal 11")
        );
        // Another pid (an older crash, a prefix of the pid) does not count.
        assert_eq!(crash_line(log, 1), None);
        assert_eq!(crash_line(log, 99), None);
        assert_eq!(crash_line("fine", 12), None);
    }

    #[test]
    fn a_marker_without_a_crash_line_gives_no_report() {
        let dir = std::env::temp_dir().join(format!("nyxov-crash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: only this test sets NYXOV_STATE_DIR.
        unsafe { std::env::set_var("NYXOV_STATE_DIR", &dir) };
        std::fs::write(dir.join("t.log"), "info: started\ninfo: stopping\n").unwrap();
        assert!(!record("t", 4242));
        assert!(!dir.join(REPORT).exists());
        std::fs::write(dir.join("t.log"), "x\ncrash: pid 4242 signal 11\n").unwrap();
        assert!(record("t", 4242));
        assert!(dir.join(REPORT).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn report_text_has_version_os_and_tail() {
        let t = report().text();
        assert!(t.contains("nyxov-ui 1.2.3 closed unexpectedly"));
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
