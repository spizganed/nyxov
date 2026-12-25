//! `nyxov tui`: the state of the recorder, the clips and the main actions on
//! one terminal screen.
//!
//! The main thread only draws and waits on one channel. Threads feed it: one
//! reads the keys, one asks for the status and reads the clip folder, and
//! each action has its own, so a marker does not wait for a clip save.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use nyxov_core::clips::{self, ClipFile, format_duration, format_size};
use nyxov_core::config::{Config, config_path};
use nyxov_core::ipc::{self, DaemonInfo, IpcStream, RecordAction, Request, Response, StatusInfo};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use ratatui::{DefaultTerminal, Frame};

use super::{daemon_program, fits, send_to, send_with};

/// The eyes of the logo, and the pupil that lies in the right one.
const EYES: [&str; 6] = [
    " ▄▄▖                  ▗▄▄ ",
    " ▝████▄▄▖        ▗▄▄████▘ ",
    " ▐▛   ▀▀██▖    ▗██▀    ▜▌ ",
    " ▜▙      ▝█▖  ▗█▘      ▟▛ ",
    " ▝▜▙▖   ▗▟██  ██▙▖    ▟▛▘ ",
    "   ▝▀▜█▛▀▘ ▀  ▀ ▝▀▜█▛▀▘   ",
];
const PUPIL: [&str; 6] = [
    "                          ",
    "                          ",
    "                  ▗██▖    ",
    "                  ████    ",
    "                  ▝██▘    ",
    "                          ",
];
/// The same eyes while nothing is recorded.
const EYES_CLOSED: [&str; 6] = [
    "                          ",
    " ▄▄▖                  ▗▄▄ ",
    " ▝▜██▄▄▖          ▗▄▄██▛▘ ",
    "    ▀▀▜██▄▖    ▗▄██▛▀▀    ",
    "         ▀▜▌  ▐▛▀         ",
    "                          ",
];
const WORDMARK: [&str; 3] = [
    "█▄  █ ▀▄ ▄▀ ▀▄ ▄▀ ▄▀▀▀▄ █   █",
    "█ ▀▄█   █    ▄▀▄  █   █  █ █ ",
    "▀   ▀   ▀   ▀   ▀  ▀▀▀    ▀  ",
];
/// A cell with the quarters of a mask: 1 top left, 2 top right, 4 bottom
/// left. The other half of the masks are these with the colours swapped.
const QUARTERS: [&str; 8] = [" ", "▘", "▝", "▀", "▖", "▌", "▞", "▛"];
/// The red of the logo, and greys, from the 256 colours that every
/// terminal of today has.
const RED: Color = Color::Indexed(203);
const WHITE: Color = Color::Indexed(255);
const DIM: Color = Color::Indexed(245);
const LINE: Color = Color::Indexed(240);
const ROW: Color = Color::Indexed(236);
/// The big screen needs this much room. A smaller one gets the plain look.
const BIG: (u16, u16) = (76, 20);
/// From this width the selected clip has its own box.
const DETAILS_WIDTH: u16 = 110;
/// What `x` shrinks a clip to: the Discord limit without Nitro.
const DISCORD_MB: u32 = 20;

/// Where `u` uploads a clip.
const LINK_HOST: nyxov_cloud::ShareHost =
    nyxov_cloud::ShareHost::Litterbox(nyxov_cloud::Expiry::Hours72);

/// The page of `?`: the key and what it does.
const HELP: [(&str, &str); 19] = [
    ("s", "save the whole replay as a clip"),
    ("1  2", "save only the last 15 or 30 seconds"),
    ("r", "start or stop a full recording"),
    ("m", "set a marker in the recording"),
    ("p", "pause or resume the replay"),
    ("d", "start the recorder"),
    ("Up Down", "move, also j and k"),
    ("PgUp PgDn", "move a page; Home and End jump"),
    ("/", "search, Esc clears it"),
    ("b", "biggest or newest clips first"),
    ("Enter", "open the clip"),
    ("o", "open its folder"),
    ("c", "copy the clip, ready to paste"),
    ("x", "fit it into Discord and copy it"),
    ("u", "upload it, for a public link of 72 hours"),
    ("n", "give it a new name"),
    ("Del", "move it to the Trash, asks first"),
    ("z", "bring the last deleted clip back"),
    ("q", "quit, the recorder goes on"),
];

/// How long the owl blinks.
const BLINK: Duration = Duration::from_millis(180);
/// Time between two status requests.
const POLL: Duration = Duration::from_secs(1);
/// The clip folder and the buffer length are read every this many polls.
const SLOW_POLLS: u32 = 5;
/// A second `d` does nothing for this long.
const START_WAIT: Duration = Duration::from_secs(10);

// `Done` is rare and one value at a time, as in `Response`.
#[allow(clippy::large_enum_variant)]
enum Msg {
    Input(std::io::Result<Event>),
    Recorder(Recorder),
    Info(DaemonInfo),
    /// The blink ends.
    Blinked,
    /// How far a Shrink job is, in permille.
    Progress(u16),
    /// The save folder and its clips.
    Clips(PathBuf, Vec<ClipFile>),
    /// The answer to an action.
    Done(Request, Result<Response, String>),
    /// What an action on a file did.
    File(Result<String, String>),
    /// A clip has a new path: keep it selected.
    Renamed(PathBuf),
    /// The percent of an upload, then its link.
    Uploading(u8),
    Linked(Result<String, String>),
    Error(String),
}

#[derive(Debug, PartialEq)]
enum Recorder {
    Connecting,
    Off,
    /// It runs but gives no status, for example another version.
    Failed(String),
    /// The status and the full buffer length, if known.
    On(StatusInfo, Option<u32>),
}

/// What a key asks for outside of the screen.
#[derive(Debug, PartialEq)]
enum Action {
    Send(Request),
    Open(PathBuf),
    Copy(PathBuf),
    /// To the Trash.
    Delete(PathBuf),
    /// Back from the Trash.
    Restore(PathBuf),
    /// To this new path.
    Rename(PathBuf, PathBuf),
    /// Upload to a public link host.
    Link(PathBuf),
    Start,
    Quit,
}

/// What the app cached about a clip.
#[derive(Debug, Clone, Default)]
struct Facts {
    length: Option<Duration>,
    game: Option<String>,
}

/// An RGB picture, 3 bytes for each pixel.
struct Picture {
    width: usize,
    height: usize,
    rgb: Vec<u8>,
}

impl Picture {
    /// The mean colour of pixel `x`, `y` when the picture shrinks to
    /// `width` by `height`.
    fn average(&self, x: usize, y: usize, width: usize, height: usize) -> [i32; 3] {
        let span = |i: usize, n: usize, of: usize| {
            let from = i * of / n;
            from..((i + 1) * of / n).max(from + 1)
        };
        let (mut sum, mut n) = ([0; 3], 0);
        for py in span(y, height, self.height) {
            for px in span(x, width, self.width) {
                let at = (py * self.width + px) * 3;
                for (sum, value) in sum.iter_mut().zip(&self.rgb[at..at + 3]) {
                    *sum += i32::from(*value);
                }
                n += 1;
            }
        }
        sum.map(|v| v / n)
    }
}

/// The mean of the pixels in `mask` (0 when it has none).
fn mean(four: &[[i32; 3]; 4], mask: usize) -> [i32; 3] {
    let own = || (0..4).filter(move |i| mask >> i & 1 == 1).map(|i| four[i]);
    let n = own().count().max(1) as i32;
    [0, 1, 2].map(|c| own().map(|p| p[c]).sum::<i32>() / n)
}

struct App {
    recorder: Recorder,
    dir: PathBuf,
    clips: Vec<ClipFile>,
    /// The clips that match `filter`, as indexes. `selected` counts these.
    shown: Vec<usize>,
    filter: String,
    /// The biggest clips first, not the newest.
    by_size: bool,
    /// The clip that the next Delete moves to the Trash.
    deleting: Option<PathBuf>,
    /// The keys go to the filter.
    typing: bool,
    /// The clip that gets a new name, and the text so far.
    renaming: Option<(PathBuf, String)>,
    /// The clip whose link the next `u` makes.
    linking: Option<PathBuf>,
    uploading: bool,
    /// The clips that `z` brings back, the last one first.
    deleted: Vec<PathBuf>,
    /// Select this clip when the list is read again.
    follow: Option<PathBuf>,
    help: bool,
    info: Option<DaemonInfo>,
    drawn: Instant,
    /// What the app cached about the clips, and the picture of one.
    thumbs: PathBuf,
    facts: HashMap<PathBuf, Facts>,
    picture: Option<(PathBuf, Picture)>,
    /// The terminal shows 24 bit colours.
    true_color: bool,
    /// The owl blinks when a clip is saved.
    blink: bool,
    selected: usize,
    /// First clip on the screen, and how many fit.
    top: usize,
    page: usize,
    /// Actions without an answer yet.
    pending: Vec<Request>,
    started: Option<Instant>,
    note: String,
    note_is_error: bool,
    color: bool,
}

