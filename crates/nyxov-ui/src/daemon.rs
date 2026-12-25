//! Daemon link: `Status` polling over IPC, Resume, Shrink jobs, and
//! starting `nyxov-daemon` when it does not run.

use std::ffi::OsStr;
use std::io;
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nyxov_core::ipc::{self, DirectCapture, IpcStream, Request, Response, ShrinkEdit, StatusInfo};

/// IPC read and write timeout. The daemon answers `Status` at once.
const IPC_TIMEOUT: Duration = Duration::from_secs(2);

/// What the UI knows about the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonState {
    /// No answer yet (first poll).
    Unknown,
    /// The socket does not answer.
    NotRunning,
    /// The UI started the daemon and waits for its socket.
    Starting,
    Running(StatusInfo),
    /// The daemon runs another protocol version (e.g. before an update).
    Outdated(String),
    /// The daemon answered with an error, or the start failed.
    Failed(String),
}

/// The status footer content, from the state. Pure, so tests cover it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterView {
    pub tone: Tone,
    /// Short status text.
    pub text: String,
    /// A second line with the reason or the next step.
    pub hint: Option<String>,
    pub action: Option<FooterAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Live recording: vermilion.
    Live,
    /// Recording with a warning (e.g. hotkey unbound/clash).
    Warn,
    Quiet,
    Error,
    /// A wait with a spinner.
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterAction {
    StartDaemon,
    Pause,
    Resume,
}

impl FooterAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::StartDaemon => crate::i18n::t("Start"),
            Self::Pause => crate::i18n::t("Stop recording"),
            Self::Resume => crate::i18n::t("Start recording"),
        }
    }
}

impl DaemonState {
    /// The content of a buffer that is short for lack of room.
    pub fn capped_seconds(&self) -> Option<u32> {
        match self {
            Self::Running(s) if s.capped => Some(s.buffer_seconds),
            _ => None,
        }
    }

    pub fn direct_capture(&self) -> DirectCapture {
        match self {
            Self::Running(s) => s.direct_capture,
            _ => DirectCapture::Off,
        }
    }

    /// One-word status for the top bar pill; the footer text is the tooltip.
    pub fn short(&self) -> String {
        use crate::i18n::t;
        match self {
            Self::Unknown | Self::Starting => t("Starting").into(),
            Self::NotRunning => t("Offline").into(),
            Self::Failed(_) | Self::Outdated(_) => t("Error").into(),
            Self::Running(s) if s.halted => t("Stopped").into(),
            Self::Running(s) if s.paused => t("Paused").into(),
            Self::Running(s) if s.buffering => format!("{}s", s.buffer_seconds),
            Self::Running(_) => t("Waiting").into(),
        }
    }

    pub fn footer(&self) -> FooterView {
        let view = |tone, text: &str, hint: Option<&str>, action| FooterView {
            tone,
            text: text.to_string(),
            hint: hint.map(str::to_string),
            action,
        };
        let mut footer = match self {
            Self::Unknown => view(
                Tone::Busy,
                crate::i18n::t("Connecting to the recorder"),
                None,
                None,
            ),
            Self::NotRunning => view(
                Tone::Error,
                crate::i18n::t("Recorder not running"),
                Some(crate::i18n::t("No replay buffer. Start it to record.")),
                Some(FooterAction::StartDaemon),
            ),
            Self::Starting => view(
                Tone::Busy,
                crate::i18n::t("Starting the recorder"),
                None,
                None,
            ),
            Self::Failed(msg) | Self::Outdated(msg) => FooterView {
                tone: Tone::Error,
                text: crate::i18n::t("Recorder error").into(),
                hint: Some(msg.clone()),
                action: Some(FooterAction::StartDaemon),
            },
            Self::Running(s) if s.halted => view(
                Tone::Quiet,
                crate::i18n::t("Capture stopped"),
                Some(crate::i18n::t(
                    "The screen share was cancelled. Start recording to pick a screen.",
                )),
                Some(FooterAction::Resume),
            ),
            Self::Running(s) if s.paused => view(
                Tone::Quiet,
                crate::i18n::t("Recording stopped"),
                Some(crate::i18n::t("The replay buffer is off.")),
                Some(FooterAction::Resume),
            ),
            Self::Running(s) if s.buffering => FooterView {
                tone: if s.hotkey_hint.is_some() {
                    Tone::Warn
                } else {
                    Tone::Live
                },
                text: crate::i18n::tf("REC · {0}s", &[&s.buffer_seconds]),
                hint: None,
                action: Some(FooterAction::Pause),
            },
            Self::Running(s) => view(
                if s.hotkey_hint.is_some() {
                    Tone::Warn
                } else {
                    Tone::Quiet
                },
                crate::i18n::t("Waiting for capture"),
                Some(crate::i18n::t("The buffer starts when capture starts.")),
                None,
            ),
        };
        if let Self::Running(s) = self
            && let Some(key_hint) = &s.hotkey_hint
        {
            footer.hint = Some(match footer.hint.take() {
                Some(own) => format!("{own} {key_hint}"),
                None => key_hint.clone(),
            });
        }
        footer
    }
}

