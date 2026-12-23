//! `nyxov tui`: the state of the recorder, the clips and the main actions on
//! one terminal screen.
//!
//! The main thread only draws and waits on one channel. Threads feed it: one
//! reads the keys, one asks for the status and reads the clip folder, and
//! each action has its own, so a marker does not wait for a clip save.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use nyxov_core::clips::{self, ClipFile, format_duration, format_size};
use nyxov_core::config::{Config, config_path};
use nyxov_core::ipc::{self, IpcStream, RecordAction, Request, Response, StatusInfo};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

use super::{daemon_program, send, send_to};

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
    /// The save folder and its clips.
    Clips(PathBuf, Vec<ClipFile>),
    /// The answer to an action.
    Done(Request, Result<Response, String>),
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
    Start,
    Quit,
}

struct App {
    recorder: Recorder,
    dir: PathBuf,
    clips: Vec<ClipFile>,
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
                Msg::Done(req, answer) => {
                    app.done(&req, answer);
                    // Show the new state and the new clip at once.
                    let _ = wake.send(());
                    true
                }
                Msg::Recorder(recorder) => app.set_recorder(recorder),
                Msg::Clips(dir, clips) => {
                    app.set_clips(dir, clips);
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
                            info.active.map(|p| p.recommended.buffer_seconds)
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
                let answer = send(&req);
                let _ = tx.send(Msg::Done(req, answer));
            });
        }
        Action::Open(path) => open(&path, tx),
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

    /// Keep the selected clip, but stay on the newest one.
    fn set_clips(&mut self, dir: PathBuf, clips: Vec<ClipFile>) {
        let old = (self.selected > 0)
            .then(|| self.clips.get(self.selected))
            .flatten();
        let same = old.and_then(|old| clips.iter().position(|c| c.path == old.path));
        self.selected = same
            .unwrap_or(self.selected)
            .min(clips.len().saturating_sub(1));
        self.dir = dir;
        self.clips = clips;
    }

    fn done(&mut self, req: &Request, answer: Result<Response, String>) {
        self.pending.retain(|p| p != req);
        match answer {
            Ok(Response::Clip(path)) => self.say(format!("Saved: {}", file_name(&path)), false),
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
        let last = self.clips.len().saturating_sub(1);
        let request = match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Some(Action::Quit),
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
                let clip = self.clips.get(self.selected)?;
                return Some(Action::Open(clip.path.clone()));
            }
            KeyCode::Char('o') => {
                let clip = self.clips.get(self.selected);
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

    fn header(&self) -> Vec<Vec<Span<'static>>> {
        let (state, color) = match &self.recorder {
            Recorder::Connecting => ("Connecting", Color::Yellow),
            Recorder::Off => ("Recorder not running", Color::Red),
            Recorder::Failed(_) => ("Recorder error", Color::Red),
            Recorder::On(s, _) if s.halted => ("Halted", Color::Red),
            Recorder::On(s, _) if s.paused => ("Paused", Color::Yellow),
            Recorder::On(s, _) if s.buffering => ("Replay on", Color::Green),
            Recorder::On(..) => ("Waiting", Color::Yellow),
        };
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
            // As a clip save: the kept buffer counts while the live one is empty.
            let held = match s.buffer_seconds {
                0 => s.retained_seconds,
                n => n,
            };
            items.push(vec![Span::raw(match length {
                Some(length) => format!("Buffer {held} of {length} s"),
                None => format!("Buffer {held} s"),
            })]);
            items.push(vec![Span::raw(format!("Dropped frames {}", s.drops))]);
        }
        items
    }

    /// The keys that do something now.
    fn footer(&self) -> Vec<Vec<Span<'static>>> {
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
        keys.extend([
            ("Enter", "open"),
            ("o", "folder"),
            ("Up/Down", "move"),
            ("q", "quit"),
        ]);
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
        let area = frame.area();
        let width = usize::from(area.width);
        let mut header = flow(self.header(), width);
        let footer = flow(self.footer(), width);
        let hint = match &self.recorder {
            Recorder::On(s, _) => s.hotkey_hint.as_deref().unwrap_or_default(),
            Recorder::Failed(e) => e,
            _ => "",
        };
        // Two lines, a small screen has no more.
        let hint = cut(hint, 2 * width);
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

        let title = format!("Clips ({}) in {}", self.clips.len(), self.dir.display());
        let block = Block::new().borders(Borders::TOP).title(cut(&title, width));
        let rows = block.inner(list);
        frame.render_widget(block, list);
        self.page = usize::from(rows.height).max(1);
        // Scroll only as far as the selection needs.
        self.top = self
            .top
            .min(self.clips.len().saturating_sub(self.page))
            .clamp((self.selected + 1).saturating_sub(self.page), self.selected);
        let shown = self.clips.iter().enumerate().skip(self.top).take(self.page);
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

        let color = if self.note_is_error {
            Color::Red
        } else {
            Color::Green
        };
        frame.render_widget(
            Paragraph::new(cut(&self.note, width)).style(self.fg(color)),
            note,
        );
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
        let lines = screen(&mut app, 80, 24);
        for part in ["Replay on", "Buffer 45 of 120 s", "Dropped frames 3"] {
            assert!(lines[0].contains(part), "{}", lines[0]);
        }
        assert!(!lines[0].contains("Recording"));
        assert!(lines[1].contains("Clips (2) in /clips"));
        // The folder separator is the one of the OS.
        assert!(lines[2].starts_with("> CS2"), "{}", lines[2]);
        assert!(lines[2].contains("2027-01-1") && lines[2].ends_with("48.2 MB"));
        assert!(lines[3].starts_with("  b.mp4"));
        assert_eq!(lines[21].trim_end(), "Saved: b.mp4");
        let keys = lines[22..].concat();
        for key in ["s save clip", "1 last 15 s", "p pause", "q quit"] {
            assert!(keys.contains(key), "{keys}");
        }
        assert!(!keys.contains("d start"));
    }

    #[test]
    fn without_a_recorder_only_d_starts_it() {
        let mut app = app(Recorder::Off, &[]);
        let text = screen(&mut app, 80, 24).concat();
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
        let lines = screen(&mut app, 80, 24);
        assert!(lines[0].contains("● Recording 1:12"), "{}", lines[0]);
        assert!(lines[1].starts_with("Save key not bound."));
        assert!(lines[22..].concat().contains("r stop recording"));
    }

    #[test]
    fn hostile_names_stay_in_their_line() {
        let long = format!("{}.mkv", "録画".repeat(60));
        let names = ["\u{1b}[31mred\n\u{202e}vkm.mkv", long.as_str()];
        let mut app = app(Recorder::On(status(), None), &names);
        for width in [80, 40] {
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
        screen(&mut app, 80, 24);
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
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let cells = terminal.backend().buffer().content();
        assert!(
            cells
                .iter()
                .all(|c| c.fg == Color::Reset && c.bg == Color::Reset)
        );
    }
}