pub fn run() -> Result<(), String> {
    if !std::io::stdout().is_terminal() {
        return Err("`nyxov tui` needs a terminal".into());
    }
    // `try_init` also restores the terminal on a panic.
    let result = ratatui::try_init().and_then(|mut terminal| main_loop(&mut terminal));
    ratatui::restore();
    result.map_err(|e| format!("terminal: {e}"))
}

fn main_loop(terminal: &mut DefaultTerminal) -> std::io::Result<()> {
    let (tx, rx) = mpsc::channel();
    let (wake, woken) = mpsc::channel();
    let input = tx.clone();
    std::thread::spawn(move || {
        loop {
            let event = event::read();
            let failed = event.is_err();
            if input.send(Msg::Input(event)).is_err() || failed {
                return;
            }
        }
    });
    let poller = tx.clone();
    std::thread::spawn(move || poll(&poller, &woken));

    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let mut app = App::new(!no_color);
    loop {
        terminal.draw(|frame| app.draw(frame))?;
        // Sleep until something changes the screen.
        loop {
            let Ok(msg) = rx.recv() else { return Ok(()) };
            let changed = match msg {
                Msg::Input(event) => match event? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        match app.key(key) {
                            Some(Action::Quit) => return Ok(()),
                            Some(action) => act(action, &tx),
                            None => {}
                        }
                        true
                    }
                    Event::Resize(..) => true,
                    _ => false,
                },
                Msg::Blinked => {
                    app.blink = false;
                    true
                }
                Msg::Done(req, answer) => {
                    // As the button of the window does.
                    if let Ok(Response::Shrunk(path)) = &answer {
                        act(Action::Copy(path.clone()), &tx);
                    }
                    app.done(&req, answer);
                    if app.blink {
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(BLINK);
                            let _ = tx.send(Msg::Blinked);
                        });
                    }
                    // Show the new state and the new clip at once.
                    let _ = wake.send(());
                    true
                }
                // "5 min ago" gets old while nothing else changes.
                Msg::Recorder(recorder) => {
                    app.set_recorder(recorder) || app.drawn.elapsed() > Duration::from_secs(30)
                }
                Msg::Info(info) => {
                    let changed = app.info.as_ref() != Some(&info);
                    app.info = Some(info);
                    changed
                }
                Msg::Progress(permille) => {
                    app.say(format!("Shrinking: {} %", permille / 10), false);
                    true
                }
                Msg::Clips(dir, clips) => {
                    app.set_clips(dir, clips);
                    true
                }
                Msg::File(done) => {
                    match done {
                        Ok(note) => app.say(note, false),
                        Err(e) => app.say(e, true),
                    }
                    let _ = wake.send(());
                    true
                }
                Msg::Renamed(path) => {
                    app.say(format!("Renamed: {}", file_name(&path)), false);
                    app.follow = Some(path);
                    let _ = wake.send(());
                    true
                }
                Msg::Uploading(percent) => {
                    app.say(format!("Uploading: {percent} %"), false);
                    true
                }
                Msg::Linked(done) => {
                    app.uploading = false;
                    match done {
                        Ok(link) => app.say(format!("Link, 72 hours: {link}"), false),
                        Err(e) => app.say(format!("Upload failed: {e}"), true),
                    }
                    true
                }
                Msg::Error(e) => {
                    // The start can be what failed: `d` works again.
                    app.started = None;
                    app.say(e, true);
                    true
                }
            };
            if changed {
                break;
            }
        }
    }
}

/// Send the recorder state every second, and the clips when their folder
/// changed. A message on `woken` ends the wait.
fn poll(tx: &Sender<Msg>, woken: &Receiver<()>) {
    let socket = ipc::socket_path();
    let ask = |req| send_to(&socket, &req, ipc::reply_timeout(&req));
    let (mut length, mut seen, mut polls) = (None, None, 0);
    loop {
        let slow = polls % SLOW_POLLS == 0;
        let recorder = match ask(Request::Status) {
            Ok(Response::Status(status)) => {
                if slow {
                    length = match ask(Request::Info) {
                        Ok(Response::Info(info)) => {
                            let length = info.active.as_ref();
                            let length = length.map(|p| p.recommended.buffer_seconds);
                            let _ = tx.send(Msg::Info(info));
                            length
                        }
                        _ => None,
                    };
                }
                Recorder::On(status, length)
            }
            _ if IpcStream::connect(&socket).is_err() => Recorder::Off,
            Ok(Response::Error(e)) | Err(e) => Recorder::Failed(e),
            Ok(_) => Recorder::Failed("unexpected answer from the daemon".into()),
        };
        if tx.send(Msg::Recorder(recorder)).is_err() {
            return;
        }
        if slow {
            let dir = Config::load(&config_path())
                .unwrap_or_default()
                .resolved_save_dir();
            let now = Some((clips::dir_stamp(&dir), dir));
            if now != seen {
                if let Some((_, dir)) = &now {
                    let found = clips::scan(dir).unwrap_or_else(|e| {
                        // The daemon makes the folder on the first save.
                        if e.kind() != std::io::ErrorKind::NotFound {
                            let e = format!("Cannot read {}: {e}", dir.display());
                            let _ = tx.send(Msg::Error(e));
                        }
                        Vec::new()
                    });
                    let _ = tx.send(Msg::Clips(dir.clone(), found));
                }
                seen = now;
            }
        }
        polls = match woken.recv_timeout(POLL) {
            Ok(()) => 0,
            Err(RecvTimeoutError::Timeout) => polls + 1,
            Err(RecvTimeoutError::Disconnected) => return,
        };
    }
}

fn act(action: Action, tx: &Sender<Msg>) {
    match action {
        Action::Send(req) => {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let progress = |p| drop(tx.send(Msg::Progress(p)));
                let path = ipc::socket_path();
                let answer = send_with(&path, &req, ipc::reply_timeout(&req), progress);
                let _ = tx.send(Msg::Done(req, answer));
            });
        }
        Action::Open(path) => open(&path, tx),
        Action::Copy(path) => file_job(tx, move || {
            nyxov_core::clipboard::copy_files(std::slice::from_ref(&path))
                .map(|()| format!("Copied, paste it anywhere: {}", file_name(&path)))
                .map_err(|e| format!("Cannot copy the clip: {e}"))
        }),
        Action::Delete(path) => file_job(tx, move || {
            delete(&path)
                .map(|()| format!("Moved to the Trash: {}", file_name(&path)))
                .map_err(|e| format!("Cannot delete the clip: {e}"))
        }),
        Action::Restore(path) => file_job(tx, move || {
            nyxov_core::files::restore_clip(&path)
                .map(|()| format!("Back from the Trash: {}", file_name(&path)))
                .map_err(|e| e.to_string())
        }),
        Action::Rename(from, to) => {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(match nyxov_core::files::rename_noreplace(&from, &to) {
                    Ok(()) => Msg::Renamed(to),
                    Err(e) => Msg::File(Err(e)),
                });
            });
        }
        Action::Link(path) => {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut last = None;
                let link = nyxov_cloud::share(
                    &Default::default(),
                    LINK_HOST,
                    None,
                    &path,
                    &mut |p| {
                        if last.replace(p.percent()) != Some(p.percent()) {
                            let _ = tx.send(Msg::Uploading(p.percent()));
                        }
                    },
                    &std::sync::atomic::AtomicBool::new(false),
                );
                let _ = tx.send(Msg::Linked(link.map_err(|e| e.to_string())));
            });
        }
        Action::Start => {
            // As in the app: an AppImage daemon needs its own mount, because
            // the one of this process goes away with it.
            let cmd = match std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
                Some(image) => {
                    let mut cmd = Command::new(image);
                    cmd.arg("daemon");
                    cmd
                }
                None => Command::new(daemon_program()),
            };
            spawn(cmd, tx);
        }
        Action::Quit => {}
    }
}

/// Run a job on a file away from the screen.
fn file_job(tx: &Sender<Msg>, job: impl FnOnce() -> Result<String, String> + Send + 'static) {
    let tx = tx.clone();
    std::thread::spawn(move || drop(tx.send(Msg::File(job()))));
}

/// Move a clip to the Trash.
fn delete(path: &Path) -> Result<(), String> {
    // Else the `trash` crate can copy the clip to the home drive.
    #[cfg(target_os = "linux")]
    nyxov_core::cleanup::trash_ready(path.parent().unwrap_or(path))?;
    trash::delete(path).map_err(|e| e.to_string())
}