fn open(socket: &Path) -> io::Result<IpcStream> {
    let stream = IpcStream::connect(socket)?;
    stream.set_read_timeout(Some(IPC_TIMEOUT))?;
    stream.set_write_timeout(Some(IPC_TIMEOUT))?;
    Ok(stream)
}

fn exchange(stream: &mut IpcStream, req: &Request) -> io::Result<Response> {
    ipc::write_frame(stream, req)?;
    ipc::read_frame(stream)
}

/// Send one request and read the answer.
pub fn request(socket: &Path, req: &Request) -> io::Result<Response> {
    exchange(&mut open(socket)?, req)
}

/// The connection that `poll` keeps between calls.
static STATUS_LINK: Mutex<Option<(PathBuf, IpcStream)>> = Mutex::new(None);

/// `Status` over the kept connection. A dead one is replaced once.
fn request_status(socket: &Path) -> io::Result<Response> {
    let mut slot = STATUS_LINK.lock().unwrap_or_else(|e| e.into_inner());
    let kept = slot.take().filter(|(path, _)| path == socket);
    let reused = kept.is_some();
    let mut stream = match kept {
        Some((_, stream)) => stream,
        None => open(socket)?,
    };
    let mut res = exchange(&mut stream, &Request::Status);
    if res.is_err() && reused {
        stream = open(socket)?;
        res = exchange(&mut stream, &Request::Status);
    }
    if res.is_ok() {
        *slot = Some((socket.to_path_buf(), stream));
    }
    res
}

/// Ask the daemon to flush the replay buffer to a clip file. Uses the longer
/// clip-save timeout because writing the buffer to disk can take several seconds.
pub fn save_clip(socket: &Path) -> io::Result<Response> {
    let mut stream = IpcStream::connect(socket)?;
    stream.set_read_timeout(ipc::reply_timeout(&Request::Clip))?;
    stream.set_write_timeout(Some(IPC_TIMEOUT))?;
    ipc::write_frame(&mut stream, &Request::Clip)?;
    ipc::read_frame(&mut stream)
}

/// Cancels a running `shrink` call. The daemon stops the job when the
/// client closes the socket.
#[derive(Clone, Default)]
pub struct ShrinkCancel {
    cancelled: Arc<AtomicBool>,
    stream: Arc<Mutex<Option<IpcStream>>>,
}

