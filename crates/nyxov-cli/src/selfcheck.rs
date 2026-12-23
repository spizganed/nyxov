//! The recorder part of `nyxov doctor --test`: it asks the running daemon
//! for a clip, a recording and a Shrink, and checks the files.
//!
//! It deletes only files that it made: the paths come from the answers of
//! the daemon. It never touches a recording of the user.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use nyxov_core::CaptureMode;
use nyxov_core::config::{self, Config};
use nyxov_core::ipc::{self, RecordAction, Request, Response, StatusInfo};
use nyxov_core::redact::{Identity, redact};

/// How long the test watches the buffer, and the length of the recording.
const WATCH: Duration = Duration::from_secs(3);
/// A recording that writes no file by then has failed.
const FILE_WAIT: Duration = Duration::from_secs(5);
/// The merge of an app sound that started during the recording.
const MERGE_WAIT: Duration = Duration::from_secs(10);
const SHRINK_WAIT: Duration = Duration::from_secs(60);
const FILE_CHECK_WAIT: Duration = Duration::from_secs(30);
/// Enough for the longest test clip: it starts at a keyframe, and those can
/// be up to 60 s apart.
const SHRINK_MB: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Ok,
    Note,
    Skip,
    Fail,
}

/// Print a line. A closed pipe is no panic: the test must still remove its
/// files.
pub fn show(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// The lines so far. Each one is printed at once.
pub struct Checks {
    identity: Identity,
    lines: Vec<(Mark, String)>,
}

impl Checks {
    pub fn new(identity: Identity) -> Self {
        Self {
            identity,
            lines: Vec::new(),
        }
    }

    pub fn add(&mut self, mark: Mark, name: &str, text: &str) {
        self.push(mark, &format!("{name:<11} {text}"));
    }

    fn push(&mut self, mark: Mark, text: &str) {
        let word = match mark {
            Mark::Ok => "OK",
            Mark::Note => "NOTE",
            Mark::Skip => "SKIP",
            Mark::Fail => "FAIL",
        };
        // One line each, also for a hint or an error with several.
        let text = text.replace(['\r', '\n'], " ");
        let line = redact(&format!("{word:<5} {text}"), &self.identity);
        show(&line);
        self.lines.push((mark, line));
    }

    /// The output of `nyxov-daemon --self-test`, with our marks.
    pub fn encoder_lines(&mut self, text: &str) {
        for line in text.lines() {
            let marked = [
                ("[ok] ", Mark::Ok),
                ("[warning] ", Mark::Note),
                ("[--] ", Mark::Skip),
                ("[FAILED] ", Mark::Fail),
            ];
            match marked
                .iter()
                .find_map(|(p, m)| Some((*m, line.strip_prefix(p)?)))
            {
                Some((mark, rest)) => self.push(mark, rest),
                None => show(&redact(line, &self.identity)),
            }
        }
    }

    /// The last line, and true when no check failed.
    pub fn result(&self) -> (String, bool) {
        let count = |m: Mark| self.lines.iter().filter(|(k, _)| *k == m).count();
        let (failed, skipped) = (count(Mark::Fail), count(Mark::Skip));
        let total = failed + count(Mark::Ok);
        let mut text = match failed {
            0 => format!("All {total} checks passed"),
            _ => format!("{failed} of {total} checks failed"),
        };
        if skipped > 0 {
            text += &format!(" ({skipped} skipped)");
        }
        (text, failed == 0)
    }
}

/// The files of the test. They go at the end, also after a panic.
#[derive(Default)]
struct Made(Vec<PathBuf>);

impl Made {
    fn add(&mut self, file: PathBuf) {
        if !self.0.contains(&file) {
            self.0.push(file);
        }
    }

    /// Delete the files. Returns the names of those that stay.
    fn remove(&mut self) -> Vec<String> {
        let mut stay = Vec::new();
        for file in self.0.drain(..) {
            // On Windows the app or a virus scanner can hold a new file open.
            let gone = (0..15).any(|i| {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(200));
                }
                match std::fs::remove_file(&file) {
                    Ok(()) => true,
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                }
            });
            if !gone {
                stay.push(file_name(&file));
            }
        }
        stay
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Without the folder: it can have the name of a game.
fn file_name(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// Checks a file that must be at least so many seconds long. The answer has
/// the lines of `nyxov_encode::filecheck`.
type CheckFile<'a> = &'a dyn Fn(&Path, u32) -> String;

/// All checks of the daemon on `socket`. `daemon` is the program that
/// decodes the test files.
pub fn live(checks: &mut Checks, socket: &Path, daemon: &Path) {
    show(
        "\nTesting the recorder. This saves a short clip and a short recording and removes them \
         again.\nYou may hear a sound or see a notification. Let it run to the end.",
    );
    let config = Config::load(&config::config_path());
    if let Err(e) = &config {
        checks.add(Mark::Fail, "Config", &format!("it does not load: {e}"));
    }
    let mut live = Live {
        socket,
        config: config.ok(),
        watch: WATCH,
        check_file: &|file, seconds| check_file(daemon, file, seconds),
        checks,
        made: Made::default(),
    };
    live.run();
}

/// Run the file check in a process of its own: this program has no FFmpeg,
/// and a crash is a result too.
fn check_file(daemon: &Path, file: &Path, seconds: u32) -> String {
    let mut cmd = Command::new(daemon);
    cmd.arg("--check-file").arg(file);
    cmd.args(["--check-seconds", &seconds.to_string()]);
    match crate::doctor::run_child(cmd, FILE_CHECK_WAIT) {
        Err(e) => format!("fail the file check does not start: {e}"),
        Ok(out) => match out.status {
            Some(st) if matches!(st.code(), Some(0 | 1)) => out.stdout,
            Some(st) => format!("fail the file check crashed ({st})"),
            None => format!(
                "fail the file does not decode in {} s",
                FILE_CHECK_WAIT.as_secs()
            ),
        },
    }
}

struct Live<'a> {
    socket: &'a Path,
    /// `None`: it does not load.
    config: Option<Config>,
    watch: Duration,
    check_file: CheckFile<'a>,
    checks: &'a mut Checks,
    made: Made,
}

/// True while the recording is the one that began between `asked` and
/// `answered`: a newer one of the user has fewer seconds.
fn is_ours(s: &StatusInfo, at_most: Duration, at_least: Duration) -> bool {
    let seconds = u64::from(s.recording_seconds);
    s.recording && (at_least.as_secs()..=at_most.as_secs()).contains(&seconds)
}

/// The files of late app sounds next to the recording `file`
/// (`<name>.track<N>.mka`). The daemon merges them into it after the stop.
fn side_files(file: &Path) -> Vec<PathBuf> {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let prefix = format!("{stem}.track");
    let is_side = |name: &str| {
        let number = (name.strip_prefix(&prefix)).and_then(|n| n.strip_suffix(".mka"));
        number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let dir = file.parent().and_then(|d| std::fs::read_dir(d).ok());
    dir.into_iter()
        .flatten()
        .flatten()
        .filter(|e| is_side(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect()
}

impl Live<'_> {
    fn ask(&self, req: &Request) -> Result<Response, String> {
        // A Shrink has no limit of its own. The daemon ends it when we leave.
        let timeout = ipc::reply_timeout(req).unwrap_or(SHRINK_WAIT);
        match crate::send_to(self.socket, req, Some(timeout))? {
            Response::Error(e) => Err(e),
            r => Ok(r),
        }
    }

    fn status(&self) -> Result<StatusInfo, String> {
        match self.ask(&Request::Status)? {
            Response::Status(s) => Ok(s),
            _ => Err("unexpected answer from the recorder".into()),
        }
    }

    fn run(&mut self) {
        let status = match self.status() {
            Ok(s) => s,
            Err(e) if e.starts_with("daemon is not running") => {
                let text = "Nyxov is not running. Start it and run this again to test clips, \
                            recordings and keys";
                self.checks.add(Mark::Skip, "Recorder", text);
                return;
            }
            Err(e) => {
                self.checks.add(Mark::Fail, "Recorder", &e);
                return;
            }
        };
        self.checks.add(Mark::Ok, "Recorder", "running, it answers");
        let running = self.picture(&status);
        self.folder();
        if running {
            let clip = self.clip();
            let recording = self.recording();
            match clip.or(recording) {
                Some(file) => self.shrink(&file),
                None => {
                    self.checks
                        .add(Mark::Skip, "Shrink", "there is no good test file to shrink")
                }
            }
        }
        self.keys(status.hotkey_hint.as_deref());
        let stay = self.made.remove();
        if !stay.is_empty() {
            let text = format!("cannot delete, please do it yourself: {}", stay.join(", "));
            self.checks.add(Mark::Fail, "Test files", &text);
        }
    }

    /// True when the buffer runs, so that the tests with files can.
    fn picture(&mut self, before: &StatusInfo) -> bool {
        const NAME: &str = "Picture";
        let resume = "Resume it and run this again to test clips and recordings";
        let list = |c: &Config| matches!(c.capture, CaptureMode::Allowlist { .. });
        let skip = if before.halted {
            Some(format!("the screen share was stopped. {resume}"))
        } else if before.paused {
            Some(format!("the replay buffer is paused. {resume}"))
        } else if !before.buffering && self.config.as_ref().is_some_and(list) {
            Some("Nyxov waits for an app of your list. Start one and run this again".into())
        } else {
            None
        };
        if let Some(why) = skip {
            self.checks.add(Mark::Skip, NAME, &why);
            return false;
        }
        std::thread::sleep(self.watch);
        let after = match self.status() {
            Ok(s) => s,
            Err(e) => {
                self.checks.add(Mark::Fail, NAME, &e);
                return false;
            }
        };
        if !after.buffering {
            let text = "Nyxov runs, but it does not capture the screen";
            self.checks.add(Mark::Fail, NAME, text);
            return false;
        }
        let profile = match self.ask(&Request::Info) {
            Ok(Response::Info(i)) => i.active.map(|p| p.recommended),
            _ => None,
        };
        let length = (self.config.as_ref().and_then(|c| c.buffer_seconds))
            .or(profile.as_ref().map(|p| p.buffer_seconds));
        let full = after.capped || length.is_none_or(|l| after.buffer_seconds >= l);
        let seconds = after.buffer_seconds;
        if seconds <= before.buffer_seconds && !full {
            let text = format!("no new picture comes in, the buffer stays at {seconds} s");
            self.checks.add(Mark::Fail, NAME, &text);
            return false;
        }
        let fps = profile.map_or(String::new(), |p| format!(", set to {} fps", p.fps));
        let state = if full { "full" } else { "growing" };
        let text = format!(
            "buffer {seconds} s, {state}{fps}, {} frames dropped since the start",
            after.drops
        );
        self.checks.add(Mark::Ok, NAME, &text);
        let drops = after.drops.saturating_sub(before.drops);
        if drops > 0 {
            let text = format!(
                "{drops} frames dropped in {} s. The graphics card may be busy",
                self.watch.as_secs()
            );
            self.checks.add(Mark::Note, NAME, &text);
        }
        true
    }

    fn folder(&mut self) {
        const NAME: &str = "Save folder";
        let Some(dir) = self.config.as_ref().map(Config::resolved_save_dir) else {
            return;
        };
        if !dir.exists() {
            let text = "it does not exist yet. The first clip makes it";
            self.checks.add(Mark::Note, NAME, text);
            return;
        }
        let file = dir.join(format!(".nyxov-test-{}", std::process::id()));
        let written = std::fs::File::create_new(&file).and_then(|mut f| {
            self.made.add(file);
            f.write_all(b"test")
        });
        if let Err(e) = written {
            let text = format!("Nyxov cannot write to it: {e}");
            self.checks.add(Mark::Fail, NAME, &text);
            return;
        }
        let free = config::free_space(&dir).map_or("unknown".into(), |b| {
            format!("{:.1} GB", b as f64 / 1_000_000_000.0)
        });
        let text = format!("writable, {free} free");
        self.checks.add(Mark::Ok, NAME, &text);
    }

    /// Check `file` and add its lines. True when it is good. `took` is how
    /// long the daemon needed for it.
    fn file(&mut self, name: &str, file: &Path, seconds: u32, took: Option<Duration>) -> bool {
        let answer = (self.check_file)(file, seconds);
        let all = |kind: &str| -> Vec<&str> {
            let lines = answer.lines();
            lines.filter_map(|l| l.strip_prefix(kind)).collect()
        };
        let (summary, failed) = (all("ok ").join(", "), all("fail "));
        let good = failed.is_empty() && !summary.is_empty();
        if good {
            let text = match (took, summary.split_once(", ")) {
                (Some(t), Some((length, rest))) => {
                    format!("{length} in {} ms, {rest}", t.as_millis())
                }
                _ => summary,
            };
            self.checks.add(Mark::Ok, name, &text);
        } else if failed.is_empty() {
            let text = "the file check gave no result";
            self.checks.add(Mark::Fail, name, text);
        } else {
            self.checks.add(Mark::Fail, name, &failed.join("; "));
        }
        for note in all("note ") {
            self.checks.add(Mark::Note, name, note);
        }
        good
    }

    fn clip(&mut self) -> Option<PathBuf> {
        const NAME: &str = "Clip";
        // Each save starts "Delete old clips" (Linux only). A test must not
        // move clips of the user to the Trash.
        if cfg!(target_os = "linux") && self.config.as_ref().is_none_or(|c| c.auto_delete) {
            let text = if self.config.is_some() {
                "\"Delete old clips\" is on, and each new clip starts it"
            } else {
                "the config does not load, so \"Delete old clips\" may be on"
            };
            self.checks.add(Mark::Skip, NAME, text);
            return None;
        }
        // The daemon gives saves of the same length at the same time one
        // file. The save key of the user must get its own.
        let taken = (self.config.as_ref()).is_some_and(|c| c.hotkey.save_last_seconds == 3);
        let started = Instant::now();
        let answer = self.ask(&Request::ClipLast(if taken { 4 } else { 3 }));
        let took = started.elapsed();
        match answer {
            Ok(Response::Clip(file)) => {
                self.made.add(file.clone());
                // Nyxov may have started just now, so the buffer can be short.
                self.file(NAME, &file, 1, Some(took)).then_some(file)
            }
            Ok(_) => {
                self.checks
                    .add(Mark::Fail, NAME, "unexpected answer from the recorder");
                None
            }
            Err(e) => {
                self.checks
                    .add(Mark::Fail, NAME, &format!("it was not saved: {e}"));
                None
            }
        }
    }

    fn recording(&mut self) -> Option<PathBuf> {
        const NAME: &str = "Recording";
        let file = match self.record() {
            Ok(file) => file,
            Err((mark, why)) => {
                self.checks.add(mark, NAME, &why);
                return None;
            }
        };
        let end = Instant::now() + MERGE_WAIT;
        while !side_files(&file).is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
        let late = side_files(&file);
        let merged = late.is_empty();
        late.into_iter().for_each(|f| self.made.add(f));
        if !merged {
            let text = "the sound of an app that started late is not in the file";
            self.checks.add(Mark::Fail, NAME, text);
            return None;
        }
        let seconds = self.watch.as_secs().saturating_sub(1) as u32;
        self.file(NAME, &file, seconds, None).then_some(file)
    }

    /// Record for a short time and return the last file. Every file goes
    /// into `made`.
    fn record(&mut self) -> Result<PathBuf, (Mark, String)> {
        let fail = |e: String| (Mark::Fail, e);
        let before = self.status().map_err(fail)?;
        if before.recording {
            let text = "you are recording now, and the test leaves that alone";
            return Err((Mark::Skip, text.into()));
        }
        let asked = Instant::now();
        self.ask(&Request::Record(RecordAction::Start))
            .map_err(|e| fail(format!("it does not start: {e}")))?;
        let answered = Instant::now();
        let mut last = None;
        loop {
            std::thread::sleep(self.watch.min(Duration::from_millis(200)));
            let at_least = answered.elapsed();
            // A daemon that does not answer now can still record.
            let Ok(s) = self.status() else {
                break;
            };
            let ours = is_ours(&s, asked.elapsed(), at_least);
            if s.recording && !ours {
                let text = "you started a recording during the test, and the test leaves it alone";
                return Err((Mark::Skip, text.into()));
            }
            if s.recording_path.is_some() && s.recording_path != before.recording_path {
                last = s.recording_path;
                last.iter().for_each(|f| self.made.add(f.clone()));
            }
            if !ours {
                return Err(fail("it stopped before its end".into()));
            }
            let limit = if last.is_some() {
                self.watch
            } else {
                self.watch + FILE_WAIT
            };
            if answered.elapsed() >= limit {
                break;
            }
        }
        let stopped = self
            .ask(&Request::Record(RecordAction::Stop))
            .map_err(|e| fail(format!("it does not stop, please look into the app: {e}")))?;
        // A new file of the last moment, after a restart of the capture.
        if let Response::Status(s) = stopped
            && !s.recording
            && s.recording_path.is_some()
            && s.recording_path != before.recording_path
        {
            last = s.recording_path;
            last.iter().for_each(|f| self.made.add(f.clone()));
        }
        last.ok_or_else(|| fail("no file was written, no new picture came in".into()))
    }

    fn shrink(&mut self, input: &Path) {
        const NAME: &str = "Shrink";
        let started = Instant::now();
        let answer = self.ask(&Request::Shrink {
            input: input.to_path_buf(),
            target_mb: SHRINK_MB,
            edit: Default::default(),
        });
        let took = started.elapsed();
        match answer {
            Ok(Response::Shrunk(file)) => {
                self.made.add(file.clone());
                let bytes = file.metadata().map_or(0, |m| m.len());
                if bytes > u64::from(SHRINK_MB) * 1_000_000 {
                    let text = format!(
                        "the file has {:.1} MB, the limit was {SHRINK_MB} MB",
                        bytes as f64 / 1e6
                    );
                    self.checks.add(Mark::Fail, NAME, &text);
                } else {
                    self.file(NAME, &file, 1, Some(took));
                }
            }
            Ok(_) => self
                .checks
                .add(Mark::Fail, NAME, "unexpected answer from the recorder"),
            Err(e) => self.checks.add(Mark::Fail, NAME, &e),
        }
    }

    fn keys(&mut self, hint: Option<&str>) {
        const NAME: &str = "Keys";
        match self.ask(&Request::Info) {
            Ok(Response::Info(info)) => {
                let k = info.hotkey;
                let keys: Vec<String> = [
                    ("save clip", &k.trigger),
                    ("save last seconds", &k.save_last_trigger),
                    ("pause", &k.buffer_trigger),
                    ("record", &k.recording_trigger),
                    ("marker", &k.marker_trigger),
                ]
                .into_iter()
                .filter_map(|(what, key)| Some(format!("{what} {}", key.as_ref()?)))
                .collect();
                if k.busy {
                    let text = "another app holds the save key";
                    self.checks.add(Mark::Fail, NAME, text);
                } else if k.trigger.is_none() {
                    self.checks.add(Mark::Note, NAME, "no save key is bound");
                } else {
                    let backend = format!("{:?}", k.backend).to_lowercase();
                    let text = format!("{} (through {backend})", keys.join(", "));
                    self.checks.add(Mark::Ok, NAME, &text);
                }
            }
            Ok(_) => self
                .checks
                .add(Mark::Fail, NAME, "unexpected answer from the recorder"),
            Err(e) => self.checks.add(Mark::Fail, NAME, &e),
        }
        if let Some(hint) = hint {
            self.checks.add(Mark::Note, "Hint", hint);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyxov_core::ipc::{DaemonInfo, DirectCapture, HotkeyBackend, HotkeyInfo, IpcListener};
    use std::sync::{Arc, Mutex};

    const GOOD: &str = "ok 3.1 s, 1920x1080 60 fps, 3 sound tracks\n";

    fn status() -> StatusInfo {
        StatusInfo {
            buffering: true,
            paused: false,
            halted: false,
            buffer_seconds: 10,
            capped: false,
            retained_seconds: 0,
            drops: 0,
            hotkey_hint: None,
            recording: false,
            recording_seconds: 0,
            recording_path: None,
            direct_capture: DirectCapture::Off,
        }
    }

    /// What the fake daemon does, and the requests that it got.
    struct Fake {
        dir: PathBuf,
        status: StatusInfo,
        fail_shrink: bool,
        /// The user starts a recording in place of the one of the test.
        user_records: bool,
        got: Vec<Request>,
    }

    impl Fake {
        fn file(&self, name: &str) -> PathBuf {
            let path = self.dir.join(name);
            std::fs::write(&path, "test").unwrap();
            path
        }

        fn answer(&mut self, req: &Request) -> Response {
            self.got.push(req.clone());
            match req {
                Request::Status => {
                    self.status.buffer_seconds += 1;
                    Response::Status(self.status.clone())
                }
                Request::Info => Response::Info(DaemonInfo {
                    gpu: None,
                    vendor: None,
                    recommended: None,
                    active: None,
                    profile_error: None,
                    hotkey: HotkeyInfo {
                        backend: HotkeyBackend::Portal,
                        trigger: Some("Alt+F10".into()),
                        ..HotkeyInfo::default()
                    },
                }),
                Request::ClipLast(_) => Response::Clip(self.file("clip.mp4")),
                Request::Record(RecordAction::Start) => {
                    self.status.recording = true;
                    self.status.recording_path = Some(self.file("rec.mkv"));
                    if self.user_records {
                        self.status.recording_seconds = 500;
                    }
                    Response::Status(self.status.clone())
                }
                Request::Record(_) => {
                    self.status.recording = false;
                    Response::Status(self.status.clone())
                }
                Request::Shrink { .. } if self.fail_shrink => Response::Error("no encoder".into()),
                Request::Shrink { .. } => Response::Shrunk(self.file("clip_2mb.mp4")),
                other => panic!("{other:?}"),
            }
        }
    }

    struct Run {
        text: String,
        ok: bool,
        got: Vec<Request>,
        /// The files in the save folder after the test.
        left: Vec<String>,
    }

    /// Run the live part against a fake daemon. The save folder has files of
    /// the user.
    fn run(change: impl FnOnce(&mut Fake, &mut Config), check: CheckFile<'_>) -> Run {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("clips");
        std::fs::create_dir(&dir).unwrap();
        for name in ["mine.mp4", "clip.mkv", "rec.track.mka", "rec2.track1.mka"] {
            std::fs::write(dir.join(name), "user").unwrap();
        }
        let mut config = Config {
            save_dir: dir.clone(),
            ..Config::default()
        };
        let mut fake = Fake {
            dir: dir.clone(),
            status: status(),
            fail_shrink: false,
            user_records: false,
            got: Vec::new(),
        };
        change(&mut fake, &mut config);
        let fake = Arc::new(Mutex::new(fake));
        let socket = tmp.path().join("d.sock");
        let listener = IpcListener::bind(&socket).unwrap();
        let daemon = Arc::clone(&fake);
        // It ends with the test process.
        std::thread::spawn(move || {
            while let Ok(mut s) = listener.accept() {
                let req = ipc::read_frame(&mut s).unwrap();
                let answer = daemon.lock().unwrap().answer(&req);
                ipc::write_frame(&mut s, &answer).unwrap();
            }
        });
        let mut checks = Checks::new(Identity::default());
        Live {
            socket: &socket,
            config: Some(config),
            watch: Duration::from_millis(20),
            check_file: check,
            checks: &mut checks,
            made: Made::default(),
        }
        .run();
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| file_name(&e.unwrap().path()))
            .collect();
        left.sort();
        let lines: Vec<&str> = checks.lines.iter().map(|(_, l)| l.as_str()).collect();
        Run {
            text: lines.join("\n"),
            ok: checks.result().1,
            got: fake.lock().unwrap().got.clone(),
            left,
        }
    }

    const USER_FILES: [&str; 4] = ["clip.mkv", "mine.mp4", "rec.track.mka", "rec2.track1.mka"];

    #[test]
    fn a_good_daemon_passes_and_only_the_test_files_go() {
        let r = run(|_, _| {}, &|file, _| {
            assert!(file.exists());
            GOOD.into()
        });
        assert!(r.ok, "{}", r.text);
        for part in [
            "OK    Recorder    running",
            "OK    Picture     buffer ",
            "OK    Save folder writable, ",
            "OK    Clip        3.1 s in ",
            " ms, 1920x1080 60 fps, 3 sound tracks",
            "OK    Recording   3.1 s, 1920x1080",
            "OK    Shrink      3.1 s in ",
            "OK    Keys        save clip Alt+F10 (through portal)",
        ] {
            assert!(r.text.contains(part), "{part}: {}", r.text);
        }
        assert_eq!(r.left, USER_FILES);
    }

    #[test]
    fn failures_are_told_and_the_files_still_go() {
        let r = run(
            |f, _| {
                f.fail_shrink = true;
                f.status.hotkey_hint = Some("Bind\na key".into());
            },
            &|file, _| match file_name(file).as_str() {
                "clip.mp4" => format!("{GOOD}note it is black\nfail one\nfail two\n"),
                _ => GOOD.into(),
            },
        );
        assert!(!r.ok);
        for part in [
            "FAIL  Clip        one; two",
            "NOTE  Clip        it is black",
            "OK    Recording ",
            "FAIL  Shrink      no encoder",
            "NOTE  Hint        Bind a key",
        ] {
            assert!(r.text.contains(part), "{part}: {}", r.text);
        }
        // The clip is bad, so Shrink took the recording.
        let shrunk =
            |r: &Request| matches!(r, Request::Shrink { input, .. } if input.ends_with("rec.mkv"));
        assert!(r.got.iter().any(shrunk));
        assert_eq!(r.left, USER_FILES);
    }

    #[test]
    fn a_recording_of_the_user_is_left_alone() {
        let before = run(
            |f, _| {
                f.status.recording = true;
                f.status.recording_path = Some(f.dir.join("mine.mp4"));
            },
            &|_, _| GOOD.into(),
        );
        assert!(before.text.contains("SKIP  Recording   you are recording"));
        let during = run(|f, _| f.user_records = true, &|_, _| GOOD.into());
        assert!(during.text.contains("SKIP  Recording   you started"));
        assert!(during.left.contains(&"rec.mkv".to_string()));
        for r in [before, during] {
            assert!(r.ok, "{}", r.text);
            assert!(!r.got.contains(&Request::Record(RecordAction::Stop)));
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn no_clip_is_saved_while_old_clips_get_deleted() {
        let r = run(|_, c| c.auto_delete = true, &|_, _| GOOD.into());
        assert!(r.ok && r.text.contains("SKIP  Clip "), "{}", r.text);
        assert!(!r.got.iter().any(|r| matches!(r, Request::ClipLast(_))));
        assert!(r.text.contains("OK    Shrink "), "{}", r.text);
    }

    #[test]
    fn a_pause_skips_the_files_and_the_save_key_keeps_its_length() {
        for halted in [true, false] {
            let r = run(
                |f, _| {
                    f.status.buffering = false;
                    f.status.halted = halted;
                    f.status.paused = !halted;
                },
                &|_, _| panic!("no file"),
            );
            assert!(r.ok && r.text.contains("SKIP  Picture "), "{}", r.text);
            assert!(r.text.contains("OK    Keys "));
            let quiet = |r: &Request| matches!(r, Request::Status | Request::Info);
            assert!(r.got.iter().all(quiet), "{:?}", r.got);
        }
        let r = run(|_, c| c.hotkey.save_last_seconds = 3, &|_, _| GOOD.into());
        assert!(r.got.contains(&Request::ClipLast(4)));
    }

    #[test]
    fn no_daemon_is_a_skip_and_another_version_a_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("d.sock");
        let test = || {
            let mut checks = Checks::new(Identity::default());
            Live {
                socket: &socket,
                config: None,
                watch: Duration::ZERO,
                check_file: &|_, _| panic!("no file"),
                checks: &mut checks,
                made: Made::default(),
            }
            .run();
            assert_eq!(checks.lines.len(), 1);
            checks.lines.remove(0)
        };
        let (mark, text) = test();
        assert_eq!(mark, Mark::Skip);
        assert!(text.contains("Nyxov is not running"), "{text}");

        let listener = IpcListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            let _: Request = ipc::read_frame(&mut s).unwrap();
            // An empty frame of protocol 1.
            s.write_all(&(1u32 << 24).to_le_bytes()).unwrap();
        });
        let (mark, text) = test();
        server.join().unwrap();
        assert_eq!(mark, Mark::Fail);
        assert!(text.contains("different versions"), "{text}");
    }

    #[test]
    fn only_the_side_files_of_the_recording_count() {
        let tmp = tempfile::tempdir().unwrap();
        for name in USER_FILES.iter().chain(&["rec.track12.mka", "rec.mkv"]) {
            std::fs::write(tmp.path().join(name), "").unwrap();
        }
        let found = side_files(&tmp.path().join("rec.mkv"));
        assert_eq!(found, [tmp.path().join("rec.track12.mka")]);
    }

    #[test]
    fn the_encoder_lines_get_our_marks_and_the_last_line_counts() {
        let mut c = Checks::new(Identity::default());
        c.add(Mark::Note, "Clip", "black");
        c.encoder_lines("Encoding GPU: x\n[ok] H.264 (a): 1\n[--] AV1: no\n[warning] w");
        let lines: Vec<&str> = c.lines.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(
            lines,
            [
                "NOTE  Clip        black",
                "OK    H.264 (a): 1",
                "SKIP  AV1: no",
                "NOTE  w"
            ]
        );
        assert_eq!(c.result(), ("All 1 checks passed (1 skipped)".into(), true));
        c.encoder_lines("[FAILED] HEVC: bad\n         failed: tag");
        let text = "1 of 2 checks failed (1 skipped)".to_string();
        assert_eq!(c.result(), (text, false));
    }
}