/// Open a clip or a folder with the program of the desktop.
fn open(path: &Path, tx: &Sender<Msg>) {
    #[cfg(windows)]
    let cmd = {
        use std::os::windows::process::CommandExt;
        // Explorer splits at a comma outside of quotes. A Windows path has
        // no quote in it.
        let mut quoted = std::ffi::OsString::from("\"");
        quoted.push(path);
        quoted.push("\"");
        let mut cmd = Command::new("explorer.exe");
        cmd.raw_arg(quoted);
        cmd
    };
    #[cfg(not(windows))]
    let cmd = {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(path);
        cmd
    };
    spawn(cmd, tx);
}

/// Start `cmd` away from this terminal, and report when it fails.
fn spawn(mut cmd: Command, tx: &Sender<Msg>) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    #[cfg(windows)]
    {
        // Its own console, so it stays when this one closes.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NO_WINDOW);
    }
    let name = cmd.get_program().to_string_lossy().into_owned();
    let tx = tx.clone();
    match cmd.spawn() {
        Err(e) => {
            let _ = tx.send(Msg::Error(format!("Cannot start {name}: {e}")));
        }
        Ok(mut child) => {
            std::thread::spawn(move || {
                // Explorer always ends with 1.
                if let Ok(status) = child.wait()
                    && !status.success()
                    && name != "explorer.exe"
                {
                    let _ = tx.send(Msg::Error(format!("{name} failed: {status}")));
                }
            });
        }
    }
}

impl App {
    fn new(color: bool) -> Self {
        Self {
            recorder: Recorder::Connecting,
            dir: PathBuf::new(),
            clips: Vec::new(),
            shown: Vec::new(),
            filter: String::new(),
            by_size: false,
            deleting: None,
            typing: false,
            renaming: None,
            linking: None,
            uploading: false,
            deleted: Vec::new(),
            follow: None,
            help: false,
            info: None,
            drawn: Instant::now(),
            thumbs: nyxov_core::config::cache_dir().join("thumbs"),
            facts: HashMap::new(),
            picture: None,
            true_color: cfg!(windows)
                || std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit"),
            blink: false,
            selected: 0,
            top: 0,
            page: 1,
            pending: Vec::new(),
            started: None,
            note: String::new(),
            note_is_error: false,
            color,
        }
    }

    fn say(&mut self, note: impl Into<String>, is_error: bool) {
        self.note = note.into();
        self.note_is_error = is_error;
    }

    /// True when the screen changes.
    fn set_recorder(&mut self, recorder: Recorder) -> bool {
        if matches!(recorder, Recorder::On(..)) && self.started.take().is_some() {
            self.say("The recorder runs", false);
        }
        let changed = self.recorder != recorder;
        self.recorder = recorder;
        changed
    }

    fn current(&self) -> Option<&ClipFile> {
        self.shown
            .get(self.selected)
            .and_then(|&i| self.clips.get(i))
    }

    /// Keep the selected clip, but stay on the newest one.
    fn set_clips(&mut self, dir: PathBuf, clips: Vec<ClipFile>) {
        let old = (self.selected > 0 || self.follow.is_some())
            .then(|| self.current().map(|c| c.path.clone()))
            .flatten();
        let old = self.follow.take().or(old);
        self.dir = dir;
        self.clips = clips;
        self.facts.clear();
        self.picture = None;
        self.apply_filter(old);
    }

    /// Find the clips for `filter`, and `keep` among them.
    fn apply_filter(&mut self, keep: Option<PathBuf>) {
        let words = self.filter.to_lowercase();
        let fits = |clip: &ClipFile| {
            let name = clip.path.strip_prefix(&self.dir).unwrap_or(&clip.path);
            let name = name.to_string_lossy().to_lowercase();
            words.split_whitespace().all(|w| name.contains(w))
        };
        self.shown = (0..self.clips.len())
            .filter(|&i| fits(&self.clips[i]))
            .collect();
        if self.by_size {
            (self.shown).sort_by_key(|&i| std::cmp::Reverse(self.clips[i].bytes));
        }
        self.selected = keep
            .and_then(|keep| self.shown.iter().position(|&i| self.clips[i].path == keep))
            .unwrap_or(self.selected)
            .min(self.shown.len().saturating_sub(1));
    }

    /// A key while the filter gets the text.
    fn type_filter(&mut self, code: KeyCode) {
        let keep = self.current().map(|c| c.path.clone());
        match code {
            KeyCode::Enter => self.typing = false,
            KeyCode::Esc => {
                self.typing = false;
                self.filter.clear();
            }
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Char(c) => self.filter.push(c),
            _ => return,
        }
        self.apply_filter(keep);
    }

    /// A key while a clip gets a new name.
    fn type_name(&mut self, code: KeyCode) -> Option<Action> {
        self.note_is_error = false;
        let (path, name) = self.renaming.as_mut()?;
        match code {
            KeyCode::Esc => self.renaming = None,
            KeyCode::Backspace => drop(name.pop()),
            KeyCode::Char(c) if !c.is_control() => name.push(c),
            KeyCode::Enter => match nyxov_core::files::rename_target(path, name) {
                Ok(to) => {
                    let (from, _) = self.renaming.take()?;
                    return (from != to).then_some(Action::Rename(from, to));
                }
                Err(e) => self.say(e, true),
            },
            _ => {}
        }
        None
    }

    fn is_recording(&self, path: &Path) -> bool {
        matches!(&self.recorder, Recorder::On(s, _)
            if s.recording && s.recording_path.as_deref() == Some(path))
    }