impl std::fmt::Debug for ShrinkCancel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShrinkCancel")
            .field("cancelled", &self.cancelled.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl ShrinkCancel {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(stream) = self.stream.lock().ok().and_then(|mut s| s.take()) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Send a Shrink job and wait for its end. It blocks for the whole job, so
/// there is no read timeout. `cancel` closes the socket. Intermediate
/// `Response::Progress` frames update `progress` (`f32` bits in `0.0..=1.0`).
pub fn shrink(
    socket: &Path,
    input: &Path,
    target_mb: u32,
    edit: ShrinkEdit,
    cancel: &ShrinkCancel,
    progress: &std::sync::atomic::AtomicU32,
) -> io::Result<Response> {
    let mut stream = IpcStream::connect(socket)?;
    stream.set_write_timeout(Some(IPC_TIMEOUT))?;
    if let Ok(mut slot) = cancel.stream.lock() {
        *slot = Some(stream.try_clone()?);
    }
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let req = Request::Shrink {
        input: input.to_path_buf(),
        target_mb,
        edit,
    };
    ipc::write_frame(&mut stream, &req)?;
    loop {
        match ipc::read_frame(&mut stream)? {
            Response::Progress(permille) => {
                let frac = (f32::from(permille) / 1000.0).clamp(0.0, 1.0);
                progress.store(frac.to_bits(), Ordering::Relaxed);
            }
            resp => return Ok(resp),
        }
    }
}

/// Poll once. A missing socket or a refused connection means not running.
pub fn poll(socket: &Path) -> DaemonState {
    match request_status(socket) {
        Ok(Response::Status(s)) => DaemonState::Running(s),
        Ok(Response::Error(e)) => DaemonState::Failed(e),
        Ok(other) => DaemonState::Failed(crate::i18n::tf(
            "unexpected answer: {0}",
            &[&format!("{other:?}")],
        )),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            DaemonState::NotRunning
        }
        Err(e) if ipc::peer_version(&e).is_some_and(|v| v < ipc::PROTOCOL_VERSION) => {
            DaemonState::Outdated(e.to_string())
        }
        Err(e) => DaemonState::Failed(crate::i18n::tf(
            "Cannot read recorder status: {0}. Try restarting Nyxov.",
            &[&e],
        )),
    }
}

/// The daemon binary: next to this binary if it is there, else from `PATH`.
pub fn daemon_program() -> PathBuf {
    let bin = if cfg!(target_os = "windows") {
        "nyxov-daemon.exe"
    } else {
        "nyxov-daemon"
    };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(bin)))
        .filter(|path| path.exists())
        .unwrap_or_else(|| bin.into())
}

/// The CLI binary (`nyxov`): next to this binary if it is there, else from `PATH`.
pub fn cli_program() -> PathBuf {
    let bin = if cfg!(target_os = "windows") {
        "nyxov.exe"
    } else {
        "nyxov"
    };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(bin)))
        .filter(|path| path.exists())
        .unwrap_or_else(|| bin.into())
}

/// The result of one check of `nyxov doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckMark {
    Ok,
    Note,
    Skip,
    Fail,
}

/// The result lines of `nyxov doctor full`: `OK    Picture     buffer 7 s`,
/// and of its encoder test: `OK    HEVC (hevc_nvenc): 45.1 Mbit/s`.
pub fn check_lines(out: &str) -> Vec<(CheckMark, String, String)> {
    out.lines()
        .filter_map(|line| {
            let mark = match line.get(..5)?.trim_end() {
                "OK" => CheckMark::Ok,
                "NOTE" => CheckMark::Note,
                "SKIP" => CheckMark::Skip,
                "FAIL" => CheckMark::Fail,
                _ => return None,
            };
            let (name, text) = match line.get(6..17)? {
                n if n.contains([':', '(']) => line[6..].split_once(": ")?,
                n => (n, line.get(17..)?),
            };
            Some((mark, name.trim().to_string(), text.trim().to_string()))
        })
        .collect()
}

/// `nyxov doctor env`: its checks (`[OK] text`) and its facts
/// (`Kernel: 7.3`).
#[allow(clippy::type_complexity)]
pub fn env_lines(out: &str) -> (Vec<(CheckMark, String)>, Vec<(String, String)>) {
    let (mut checks, mut facts) = (Vec::new(), Vec::new());
    let mut block = false;
    for line in out.lines().map(str::trim) {
        if line.starts_with("```") {
            block = !block;
        } else if block {
            if let Some((name, value)) = line.split_once(": ") {
                facts.push((name.to_string(), value.to_string()));
            }
        } else if let Some((tag, text)) = line.strip_prefix('[').and_then(|l| l.split_once("] ")) {
            let mark = match tag {
                "OK" => CheckMark::Ok,
                "FIX" | "FAIL" => CheckMark::Fail,
                _ => CheckMark::Note,
            };
            checks.push((mark, text.to_string()));
        }
    }
    (checks, facts)
}

/// Run `nyxov doctor env` (`report` when `full`) and return its combined
/// diagnostic output.
pub fn run_doctor(full: bool) -> Result<String, String> {
    doctor(if full { "report" } else { "env" })
}

/// Run `nyxov doctor full`: test the running recorder and the encoders.
pub fn run_selfcheck() -> Result<String, String> {
    doctor("full")
}

fn doctor(mode: &str) -> Result<String, String> {
    let full = mode == "report";
    let program = cli_program();
    let mut cmd = Command::new(&program);
    cmd.args(["doctor", mode]).stdin(Stdio::null());
    if full {
        // The UI adds the newest-clip section with its own FFmpeg libs.
        cmd.arg("--stdout").env("NYXOV_REPORT_NO_CLIP", "1");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd
        .output()
        .map_err(|e| crate::i18n::tf("Cannot run {0} doctor: {1}.", &[&program.display(), &e]))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut text = stdout.trim_end().to_string();
    let err = stderr.trim();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(err);
    }
    if text.is_empty() {
        text = crate::i18n::tf(
            "{0} doctor exited with status {1} and produced no output.",
            &[&program.display(), &output.status],
        );
    }
    if full && output.status.success() {
        text = add_clip_section(text);
    }
    Ok(text)
}

/// Put the newest-clip section (probed with the linked FFmpeg, redacted like
/// the rest of the report) before the daemon log.
fn add_clip_section(text: String) -> String {
    let dir = nyxov_core::config::Config::load(&nyxov_core::config::config_path())
        .unwrap_or_default()
        .resolved_save_dir();
    let body = match nyxov_core::report::newest_clip(&dir, 2) {
        Some(clip) => crate::media::clip_report(&clip),
        None => "no clip in <save_dir>".into(),
    };
    let who = nyxov_core::redact::Identity::detect().with_save_dir(&dir);
    let body = nyxov_core::redact::redact(&body, &who);
    let section = format!("\n## Newest clip\n```text\n{}\n```\n", body.trim_end());
    match text.find("\n## Daemon log") {
        Some(i) => format!("{}{section}{}", &text[..i], &text[i..]),
        None => format!("{text}\n{section}"),
    }
}

/// The command that starts a daemon. In an AppImage it is `$APPIMAGE daemon`:
/// the daemon gets its own mount, so it outlives the UI instance. Else it is
/// `program` itself.
fn start_command(program: &Path, appimage: Option<&OsStr>) -> (PathBuf, Vec<&'static str>) {
    match appimage {
        Some(image) => (PathBuf::from(image), vec!["daemon"]),
        None => (program.to_path_buf(), Vec::new()),
    }
}

/// Start the daemon in its own process group, so it stays when the UI
/// closes; an AppImage daemon runs as a user service (`user_service`) when
/// it can. Its output goes to the journal of the session (inherited
/// stderr is closed on purpose: the UI has no terminal).
pub fn start(program: &Path) -> io::Result<()> {
    // A marker from before this start is not ours to restart.
    let before = nyxov_core::crash::marker_pid("nyxov-daemon");
    spawn(program)?;
    watch(program, before);
    Ok(())
}