    fn done(&mut self, req: &Request, answer: Result<Response, String>) {
        self.pending.retain(|p| p != req);
        match answer {
            Ok(Response::Shrunk(path)) => {
                self.say(format!("Ready for Discord: {}", file_name(&path)), false);
            }
            Ok(Response::Clip(path)) => {
                self.blink = true;
                self.say(format!("Saved: {}", file_name(&path)), false);
            }
            Ok(Response::Status(s)) if matches!(req, Request::Record(_)) => {
                let note = match &s.recording_path {
                    _ if s.recording => "Recording started".into(),
                    Some(path) => format!("Recording stopped: {}", file_name(path)),
                    None => "Recording stopped".into(),
                };
                self.say(note, false);
            }
            Ok(Response::Status(s)) => {
                let note = if s.paused { "Paused" } else { "Resumed" };
                self.say(note, false);
            }
            Ok(Response::Ok) => self.say("Marker set", false),
            Ok(Response::Error(e)) | Err(e) => self.say(e, true),
            Ok(_) => self.say("unexpected answer from the daemon", true),
        }
    }

    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return (key.code == KeyCode::Char('c')).then_some(Action::Quit);
        }
        if self.renaming.is_some() {
            return self.type_name(key.code);
        }
        if self.help {
            self.help = false;
            return None;
        }
        if self.typing && !matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.type_filter(key.code);
            return None;
        }
        let last = self.shown.len().saturating_sub(1);
        let deleting = self.deleting.take();
        let linking = self.linking.take();
        if deleting.is_some() || linking.is_some() {
            self.say("", false);
        }
        let request = match key.code {
            KeyCode::Esc if !self.filter.is_empty() => {
                self.type_filter(KeyCode::Esc);
                return None;
            }
            KeyCode::Char('q') | KeyCode::Esc => return Some(Action::Quit),
            KeyCode::Char('/') => {
                self.typing = true;
                return None;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                return None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(last);
                return None;
            }
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(self.page);
                return None;
            }
            KeyCode::PageDown => {
                self.selected = (self.selected + self.page).min(last);
                return None;
            }
            KeyCode::Home => {
                self.selected = 0;
                return None;
            }
            KeyCode::End => {
                self.selected = last;
                return None;
            }
            KeyCode::Enter => {
                let clip = self.current()?;
                return Some(Action::Open(clip.path.clone()));
            }
            KeyCode::Char('c') => {
                let clip = self.current()?;
                return Some(Action::Copy(clip.path.clone()));
            }
            KeyCode::Delete => {
                // A held key must not answer the question.
                if key.kind == KeyEventKind::Repeat {
                    self.deleting = deleting;
                    return None;
                }
                let path = self.current()?.path.clone();
                let name = file_name(&path);
                if self.is_recording(&path) {
                    self.say("This recording still runs", true);
                    return None;
                }
                if deleting.as_ref() == Some(&path) {
                    self.deleted.push(path.clone());
                    return Some(Action::Delete(path));
                }
                self.say(format!("Press Del again to delete {name}"), true);
                self.deleting = Some(path);
                return None;
            }
            KeyCode::Char('?') => {
                self.help = true;
                return None;
            }
            KeyCode::Char('z') => {
                let Some(path) = self.deleted.pop() else {
                    self.say("Nothing to bring back", false);
                    return None;
                };
                self.follow = Some(path.clone());
                return Some(Action::Restore(path));
            }
            KeyCode::Char('n') => {
                let path = self.current()?.path.clone();
                if self.is_recording(&path) {
                    self.say("This recording still runs", true);
                    return None;
                }
                let name = path.file_stem()?.to_string_lossy().into_owned();
                self.renaming = Some((path, name));
                self.say("", false);
                return None;
            }
            KeyCode::Char('u') => {
                // A held key must not answer the question.
                if key.kind == KeyEventKind::Repeat {
                    self.linking = linking;
                    return None;
                }
                let clip = self.current()?;
                let (path, bytes) = (clip.path.clone(), clip.bytes);
                if self.uploading {
                    self.say("Another clip uploads now", true);
                } else if let Some(why) = LINK_HOST.block(bytes) {
                    self.say(why, true);
                } else if linking.as_ref() == Some(&path) {
                    self.uploading = true;
                    self.say("Uploading", false);
                    return Some(Action::Link(path));
                } else {
                    self.say(
                        format!(
                            "Press u again: {} goes to {}, anyone with the link can watch it",
                            file_name(&path),
                            LINK_HOST.name()
                        ),
                        true,
                    );
                    self.linking = Some(path);
                }
                return None;
            }
            KeyCode::Char('b') => {
                let keep = self.current().map(|c| c.path.clone());
                self.by_size = !self.by_size;
                self.apply_filter(keep);
                return None;
            }
            KeyCode::Char('o') => {
                let clip = self.current();
                let dir = clip.and_then(|c| c.path.parent()).unwrap_or(&self.dir);
                return Some(Action::Open(dir.to_path_buf()));
            }
            KeyCode::Char('d') => {
                if self.recorder != Recorder::Off {
                    self.say("The recorder runs already", false);
                    return None;
                }
                if self.started.is_some_and(|t| t.elapsed() < START_WAIT) {
                    return None;
                }
                self.started = Some(Instant::now());
                self.say("Starting the recorder", false);
                return Some(Action::Start);
            }
            KeyCode::Char('s') => Request::Clip,
            KeyCode::Char('1') => Request::ClipLast(15),
            KeyCode::Char('2') => Request::ClipLast(30),
            KeyCode::Char('r') => Request::Record(RecordAction::Toggle),
            KeyCode::Char('m') => Request::Marker,
            KeyCode::Char('p') => Request::Toggle,
            KeyCode::Char('x') => {
                let input = self.current()?.path.clone();
                if fits(&input, DISCORD_MB) {
                    self.say(format!("Already under {DISCORD_MB} MB"), false);
                    return None;
                }
                Request::Shrink {
                    input,
                    target_mb: DISCORD_MB,
                    edit: Default::default(),
                }
            }
            _ => return None,
        };
        if self.recorder == Recorder::Off {
            self.say("The recorder is not running. Press d to start it", true);
            return None;
        }
        // A held key repeats.
        if self.pending.contains(&request) {
            return None;
        }
        if matches!(request, Request::Clip | Request::ClipLast(_)) {
            self.say("Saving the clip", false);
        }
        if matches!(request, Request::Shrink { .. }) {
            // The recorder runs one job at a time.
            if (self.pending.iter()).any(|p| matches!(p, Request::Shrink { .. })) {
                self.say("Another clip shrinks now", true);
                return None;
            }
            self.say("Shrinking", false);
        }
        self.pending.push(request.clone());
        Some(Action::Send(request))
    }

    fn fg(&self, color: Color) -> Style {
        if self.color {
            Style::new().fg(color)
        } else {
            Style::new()
        }
    }

    fn bg(&self, color: Color) -> Style {
        if self.color {
            Style::new().bg(color)
        } else {
            Style::new()
        }
    }

    fn state(&self) -> (&'static str, Color) {
        match &self.recorder {
            Recorder::Connecting => ("Connecting", Color::Yellow),
            Recorder::Off => ("Recorder not running", Color::Red),
            Recorder::Failed(_) => ("Recorder error", Color::Red),
            Recorder::On(s, _) if s.halted => ("Halted", Color::Red),
            Recorder::On(s, _) if s.paused => ("Paused", Color::Yellow),
            Recorder::On(s, _) if s.buffering => ("Replay on", Color::Green),
            Recorder::On(..) => ("Waiting", Color::Yellow),
        }
    }

    fn header(&self) -> Vec<Vec<Span<'static>>> {
        let (state, color) = self.state();
        let mut items = vec![
            vec![Span::styled(
                concat!("Nyxov ", env!("CARGO_PKG_VERSION")),
                Style::new().bold(),
            )],
            vec![Span::styled(state, self.fg(color).bold())],
        ];
        if let Recorder::On(s, length) = &self.recorder {
            if s.recording {
                let time = format_duration(Duration::from_secs(s.recording_seconds.into()));
                items.push(vec![
                    Span::styled("● ", self.fg(Color::Red)),
                    Span::raw(format!("Recording {time}")),
                ]);
            }
            let held = held(s);
            items.push(vec![Span::raw(match length {
                Some(length) => format!("Buffer {held} of {length} s"),
                None => format!("Buffer {held} s"),
            })]);
            items.push(vec![Span::raw(format!("Dropped frames {}", s.drops))]);
        }
        items
    }

    /// The keys that do something now. `short`: only those that a small
    /// screen has room for, `?` shows the others.
    fn footer(&self, short: bool) -> Vec<Vec<Span<'static>>> {
        let mut keys = match &self.recorder {
            Recorder::On(s, _) => vec![
                ("s", "save clip"),
                ("1", "last 15 s"),
                ("2", "last 30 s"),
                (
                    "r",
                    if s.recording {
                        "stop recording"
                    } else {
                        "record"
                    },
                ),
                ("m", "marker"),
                (
                    "p",
                    if s.paused || s.halted {
                        "resume"
                    } else {
                        "pause"
                    },
                ),
            ],
            Recorder::Off => vec![("d", "start the recorder")],
            _ => Vec::new(),
        };
        if matches!(self.recorder, Recorder::On(..)) && !self.shown.is_empty() {
            keys.push(("x", "fit into Discord"));
        }
        if !self.shown.is_empty() {
            keys.extend([
                ("Enter", "open"),
                ("c", "copy"),
                ("u", "link"),
                ("n", "rename"),
                ("Del", "delete"),
                (
                    "b",
                    if self.by_size {
                        "newest first"
                    } else {
                        "biggest first"
                    },
                ),
            ]);
        }
        if !self.deleted.is_empty() {
            keys.push(("z", "undo delete"));
        }
        keys.extend([
            ("o", "folder"),
            ("/", "search"),
            ("Up/Down", "move"),
            ("?", "help"),
            ("q", "quit"),
        ]);
        if short {
            keys.retain(|(key, _)| !["u", "n", "z", "b", "o"].contains(key));
        }
        keys.into_iter()
            .map(|(key, what)| {
                vec![
                    Span::styled(key, self.fg(Color::Cyan).bold()),
                    Span::raw(format!(" {what}")),
                ]
            })
            .collect()
    }

    fn draw(&mut self, frame: &mut Frame) {
        self.drawn = Instant::now();
        let area = frame.area();
        if self.help {
            return self.draw_help(frame, area);
        }
        if area.width >= BIG.0 && area.height >= BIG.1 {
            self.draw_big(frame, area);
        } else {
            self.draw_small(frame, area);
        }
    }

    fn draw_help(&self, frame: &mut Frame, area: Rect) {
        let lines = HELP.map(|(key, what)| {
            Line::from_iter([
                Span::styled(format!("  {key:<11}"), self.fg(Color::Cyan).bold()),
                Span::raw(what),
            ])
        });
        let title = Line::styled(" Keys, any key closes this ", self.fg(WHITE).bold());
        let text = Paragraph::new(Vec::from(lines)).block(self.block(title));
        frame.render_widget(text, area);
    }

    fn hint(&self) -> &str {
        match &self.recorder {
            Recorder::On(s, _) => s.hotkey_hint.as_deref().unwrap_or_default(),
            Recorder::Failed(e) => e,
            _ => "",
        }
    }

    fn block(&self, title: Line<'static>) -> Block<'static> {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(self.fg(LINE))
            .title(title)
    }

    fn eyes(&self) -> Vec<Line<'static>> {
        let on = match &self.recorder {
            Recorder::On(s, _) => s.recording || (s.buffering && !s.paused && !s.halted),
            _ => false,
        };
        if !on || self.blink {
            let style = self.fg(if on { WHITE } else { DIM });
            return EYES_CLOSED.map(|row| Line::styled(row, style)).into();
        }
        // The pupil blinks with the seconds of a recording.
        let lit = !matches!(&self.recorder, Recorder::On(s, _) if s.recording && s.recording_seconds % 2 == 1);
        let red = self.fg(if lit { RED } else { Color::Indexed(88) });
        let row = |(eye, pupil): (&'static str, &'static str)| {
            Line::from_iter(eye.chars().zip(pupil.chars()).map(|(e, p)| {
                if p == ' ' {
                    Span::styled(e.to_string(), self.fg(WHITE))
                } else {
                    Span::styled(p.to_string(), red)
                }
            }))
        };
        EYES.into_iter().zip(PUPIL).map(row).collect()
    }

    /// What the recorder uses: codec, frame rate, preset, save key.
    fn setup(&self) -> String {
        let Some(info) = &self.info else {
            return String::new();
        };
        let mut parts = Vec::new();
        if let Some(p) = &info.active {
            let r = &p.recommended;
            parts.push(match r.codec.as_str() {
                "h264" => "H.264".to_string(),
                other => other.to_uppercase(),
            });
            parts.push(format!("{} fps", r.fps));
            parts.extend(r.nvenc_preset.clone());
            parts.push(r.rate_control.to_uppercase());
        }
        if let Some(key) = &info.hotkey.trigger {
            parts.push(format!("{key} saves"));
        }
        parts.join(" · ")
    }

    fn banner(&self, frame: &mut Frame, area: Rect) {
        let title = Line::from_iter([
            Span::styled(" Nyxov ", self.fg(WHITE).bold()),
            Span::styled(concat!(env!("CARGO_PKG_VERSION"), " "), self.fg(DIM)),
        ]);
        let block = self.block(title);
        let [_, eyes, _, text, _] = Layout::horizontal([
            Constraint::Length(1),
            Constraint::Length(26),
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(block.inner(area));
        frame.render_widget(block, area);
        frame.render_widget(Paragraph::new(self.eyes()), eyes);

        let width = usize::from(text.width);
        let mut lines: Vec<Line> = WORDMARK
            .map(|row| Line::styled(row, Style::new().bold()))
            .into();
        let (state, color) = self.state();
        let mut line = vec![
            Span::styled("● ", self.fg(color)),
            Span::styled(state, self.fg(color).bold()),
        ];
        if let Recorder::On(s, length) = &self.recorder {
            if s.recording {
                let time = format_duration(Duration::from_secs(s.recording_seconds.into()));
                line.push(Span::styled(
                    format!("   ● Recording {time}"),
                    self.fg(RED).bold(),
                ));
            }
            if s.drops > 0 {
                line.push(Span::styled(
                    format!("   Dropped frames {}", s.drops),
                    self.fg(Color::Yellow),
                ));
            }
            lines.push(line.into());
            let (held, full) = (held(s), length.unwrap_or(0));
            let label = match full {
                0 => format!("  {held} s"),
                full => format!("  {held} of {full} s"),
            };
            let bar = width.saturating_sub(label.len()).min(40);
            let done = match full {
                0 => 0,
                full => bar * held.min(full) as usize / full as usize,
            };
            lines.push(Line::from_iter([
                Span::styled("━".repeat(done), self.fg(RED)),
                Span::styled("─".repeat(bar - done), self.fg(LINE)),
                Span::raw(label),
            ]));
            lines.push(Line::styled(cut(&self.setup(), width), self.fg(DIM)));
        } else {
            lines.push(line.into());
            if self.recorder == Recorder::Off {
                lines.push(Line::raw(""));
                lines.push(Line::styled("Press d to wake it up", self.fg(DIM)));
            }
        }
        frame.render_widget(Paragraph::new(lines), text);
    }

    fn draw_big(&mut self, frame: &mut Frame, area: Rect) {
        let width = usize::from(area.width);
        let footer = flow(self.footer(false), width.saturating_sub(2));
        let hint = cut(self.hint(), 2 * width.saturating_sub(2));
        let hint_rows = Span::raw(&hint).width().div_ceil(width - 2) as u16;
        let [top, hint_area, body, note, keys] = Layout::vertical([
            Constraint::Length(8),
            Constraint::Length(hint_rows),
            Constraint::Min(4),
            Constraint::Length(1),
            Constraint::Length(footer.len() as u16),
        ])
        .areas(area);
        self.banner(frame, top);
        let inside = |r: Rect| r.inner(ratatui::layout::Margin::new(1, 0));
        frame.render_widget(
            Paragraph::new(hint)
                .style(self.fg(Color::Yellow))
                .wrap(Wrap { trim: true }),
            inside(hint_area),
        );
        let side = match area.width {
            0..DETAILS_WIDTH => 0,
            w => (w * 2 / 5).min(66),
        };
        let [list, details] =
            Layout::horizontal([Constraint::Min(20), Constraint::Length(side)]).areas(body);
        self.list(frame, list);
        if side > 0 {
            self.details(frame, details);
        }
        frame.render_widget(self.note_line(width - 2), inside(note));
        frame.render_widget(Paragraph::new(footer), inside(keys));
    }

    fn list(&mut self, frame: &mut Frame, area: Rect) {
        let bytes = self.shown.iter().map(|&i| self.clips[i].bytes).sum();
        let count = match self.shown.len() {
            0 => String::new(),
            n => format!("{n} · {} ", format_size(bytes)),
        };
        let title = Line::from_iter([
            Span::styled(" Clips ", self.fg(WHITE).bold()),
            Span::styled(count, self.fg(DIM)),
        ]);
        let mut block = self.block(title);
        if self.typing || !self.filter.is_empty() {
            let end = if self.typing { "▏" } else { "" };
            let text = format!(" / {}{end} ", cut(&self.filter, 24));
            block = block.title(Line::styled(text, self.fg(RED).bold()).right_aligned());
        }
        let dir = cut(
            &self.dir.to_string_lossy(),
            usize::from(area.width.saturating_sub(6)),
        );
        block = block.title_bottom(Line::styled(format!(" {dir} "), self.fg(DIM)));
        let rows = block.inner(area);
        frame.render_widget(block, area);
        self.scroll(rows.height);
        if self.shown.is_empty() {
            let text = if self.clips.is_empty() {
                "No clips yet"
            } else {
                "No clip matches"
            };
            frame.render_widget(Paragraph::new(format!(" {text}")).style(self.fg(DIM)), rows);
            return;
        }
        let width = usize::from(rows.width);
        for ix in self.top..(self.top + self.page).min(self.shown.len()) {
            self.learn(self.shown[ix]);
        }
        let shown = self.shown.iter().enumerate().skip(self.top).take(self.page);
        // The game column is as wide as its longest name: the clip names get the rest.
        let game = |(_, &clip): (usize, &usize)| Span::raw(self.game_of(&self.clips[clip])).width();
        let games = shown.clone().map(game).max().unwrap_or(0).min(18);
        let lines: Vec<Line> = shown
            .map(|(ix, &clip)| self.big_row(&self.clips[clip], width, games, ix == self.selected))
            .collect();
        frame.render_widget(Paragraph::new(lines), rows);
        if self.shown.len() > self.page {
            let mut state = ScrollbarState::new(self.shown.len() - self.page + 1)
                .viewport_content_length(self.page)
                .position(self.top);
            let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(None)
                .thumb_symbol("┃")
                .thumb_style(self.fg(DIM));
            let side = area.inner(ratatui::layout::Margin::new(0, 1));
            frame.render_stateful_widget(bar, side, &mut state);
        }
    }

    /// Read what the app cached about a clip. A clip that the app did not
    /// show yet has nothing there, so it is asked again.
    fn learn(&mut self, clip: usize) {
        let clip = &self.clips[clip];
        if self.facts.contains_key(&clip.path) {
            return;
        }
        let file = clips::cache_path(&self.thumbs, &clip.path, clip.bytes, clip.modified);
        let read = |ext| std::fs::read_to_string(file.with_extension(ext)).ok();
        let Some(length) = read("dur") else { return };
        let facts = Facts {
            length: (length.trim().parse().ok())
                .filter(|&us| us > 0)
                .map(Duration::from_micros),
            game: read("game").filter(|g| !g.is_empty()),
        };
        self.facts.insert(clip.path.clone(), facts);
    }

    /// The game: the tag of the clip, else its folder.
    fn game_of(&self, clip: &ClipFile) -> String {
        let tag = self.facts.get(&clip.path).and_then(|f| f.game.clone());
        tag.unwrap_or_else(|| game(clip, &self.dir))
    }

    fn length_of(&self, clip: &ClipFile) -> String {
        let length = self.facts.get(&clip.path).and_then(|f| f.length);
        length.map(format_duration).unwrap_or_default()
    }

    /// `picture` as lines of text: each cell is a 2 by 2 block of pixels in
    /// the two colours that fit it best.
    fn picture_lines(&self, picture: &Picture, width: usize, rows: usize) -> Vec<Line<'static>> {
        let color = |[r, g, b]: [i32; 3]| {
            if self.true_color {
                Color::Rgb(r as u8, g as u8, b as u8)
            } else {
                let step = |v: i32| (v * 5 + 127) / 255;
                Color::Indexed((16 + 36 * step(r) + 6 * step(g) + step(b)) as u8)
            }
        };
        let cell = |x: usize, y: usize| {
            let four = [(0, 0), (1, 0), (0, 1), (1, 1)]
                .map(|(dx, dy)| picture.average(2 * x + dx, 2 * y + dy, 2 * width, 2 * rows));
            let (_, mask, fg, bg) = (0..8usize)
                .map(|mask| {
                    let (fg, bg) = (mean(&four, mask), mean(&four, !mask));
                    let off = |i: usize| {
                        let own = if mask >> i & 1 == 1 { fg } else { bg };
                        (0..3).map(|c| (four[i][c] - own[c]).pow(2)).sum::<i32>()
                    };
                    ((0..4).map(off).sum::<i32>(), mask, fg, bg)
                })
                .min_by_key(|(off, ..)| *off)
                .expect("eight masks");
            Span::styled(QUARTERS[mask], Style::new().fg(color(fg)).bg(color(bg)))
        };
        (0..rows)
            .map(|y| Line::from_iter((0..width).map(|x| cell(x, y))))
            .collect()
    }

    /// Mark, name, game, length, age and size.
    fn big_row(
        &self,
        clip: &ClipFile,
        width: usize,
        games: usize,
        selected: bool,
    ) -> Line<'static> {
        let end = format!(
            "{:>6} {:>11} {:>9} ",
            self.length_of(clip),
            age(clip.modified),
            format_size(clip.bytes)
        );
        let game = cut(&self.game_of(clip), games);
        let room = width.saturating_sub(2 + 2 + games + end.len());
        let name = cut(&file_name(&clip.path), room);
        let fill = |text: &str, to: usize| " ".repeat(to.saturating_sub(Span::raw(text).width()));
        let (pad, game_pad) = (fill(&name, room), fill(&game, games));
        let style = if selected {
            Style::new().bold()
        } else {
            Style::new()
        };
        let line = Line::from_iter([
            Span::styled(if selected { "▌ " } else { "  " }, self.fg(RED)),
            Span::styled(format!("{name}{pad}"), style),
            Span::styled(format!("  {game}{game_pad}"), self.fg(DIM)),
            Span::styled(end, if selected { style } else { self.fg(DIM) }),
        ]);
        if selected {
            line.style(self.bg(ROW))
        } else {
            line
        }
    }

    fn details(&mut self, frame: &mut Frame, area: Rect) {
        let block = self.block(Line::styled(" Selected ", self.fg(WHITE).bold()));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let Some(clip) = self.current().cloned() else {
            return;
        };
        if self.picture.as_ref().is_none_or(|(p, _)| *p != clip.path) {
            let file = clips::cache_path(&self.thumbs, &clip.path, clip.bytes, clip.modified);
            self.picture = read_png(&file).map(|p| (clip.path.clone(), p));
        }
        let label = |name: &'static str, value: String| {
            Line::from_iter([
                Span::styled(format!(" {name:<8}"), self.fg(DIM)),
                Span::raw(cut(&value, usize::from(inner.width).saturating_sub(10))),
            ])
        };
        let mut lines = Vec::new();
        if let Some((_, p)) = self.picture.as_ref().filter(|_| self.color) {
            // Two pixels in a cell, so a cell is about square on screen.
            let (room, most) = (
                usize::from(inner.width).saturating_sub(2),
                usize::from(inner.height).saturating_sub(7),
            );
            let rows = (room * p.height / p.width / 2).min(most);
            let width = (rows * 2 * p.width / p.height).min(room);
            if rows >= 4 {
                lines.extend(self.picture_lines(p, width, rows).into_iter().map(|mut l| {
                    l.spans
                        .insert(0, Span::raw(" ".repeat((room - width) / 2 + 1)));
                    l
                }));
                lines.push(Line::raw(""));
            }
        }
        lines.push(label("Name", file_name(&clip.path)));
        let game = self.game_of(&clip);
        if !game.is_empty() {
            lines.push(label("Game", game));
        }
        let length = self.length_of(&clip);
        if !length.is_empty() {
            lines.push(label("Length", length));
        }
        lines.push(label("Saved", date(clip.modified)));
        lines.push(label("Size", format_size(clip.bytes)));
        let discord = if clip.bytes <= u64::from(DISCORD_MB) * 1_000_000 {
            "fits".to_string()
        } else {
            "too big, x makes it fit".to_string()
        };
        lines.push(label("Discord", discord));
        frame.render_widget(Paragraph::new(lines), inner);
    }

    /// Scroll only as far as the selection needs.
    fn scroll(&mut self, rows: u16) {
        self.page = usize::from(rows).max(1);
        self.top = self
            .top
            .min(self.shown.len().saturating_sub(self.page))
            .clamp((self.selected + 1).saturating_sub(self.page), self.selected);
    }

    fn note_line(&self, width: usize) -> Paragraph<'static> {
        if let Some((_, name)) = &self.renaming
            && !self.note_is_error
        {
            // The end of a long name is where the text goes.
            let name: Vec<char> = name.chars().collect();
            let from = name.len().saturating_sub(width.saturating_sub(12));
            let name = String::from_iter(&name[from..]);
            return Paragraph::new(format!("New name: {name}▏")).style(self.fg(WHITE).bold());
        }
        let color = if self.note_is_error {
            Color::Red
        } else {
            Color::Green
        };
        Paragraph::new(cut(&self.note, width)).style(self.fg(color))
    }

    fn draw_small(&mut self, frame: &mut Frame, area: Rect) {
        let width = usize::from(area.width);
        let mut header = flow(self.header(), width);
        let footer = flow(self.footer(true), width);
        // Two lines, a small screen has no more.
        let hint = cut(self.hint(), 2 * width);
        let hint_rows = Span::raw(&hint).width().div_ceil(width.max(1)) as u16;
        header.truncate(3);
        let [top, hint_area, list, note, keys] = Layout::vertical([
            Constraint::Length(header.len() as u16),
            Constraint::Length(hint_rows),
            Constraint::Min(2),
            Constraint::Length(1),
            Constraint::Length(footer.len() as u16),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(header), top);
        frame.render_widget(
            Paragraph::new(hint)
                .style(self.fg(Color::Yellow))
                .wrap(Wrap { trim: true }),
            hint_area,
        );

        let title = format!("Clips ({}) in {}", self.shown.len(), self.dir.display());
        let block = Block::new().borders(Borders::TOP).title(cut(&title, width));
        let rows = block.inner(list);
        frame.render_widget(block, list);
        self.scroll(rows.height);
        let shown = self.shown.iter().map(|&i| &self.clips[i]);
        let shown = shown.enumerate().skip(self.top).take(self.page);
        let lines: Vec<Line> = shown
            .map(|(ix, clip)| {
                let line = Line::raw(row(clip, &self.dir, width, ix == self.selected));
                if ix == self.selected {
                    line.style(Style::new().reversed())
                } else {
                    line
                }
            })
            .collect();
        frame.render_widget(
            if lines.is_empty() {
                Paragraph::new("No clips yet")
            } else {
                Paragraph::new(lines)
            },
            rows,
        );

        frame.render_widget(self.note_line(width), note);
        frame.render_widget(Paragraph::new(footer), keys);
    }
}

/// One line of the list: name (with the game folder), date and size. A
/// narrow screen has no date; the names of the daemon hold it.
fn row(clip: &ClipFile, dir: &Path, width: usize, selected: bool) -> String {
    let name = clip.path.strip_prefix(dir).unwrap_or(&clip.path);
    let mark = if selected { "> " } else { "  " };
    let mut end = format!(" {:>8}", format_size(clip.bytes));
    if width >= 60 {
        end = format!("  {}{end}", date(clip.modified));
    }
    let room = width.saturating_sub(mark.len() + end.len());
    let name = cut(&name.to_string_lossy(), room);
    let pad = room.saturating_sub(Span::raw(&name).width());
    format!("{mark}{name}{:pad$}{end}", "")
}

/// The seconds that a clip save can use: the kept buffer counts while the
/// live one is empty.
fn held(s: &StatusInfo) -> u32 {
    match s.buffer_seconds {
        0 => s.retained_seconds,
        n => n,
    }
}

/// The thumbnail that the app made. The file is ours, but it can be broken
/// or cut off: then there is no picture.
fn read_png(path: &Path) -> Option<Picture> {
    let file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = reader.info().size();
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return None;
    }
    let mut data = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut data).ok()?;
    let step = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => return None,
    };
    data.truncate(info.buffer_size());
    let rgb = data.chunks_exact(step).flat_map(|p| [p[0], p[1], p[2]]);
    Some(Picture {
        width: width as usize,
        height: height as usize,
        rgb: rgb.collect(),
    })
}