fn spawn(program: &Path) -> io::Result<()> {
    let appimage = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty());
    let (program, args) = start_command(program, appimage.as_deref());
    let program = program.as_path();
    #[cfg(unix)]
    if appimage.is_some()
        && user_service(program, &args)
            .status()
            .is_ok_and(|s| s.success())
    {
        return Ok(());
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| {
        io::Error::new(
            e.kind(),
            crate::i18n::tf("Cannot start {0}: {1}", &[&program.display(), &e]),
        )
    })?;
    let _ = std::thread::Builder::new()
        .name("nyxov-ui-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// `program args` as a transient systemd user service with the UI's
/// environment. In the UI's app scope a stop of the scope (logout) sends
/// SIGTERM to the AppImage runtime too, which unmounts the image, and the
/// daemon dies of SIGBUS. `KillMode=process` stops the daemon alone; the
/// runtime then unmounts the image and exits by itself.
#[cfg(unix)]
fn user_service(program: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("systemd-run");
    cmd.args(["--user", "--collect", "--quiet", "--service-type=exec"])
        .args([
            "-p",
            "KillMode=process",
            "-p",
            "PartOf=graphical-session.target",
        ]);
    // A name alone takes the value from this process. One name that systemd
    // refuses (an exported bash function: `BASH_FUNC_which%%`) stops it all.
    for (name, _) in std::env::vars_os() {
        if valid_env_name(&name) {
            cmd.arg("-E").arg(name);
        }
    }
    cmd.arg("--")
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// A name that systemd takes: letters, digits and `_`, no digit first.
#[cfg(unix)]
fn valid_env_name(name: &std::ffi::OsStr) -> bool {
    let b = name.as_encoded_bytes();
    b.first().is_some_and(|c| !c.is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// Restarts allowed in [`RESTART_WINDOW`].
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(600);

/// Once the UI started a daemon: restart it when it dies without a clean
/// exit (its `nyxov-daemon.running` marker stays behind with a dead pid).
/// A Quit or Stop removes the marker, so it is not restarted. After
/// [`MAX_RESTARTS`] in [`RESTART_WINDOW`] it leaves that one dead and logs it;
/// one that the user starts later is watched again.
fn watch(program: &Path, before: Option<u32>) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let program = program.to_path_buf();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("nyxov-ui-watchdog".into())
            .spawn(move || {
                let mut handled = before;
                let mut restarts: Vec<Instant> = Vec::new();
                loop {
                    std::thread::sleep(Duration::from_secs(5));
                    let Some(pid) = nyxov_core::crash::stale_pid("nyxov-daemon") else {
                        continue;
                    };
                    if handled == Some(pid) {
                        continue;
                    }
                    handled = Some(pid);
                    restarts.retain(|t| t.elapsed() < RESTART_WINDOW);
                    if restarts.len() >= MAX_RESTARTS {
                        log::error!(
                            "daemon died again ({MAX_RESTARTS} restarts in {} min); not restarting",
                            RESTART_WINDOW.as_secs() / 60
                        );
                        continue;
                    }
                    restarts.push(Instant::now());
                    log::warn!("daemon (pid {pid}) died unexpectedly; restarting");
                    if let Err(e) = spawn(&program) {
                        log::error!("daemon restart: {e}");
                    }
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_lines_of_the_full_test() {
        let out = "Encoding GPU: 10de:1f08\n\
                   OK    Picture     buffer 7 s: fine\n\
                   FAIL  HEVC (hevc_nvenc): 45.1 Mbit/s, QP: 13\n\
                   SKIP  AV1: this GPU cannot\n\
                   All 2 checks passed (1 skipped)";
        let line = |m, n: &str, t: &str| (m, n.to_string(), t.to_string());
        assert_eq!(
            check_lines(out),
            [
                line(CheckMark::Ok, "Picture", "buffer 7 s: fine"),
                line(CheckMark::Fail, "HEVC (hevc_nvenc)", "45.1 Mbit/s, QP: 13"),
                line(CheckMark::Skip, "AV1", "this GPU cannot"),
            ]
        );
    }

    #[test]
    fn reads_the_lines_of_the_doctor() {
        let out = "Testing the recorder.\n\nOK    Picture     buffer 7 s\nOK    Save folder writable, 3 GB free\nFAIL  Clip        no file\n\n1 of 3 checks failed";
        assert_eq!(
            check_lines(out),
            [
                (CheckMark::Ok, "Picture".into(), "buffer 7 s".into()),
                (
                    CheckMark::Ok,
                    "Save folder".into(),
                    "writable, 3 GB free".into()
                ),
                (CheckMark::Fail, "Clip".into(), "no file".into()),
            ]
        );
        let env = "Status: ok\n  [OK] Encoder ready: nvenc.\n  [WARN] Not running.\n```text\nKernel: 7.3\n```\n";
        let (checks, facts) = env_lines(env);
        assert_eq!(
            checks,
            [
                (CheckMark::Ok, "Encoder ready: nvenc.".to_string()),
                (CheckMark::Note, "Not running.".to_string()),
            ]
        );
        assert_eq!(facts, [("Kernel".to_string(), "7.3".to_string())]);
    }

    #[cfg(unix)]
    #[test]
    fn systemd_gets_only_names_that_it_takes() {
        let ok = |n: &str| valid_env_name(std::ffi::OsStr::new(n));
        assert!(ok("PATH") && ok("_x1"));
        assert!(!ok("BASH_FUNC_which%%") && !ok("A-B") && !ok("1A") && !ok(""));
    }

    #[test]
    fn an_appimage_starts_its_own_daemon() {
        let prog = Path::new("/mnt/usr/bin/nyxov-daemon");
        let (p, args) = start_command(prog, Some(OsStr::new("/home/me/Nyxov.AppImage")));
        assert_eq!(
            (p, args),
            ("/home/me/Nyxov.AppImage".into(), vec!["daemon"])
        );
        let (p, args) = start_command(prog, None);
        assert_eq!((p.as_path(), args), (prog, vec![]));
    }

    #[cfg(unix)]
    #[test]
    fn an_appimage_daemon_runs_as_a_user_service() {
        let cmd = user_service(Path::new("/a/Nyxov.AppImage"), &["daemon"]);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
        assert!(args.iter().any(|a| a == "KillMode=process"), "{args:?}");
        assert!(args.ends_with(&["--".into(), "/a/Nyxov.AppImage".into(), "daemon".into()]));
    }

    fn status(buffering: bool, paused: bool, halted: bool) -> DaemonState {
        status_with(buffering, paused, halted, None)
    }

    fn status_with(
        buffering: bool,
        paused: bool,
        halted: bool,
        hotkey_hint: Option<&str>,
    ) -> DaemonState {
        DaemonState::Running(StatusInfo {
            buffering,
            paused,
            halted,
            buffer_seconds: 60,
            capped: false,
            retained_seconds: 0,
            drops: 0,
            hotkey_hint: hotkey_hint.map(str::to_string),
            recording: false,
            recording_seconds: 0,
            recording_path: None,
            direct_capture: Default::default(),
        })
    }

    #[test]
    fn footer_states() {
        let rec = status(true, false, false).footer();
        assert_eq!((rec.tone, rec.text.as_str()), (Tone::Live, "REC · 60s"));
        assert_eq!(rec.action, Some(FooterAction::Pause));
        // Dropped frames are not shown in the status text.
        let with_drops = DaemonState::Running(StatusInfo {
            buffering: true,
            paused: false,
            halted: false,
            buffer_seconds: 60,
            capped: false,
            retained_seconds: 0,
            drops: 12,
            hotkey_hint: None,
            recording: false,
            recording_seconds: 0,
            recording_path: None,
            direct_capture: Default::default(),
        })
        .footer();
        assert_eq!(with_drops.text, "REC · 60s");
        let paused = status(false, true, false).footer();
        assert_eq!(paused.action, Some(FooterAction::Resume));
        let halted = status(false, false, true).footer();
        assert_eq!(halted.text, "Capture stopped");
        assert_eq!(halted.action, Some(FooterAction::Resume));
        let down = DaemonState::NotRunning.footer();
        assert_eq!(down.text, "Recorder not running");
        assert_eq!(down.action, Some(FooterAction::StartDaemon));
        assert_eq!(status(false, false, false).footer().tone, Tone::Quiet);
    }

    #[test]
    fn rail_labels_are_one_short_word() {
        assert_eq!(status(true, false, false).short(), "60s");
        assert_eq!(status(false, true, false).short(), "Paused");
        assert_eq!(status(false, false, true).short(), "Stopped");
        assert_eq!(status(false, false, false).short(), "Waiting");
        assert_eq!(DaemonState::NotRunning.short(), "Offline");
        assert_eq!(DaemonState::Failed("x".into()).short(), "Error");
        assert_eq!(DaemonState::Outdated("x".into()).short(), "Error");
        assert_eq!(DaemonState::Starting.short(), "Starting");
    }

    #[test]
    fn footer_shows_the_save_key_hint() {
        let hint = Some("Save key not bound. Bind nyxov clip in your desktop's shortcut settings");
        let rec = status_with(true, false, false, hint).footer();
        assert_eq!((rec.tone, rec.text.as_str()), (Tone::Warn, "REC · 60s"));
        assert_eq!(
            rec.hint.as_deref(),
            Some("Save key not bound. Bind nyxov clip in your desktop's shortcut settings")
        );
        let waiting = status_with(false, false, false, hint).footer();
        assert_eq!(waiting.tone, Tone::Warn);
        assert!(waiting.hint.unwrap().contains("Save key not bound"));
        let paused = status_with(false, true, false, hint).footer();
        assert!(
            paused
                .hint
                .unwrap()
                .starts_with("The replay buffer is off. Save key not bound.")
        );
        assert_eq!(status(true, false, false).footer().hint, None);
    }

    #[test]
    fn only_an_older_daemon_is_outdated() {
        for (version, outdated) in [
            (ipc::PROTOCOL_VERSION - 1, true),
            (ipc::PROTOCOL_VERSION + 1, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("d.sock");
            let listener = nyxov_core::ipc::IpcListener::bind(&sock).unwrap();
            let server = std::thread::spawn(move || {
                let mut s = listener.accept().unwrap();
                let mut req = [0u8; 5];
                std::io::Read::read_exact(&mut s, &mut req).unwrap();
                let len = 5u32 | (u32::from(version) << 24);
                std::io::Write::write_all(&mut s, &len.to_le_bytes()).unwrap();
            });
            let state = poll(&sock);
            server.join().unwrap();
            assert_eq!(
                matches!(state, DaemonState::Outdated(_)),
                outdated,
                "{state:?}"
            );
            assert!(matches!(
                state,
                DaemonState::Outdated(_) | DaemonState::Failed(_)
            ));
        }
    }

    #[test]
    fn missing_socket_is_not_running() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(poll(&dir.path().join("none.sock")), DaemonState::NotRunning);
    }

    #[test]
    fn shrink_sends_the_job_and_cancel_closes_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        let listener = nyxov_core::ipc::IpcListener::bind(&sock).unwrap();
        let (waits_tx, waits) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            let req: Request = ipc::read_frame(&mut s).unwrap();
            assert_eq!(
                req,
                Request::Shrink {
                    input: "/c/a.mkv".into(),
                    target_mb: 25,
                    edit: ShrinkEdit::default(),
                }
            );
            ipc::write_frame(&mut s, &Response::Progress(500)).unwrap();
            ipc::write_frame(&mut s, &Response::Shrunk("/c/a_25mb.mp4".into())).unwrap();
            // The second client waits for an answer; its cancel ends the read.
            let mut s = listener.accept().unwrap();
            let _: Request = ipc::read_frame(&mut s).unwrap();
            waits_tx.send(()).unwrap();
            let mut rest = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut rest);
        });
        let cancel = ShrinkCancel::default();
        let progress = std::sync::atomic::AtomicU32::new(0);
        let res = shrink(
            &sock,
            Path::new("/c/a.mkv"),
            25,
            ShrinkEdit::default(),
            &cancel,
            &progress,
        )
        .unwrap();
        assert_eq!(res, Response::Shrunk("/c/a_25mb.mp4".into()));
        assert!((f32::from_bits(progress.load(Ordering::Relaxed)) - 0.5).abs() < 0.01);
        let cancel = ShrinkCancel::default();
        let c2 = cancel.clone();
        let sock2 = sock.clone();
        let client = std::thread::spawn(move || {
            let p = std::sync::atomic::AtomicU32::new(0);
            shrink(
                &sock2,
                Path::new("/c/a.mkv"),
                10,
                ShrinkEdit::default(),
                &c2,
                &p,
            )
        });
        waits.recv().unwrap();
        // Windows can lose a close that comes microseconds after the connect:
        // the server then waits forever (1 in 500 runs).
        std::thread::sleep(Duration::from_millis(30));
        cancel.cancel();
        assert!(client.join().unwrap().is_err());
        server.join().unwrap();
    }

    #[test]
    fn poll_reads_a_status() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        let listener = nyxov_core::ipc::IpcListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            let req: Request = ipc::read_frame(&mut s).unwrap();
            assert_eq!(req, Request::Status);
            let info = StatusInfo {
                buffering: true,
                paused: false,
                halted: false,
                buffer_seconds: 42,
                capped: false,
                retained_seconds: 0,
                drops: 0,
                hotkey_hint: None,
                recording: false,
                recording_seconds: 0,
                recording_path: None,
                direct_capture: Default::default(),
            };
            ipc::write_frame(&mut s, &Response::Status(info)).unwrap();
        });
        let state = poll(&sock);
        server.join().unwrap();
        assert_eq!(state.footer().text, "REC · 42s");
    }

    #[cfg(unix)]
    #[test]
    fn start_succeeds_for_short_lived_process() {
        start(Path::new("true")).unwrap();
    }
}