/// The folder of a clip below the save folder, which is the game.
fn game(clip: &ClipFile, dir: &Path) -> String {
    let rest = clip.path.strip_prefix(dir).ok().and_then(Path::parent);
    rest.unwrap_or(Path::new("")).to_string_lossy().into_owned()
}

/// `5 min ago`, or the day.
fn age(time: SystemTime) -> String {
    let secs = time.elapsed().unwrap_or_default().as_secs();
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => date(time)[..].chars().take(10).collect(),
    }
}

/// Local time `YYYY-MM-DD HH:MM`.
fn date(time: SystemTime) -> String {
    jiff::Timestamp::try_from(time)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Put `items` side by side, and on a new line where the next one does not
/// fit.
fn flow(items: Vec<Vec<Span<'static>>>, width: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = Vec::new();
    for item in items {
        let item = Line::from(item);
        match lines.last_mut() {
            Some(line) if line.width() + 2 + item.width() <= width => {
                line.push_span("  ");
                line.extend(item.spans);
            }
            _ => lines.push(item),
        }
    }
    lines
}

/// `text` without control characters and without the marks that turn the
/// writing direction, at most `width` cells wide.
fn cut(text: &str, width: usize) -> String {
    let turns = |c| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() && !turns(*c))
        .collect();
    let span = Span::raw(&text);
    if span.width() <= width {
        return text;
    }
    let (mut out, mut used) = (String::new(), 1);
    for part in span.styled_graphemes(Style::new()) {
        used += Span::raw(part.symbol).width();
        if used > width {
            break;
        }
        out.push_str(part.symbol);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn status() -> StatusInfo {
        StatusInfo {
            buffering: true,
            paused: false,
            halted: false,
            buffer_seconds: 45,
            capped: false,
            retained_seconds: 0,
            drops: 3,
            hotkey_hint: None,
            recording: false,
            recording_seconds: 0,
            recording_path: None,
            direct_capture: ipc::DirectCapture::Off,
        }
    }

    fn clip(name: &str) -> ClipFile {
        ClipFile {
            path: Path::new("/clips").join(name),
            bytes: 48_210_000,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        }
    }

    fn app(recorder: Recorder, names: &[&str]) -> App {
        let mut app = App::new(true);
        app.set_recorder(recorder);
        app.set_clips("/clips".into(), names.iter().map(|n| clip(n)).collect());
        app
    }

    /// The text of the screen, one string per line.
    fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let cells = terminal.backend().buffer().content();
        cells
            .chunks(width.into())
            .map(|line| line.iter().map(|c| c.symbol()).collect::<String>())
            .collect()
    }

    fn press(app: &mut App, code: KeyCode) -> Option<Action> {
        app.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn a_running_replay_shows_state_clips_and_keys() {
        let names = ["CS2/Nyxov_2026-12-23_14-05-09.mkv", "b.mp4"];
        let mut app = app(Recorder::On(status(), Some(120)), &names);
        app.done(&Request::Clip, Ok(Response::Clip("/clips/b.mp4".into())));
        let lines = screen(&mut app, 75, 24);
        for part in ["Replay on", "Buffer 45 of 120 s", "Dropped frames 3"] {
            assert!(lines[0].contains(part), "{}", lines[0]);
        }
        assert!(!lines[0].contains("Recording"));
        assert!(lines[1].contains("Clips (2) in /clips"));
        // The folder separator is the one of the OS.
        assert!(lines[2].starts_with("> CS2"), "{}", lines[2]);
        assert!(lines[2].contains("2027-01-1") && lines[2].ends_with("48.2 MB"));
        assert!(lines[3].starts_with("  b.mp4"));
        assert!(lines.iter().any(|l| l.trim_end() == "Saved: b.mp4"));
        let keys = lines[20..].concat();
        for key in ["s save clip", "1 last 15 s", "p pause", "q quit"] {
            assert!(keys.contains(key), "{keys}");
        }
        assert!(!keys.contains("d start"));
    }

    #[test]
    fn without_a_recorder_only_d_starts_it() {
        let mut app = app(Recorder::Off, &[]);
        let text = screen(&mut app, 75, 24).concat();
        assert!(text.contains("Recorder not running") && text.contains("d start the recorder"));
        assert!(text.contains("No clips yet") && !text.contains("save clip"));
        assert_eq!(press(&mut app, KeyCode::Char('s')), None);
        assert!(app.note_is_error && app.note.contains("Press d"));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(press(&mut app, KeyCode::Char('d')), Some(Action::Start));
        assert_eq!(press(&mut app, KeyCode::Char('d')), None, "a held key");
        assert!(app.set_recorder(Recorder::On(status(), None)));
        assert_eq!(app.note, "The recorder runs");
    }

    #[test]
    fn a_recording_shows_its_time_and_a_hint_its_text() {
        let mut s = status();
        s.recording = true;
        s.recording_seconds = 72;
        s.hotkey_hint = Some("Save key not bound.".into());
        let mut app = app(Recorder::On(s, None), &["a.mkv"]);
        let lines = screen(&mut app, 75, 24);
        assert!(lines[0].contains("● Recording 1:12"), "{}", lines[0]);
        assert!(lines[1].starts_with("Save key not bound."));
        assert!(lines[20..].concat().contains("r stop recording"));
    }

    #[test]
    fn hostile_names_stay_in_their_line() {
        let long = format!("{}.mkv", "録画".repeat(60));
        let names = ["\u{1b}[31mred\n\u{202e}vkm.mkv", long.as_str()];
        let mut app = app(Recorder::On(status(), None), &names);
        for width in [75, 40] {
            let lines = screen(&mut app, width, 24);
            let first = lines.iter().position(|l| l.starts_with("> ")).unwrap();
            assert!(lines[first].starts_with("> [31mredvkm.mkv "));
            assert!(lines[first + 1].contains('…'));
            for line in &lines[first..first + 2] {
                assert!(line.ends_with(" 48.2 MB"), "{line}");
            }
        }
        assert_eq!(cut("録画録画", 5), "録画…");
        assert_eq!(cut("abc", 3), "abc");
    }

    #[test]
    fn small_screens_work() {
        let mut s = status();
        s.recording = true;
        s.hotkey_hint = Some("Save key not bound. ".repeat(9));
        let mut app = app(Recorder::On(s, Some(60)), &["a.mkv", "b.mkv", "c.mkv"]);
        press(&mut app, KeyCode::End);
        let lines = screen(&mut app, 40, 12);
        assert!(lines.iter().any(|l| l.starts_with("> c.mkv")), "{lines:#?}");
        assert!(lines.concat().contains("q quit"), "{lines:#?}");
        for (width, height) in [(1, 1), (3, 2), (10, 4), (200, 1)] {
            screen(&mut app, width, height);
        }
    }

    #[test]
    fn keys_move_and_ask_once() {
        let names: Vec<String> = (0..50).map(|n| format!("{n}.mkv")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut app = app(Recorder::On(status(), None), &names);
        screen(&mut app, 75, 24);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.selected, app.page);
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected, 49);
        press(&mut app, KeyCode::Up);
        let open = press(&mut app, KeyCode::Enter);
        assert_eq!(open, Some(Action::Open(clip("48.mkv").path)));
        // A new clip on top does not move the selection to another file.
        let mut more = app.clips.clone();
        more.insert(0, clip("new.mkv"));
        app.set_clips("/clips".into(), more);
        assert_eq!(app.clips[app.selected].path, clip("48.mkv").path);
        press(&mut app, KeyCode::Home);
        assert_eq!(app.selected, 0);

        let save = press(&mut app, KeyCode::Char('1'));
        assert_eq!(save, Some(Action::Send(Request::ClipLast(15))));
        assert_eq!(press(&mut app, KeyCode::Char('1')), None);
        let marker = press(&mut app, KeyCode::Char('m'));
        assert_eq!(marker, Some(Action::Send(Request::Marker)));
        app.done(&Request::ClipLast(15), Ok(Response::Error("full".into())));
        assert!(app.note_is_error && app.note == "full");
        assert!(press(&mut app, KeyCode::Char('1')).is_some());
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.key(ctrl_c), Some(Action::Quit));
    }

    #[test]
    fn no_color_uses_no_colors() {
        let mut app = app(Recorder::On(status(), None), &["a.mkv"]);
        app.color = false;
        app.filter = "a".into();
        for size in [(75, 24), (120, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let cells = terminal.backend().buffer().content();
            assert!(
                cells
                    .iter()
                    .all(|c| c.fg == Color::Reset && c.bg == Color::Reset)
            );
        }
    }

    #[test]
    fn the_big_screen_has_the_owl_and_the_details() {
        let mut s = status();
        s.recording = true;
        s.recording_seconds = 72;
        let names = ["CS2/a.mkv", "b.mkv"];
        let mut app = app(Recorder::On(s, Some(60)), &names);
        let text = screen(&mut app, 120, 30).join("\n");
        for part in [
            EYES[1].trim(),
            WORDMARK[0].trim(),
            "Recording 1:12",
            "45 of 60 s",
            "Dropped frames 3",
            "▌ a.mkv",
            "too big, x makes it fit",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        app.set_recorder(Recorder::Off);
        let text = screen(&mut app, 76, 20).join("\n");
        assert!(text.contains(EYES_CLOSED[3].trim()) && text.contains("wake it up"));
        // The art fits its columns.
        for row in EYES.iter().chain(&PUPIL).chain(&EYES_CLOSED) {
            assert_eq!(row.chars().count(), 26, "{row}");
        }
    }

    #[test]
    fn the_filter_finds_clips_and_keeps_the_selected_one() {
        let names = ["CS2/one.mkv", "Rust/two.mkv", "CS2/three.mkv"];
        let mut app = app(Recorder::On(status(), None), &names);
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char('/'));
        for c in "cs2 q".chars() {
            assert_eq!(press(&mut app, KeyCode::Char(c)), None, "q is text now");
        }
        assert!(app.shown.is_empty());
        assert!(
            screen(&mut app, 80, 24)
                .concat()
                .contains("No clip matches")
        );
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.shown, [0, 2]);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::End);
        let open = press(&mut app, KeyCode::Enter);
        assert_eq!(open, Some(Action::Open(clip("CS2/three.mkv").path)));
        // Esc clears the filter first, and quits only then.
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!((app.shown.len(), app.selected), (3, 2));
        assert_eq!(press(&mut app, KeyCode::Esc), Some(Action::Quit));
    }

    #[test]
    fn delete_asks_first_and_never_takes_another_clip() {
        let mut app = app(Recorder::Off, &["a.mkv", "b.mkv"]);
        assert_eq!(press(&mut app, KeyCode::Delete), None);
        assert_eq!(app.note, "Press Del again to delete a.mkv");
        // Another key is a no.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.note, "");
        assert_eq!(press(&mut app, KeyCode::Delete), None);
        assert_eq!(app.note, "Press Del again to delete b.mkv");
        // The list changed under the question: ask again.
        app.set_clips("/clips".into(), vec![clip("a.mkv")]);
        assert_eq!(press(&mut app, KeyCode::Delete), None);
        let held =
            KeyEvent::new_with_kind(KeyCode::Delete, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(app.key(held), None);
        assert_eq!(
            press(&mut app, KeyCode::Delete),
            Some(Action::Delete("/clips/a.mkv".into()))
        );
        // Not the file that the recorder writes.
        let s = StatusInfo {
            recording: true,
            recording_path: Some("/clips/a.mkv".into()),
            ..status()
        };
        app.set_recorder(Recorder::On(s, None));
        press(&mut app, KeyCode::Delete);
        assert_eq!(press(&mut app, KeyCode::Delete), None);
        assert_eq!(app.note, "This recording still runs");
    }

    #[test]
    fn a_clip_gets_a_new_name() {
        let mut app = app(Recorder::Off, &["a.mkv", "b.mkv"]);
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Char('n')), None);
        assert!(screen(&mut app, 100, 30).join("\n").contains("New name: b"));
        // The letters are text now, not actions.
        for c in "oss q".chars() {
            assert_eq!(press(&mut app, KeyCode::Char(c)), None);
        }
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Char('/'));
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(app.note.contains("slash"), "{}", app.note);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Action::Rename(
                "/clips/b.mkv".into(),
                "/clips/boss.mkv".into()
            ))
        );
        // The new name stays selected, wherever it is in the list.
        app.follow = Some("/clips/boss.mkv".into());
        app.set_clips("/clips".into(), vec![clip("boss.mkv"), clip("a.mkv")]);
        assert_eq!(app.selected, 0);
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!(press(&mut app, KeyCode::Esc), Some(Action::Quit));
    }

    #[test]
    fn undo_link_and_help() {
        let mut app = app(Recorder::Off, &["a.mkv", "b.mkv"]);
        press(&mut app, KeyCode::Char('z'));
        assert_eq!(app.note, "Nothing to bring back");
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Delete);
        assert_eq!(
            press(&mut app, KeyCode::Char('z')),
            Some(Action::Restore("/clips/a.mkv".into()))
        );
        // A link is public, so it asks, and another key is a no.
        assert_eq!(press(&mut app, KeyCode::Char('u')), None);
        assert!(app.note.contains("anyone with the link"), "{}", app.note);
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Char('u')), None);
        assert_eq!(
            press(&mut app, KeyCode::Char('u')),
            Some(Action::Link("/clips/b.mkv".into()))
        );
        press(&mut app, KeyCode::Char('u'));
        assert_eq!(app.note, "Another clip uploads now");
        press(&mut app, KeyCode::Char('?'));
        let text = screen(&mut app, 80, 24).join("\n");
        assert!(text.contains("bring the last deleted clip back"), "{text}");
        assert!(text.contains("the recorder goes on"), "{text}");
        assert_eq!(
            press(&mut app, KeyCode::Char('q')),
            None,
            "it closes the page"
        );
        assert!(!app.help);
    }

    #[test]
    fn a_short_game_name_leaves_room_for_the_clip_name() {
        let names = [
            "CS2/Nyxov_2026-12-24_14-05-09.mkv",
            "Nyxov_2026-12-24_14-05-10.mkv",
        ];
        let mut app = app(Recorder::Off, &names);
        let text = screen(&mut app, 112, 30).join("\n");
        assert!(text.contains("Nyxov_2026-12-24_14-05-10.mkv"), "{text}");
    }

    #[test]
    fn b_shows_the_biggest_clips_first_and_c_copies() {
        let mut app = app(Recorder::Off, &["new.mkv", "big.mkv"]);
        app.clips[1].bytes *= 2;
        press(&mut app, KeyCode::Char('b'));
        assert_eq!(app.shown, [1, 0]);
        // The selected clip stays selected.
        assert_eq!(
            press(&mut app, KeyCode::Char('c')),
            Some(Action::Copy("/clips/new.mkv".into()))
        );
        press(&mut app, KeyCode::Char('b'));
        assert_eq!(app.shown, [0, 1]);
    }

    #[test]
    fn x_shrinks_one_clip_at_a_time() {
        let mut app = app(Recorder::On(status(), None), &["a.mkv", "b.mkv"]);
        let job = press(&mut app, KeyCode::Char('x'));
        let Some(Action::Send(req)) = job else {
            panic!("{job:?}");
        };
        assert!(
            matches!(&req, Request::Shrink { input, target_mb: 20, .. } if input.ends_with("a.mkv"))
        );
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Char('x')), None);
        app.done(&req, Ok(Response::Shrunk("/clips/a 20 MB.mp4".into())));
        assert_eq!(app.note, "Ready for Discord: a 20 MB.mp4");
        assert!(press(&mut app, KeyCode::Char('x')).is_some());
    }

    #[test]
    fn a_cached_thumbnail_shows_with_length_and_game() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app(Recorder::On(status(), None), &["a.mkv", "b.mkv"]);
        app.thumbs = dir.path().into();
        app.true_color = true;
        let clip = &app.clips[0];
        let file = clips::cache_path(&app.thumbs, &clip.path, clip.bytes, clip.modified);
        // Left half red, right half blue.
        let mut encoder = png::Encoder::new(std::fs::File::create(&file).unwrap(), 32, 18);
        encoder.set_color(png::ColorType::Rgb);
        let data: Vec<u8> = (0..32 * 18)
            .flat_map(|i| {
                if i % 32 < 16 {
                    [255, 0, 0]
                } else {
                    [0, 0, 255]
                }
            })
            .collect();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&data).unwrap();
        writer.finish().unwrap();
        std::fs::write(file.with_extension("dur"), "72000000").unwrap();
        std::fs::write(file.with_extension("game"), "Deadlock").unwrap();

        let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let cells = terminal.backend().buffer().content();
        for color in [Color::Rgb(255, 0, 0), Color::Rgb(0, 0, 255)] {
            assert!(cells.iter().filter(|c| c.bg == color).count() > 50);
        }
        let text = screen(&mut app, 120, 34).join("\n");
        assert!(text.contains("Length  1:12") && text.contains("Game    Deadlock"));
        // A broken file is no picture, and the text stays.
        std::fs::write(&file, "no png").unwrap();
        app.picture = None;
        assert!(screen(&mut app, 120, 34).concat().contains("Length  1:12"));
        assert!(app.picture.is_none());
    }

    #[test]
    fn the_owl_blinks_when_a_clip_is_saved() {
        let mut app = app(Recorder::On(status(), None), &[]);
        app.done(&Request::Clip, Ok(Response::Clip("/clips/a.mkv".into())));
        assert!(
            screen(&mut app, 80, 24)
                .concat()
                .contains(EYES_CLOSED[3].trim())
        );
        app.blink = false;
        assert!(screen(&mut app, 80, 24).concat().contains(EYES[1].trim()));
    }
}
