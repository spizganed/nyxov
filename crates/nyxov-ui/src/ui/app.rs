//! The window content: the top bar (navigation, capture pills, help and
//! window buttons) and the page (library grid, clip or settings).

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, Animation, AnimationExt, AnyElement, AppContext, BoxShadow, ClipboardItem, Context,
    Div, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement,
    ListAlignment, ListOffset, ListState, MouseButton, ObjectFit, ParentElement, Pixels, Render,
    SharedString, StatefulInteractiveElement, Styled, StyledImage, Task, Window, div, img, list,
    point, px, rems,
};
use nyxov_core::Config;
use nyxov_core::ipc::{DaemonInfo, RecordAction, Request, Response};

use super::setup::{Mode, Setup, SetupEvent, SetupOptions};
use super::stage::{Stage, StageClip, StageEvent};
use super::thumb_cache::ThumbCache;
use super::widgets::{
    ClipAction, Eased, Segment, Toast, clip_menu, command_box, dot, enter, error_line,
    favorite_icon, key_hint, message, modal, note, segmented, sort_menu,
};
use super::*;
use crate::assets::{ARROW_UP_DOWN, Lucide, NYXOV_MARK, TRASH};
use crate::autostart;
use crate::daemon::{self, DaemonState, FooterAction, Tone};
use crate::files;
use crate::i18n::{self, Language, t, tf};
use crate::library::{
    self, Arrow, Clip, DatePreset, Filter, Format, LengthRange, LibraryFilters, ScanError,
    SizeRange, SortKey, card_detail, card_width, detail_line, format_duration, grid_columns,
    grid_rows, grid_step,
};
use crate::prefs::{CloseAction, Prefs};
use crate::setup::{Category, Step};
use crate::thumbs::{self, ClipMeta};
use crate::tokens::{
    DAEMON_START_TIMEOUT, Look, Motion, SNACK_HIDE, STATUS_POLL, ThemeName, size, space, text,
};
use crate::update::{self, Release, UpdateMode, UpdateState};
use gpui_kit::component::collapsible::Collapsible;

/// Set by the old app after an AppImage update: the new app starts the
/// daemon of its own AppImage.
const START_DAEMON_ENV: &str = "NYXOV_START_DAEMON";

/// What fills the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// The library or the clip, see `Page`.
    Main,
    /// The first-launch wizard.
    Wizard,
    Settings,
}

/// The page of `Screen::Main`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The grid of clips.
    Library,
    /// One clip: the player and the editor.
    Clip,
}

/// What is under the pointer, for the hover springs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hover {
    Card(u64),
}

/// The two top bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopBar {
    /// Logo, Clips and Settings, the capture pills, help and the window
    /// buttons.
    Full,
    /// Logo, the app name and the window buttons (the wizard).
    Minimal,
}

/// Library load state.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Library {
    Loading,
    Ready,
    /// The folder does not exist yet.
    Missing,
    Failed(String),
}

/// A clip title that the user edits.
struct Rename {
    path: PathBuf,
    /// Why the name cannot be used. Shown under the field.
    error: Option<String>,
}

pub struct NyxovApp {
    opts: AppOptions,
    prefs: Prefs,
    focus: FocusHandle,
    library: Library,
    clips: Vec<Clip>,
    /// Filtered and sorted indices into `clips`, refreshed on state changes.
    shown_cache: Vec<usize>,
    page: Page,
    /// The grid list: only the lines in view render.
    grid_list: ListState,
    /// The grid lines and card width of the last frame, and the id of the
    /// first clip of each line.
    grid_lines: Vec<Range<usize>>,
    grid_heads: Vec<u64>,
    /// The clip count and columns that `grid_lines` was built for.
    grid_key: (usize, usize),
    /// Decoded card thumbnails, capped (see `thumb_cache`).
    thumb_images: Entity<ThumbCache>,
    /// Bumps with every `shown_cache` rebuild; `grid_heads` follows it.
    shown_gen: u64,
    heads_gen: u64,
    /// Total size of the shown clips, for the toolbar.
    shown_bytes: u64,
    /// The next frame rebuilds the grid at the top, not at the clip that
    /// was first in view.
    grid_top: bool,
    /// The next frame scrolls the selected card into view.
    reveal: bool,
    card_w: f32,
    /// Columns of the grid in the last frame, for the arrow keys.
    columns: usize,
    hover: Option<Hover>,
    /// The clip whose card collapses before it leaves the list.
    leaving: Option<PathBuf>,
    /// Clips whose trash move runs now; a repeated Delete is ignored.
    deleting: HashSet<PathBuf>,
    /// Clips whose rename runs now, by their old path.
    renaming: HashSet<PathBuf>,
    /// Cards of new clips fade in. `enter_seq` tells the timer that clears
    /// the set if it is the latest.
    entering: HashSet<PathBuf>,
    enter_seq: u64,
    meta: HashMap<PathBuf, ClipMeta>,
    requested: HashSet<PathBuf>,
    /// Startup timing: first frame drawn, thumbs queued and done in this
    /// run, and how many of the first scan are on screen.
    first_frame: bool,
    thumb_counts: (usize, usize, usize),
    /// The thumbnail cache was pruned in this run.
    pruned: bool,
    /// When thumbnail results last refreshed the list.
    thumb_flush: Instant,
    selected: Option<PathBuf>,
    /// The clips of a multi-selection (Ctrl or Shift click, Ctrl+A). Empty
    /// outside a multi-selection; never holds exactly one clip.
    picked: HashSet<PathBuf>,
    /// The card of the last click: Shift+click selects from here.
    anchor: Option<PathBuf>,
    /// The dialog that asks to delete the picked clips is open.
    confirm_delete: bool,
    /// A clip that the hover Delete button asks about.
    delete_ask: Option<PathBuf>,
    /// The search field and its text. The list shows the clips whose title
    /// has the text.
    search: Entity<InputState>,
    query: String,
    filter: Filter,
    filters: LibraryFilters,
    filters_open: bool,
    date_from_input: Entity<InputState>,
    date_to_input: Entity<InputState>,
    /// Distinct game labels from clips in the library, sorted by count desc.
    /// Rebuilt when clips or game tags change (never per keystroke or frame).
    game_counts: Vec<(String, usize)>,
    /// `library::search_keys` of `clips`, rebuilt with the game counts.
    search_keys: Vec<String>,
    /// The title field of the clip that is being renamed.
    rename_input: Entity<InputState>,
    rename: Option<Rename>,
    /// A short message over the window. A delete shows Undo.
    toast: Option<Toast>,
    /// The clip that the Undo of the toast brings back from the Trash.
    toast_undo: Option<PathBuf>,
    toast_id: u64,
    stage: Entity<Stage>,
    daemon: DaemonState,
    start_at: Option<Instant>,
    /// The first daemon poll came in.
    polled: bool,
    /// True once the daemon was observed running in this session, so a clean
    /// shutdown (e.g. Quit from the tray) is never auto-respawned.
    daemon_was_running: bool,
    /// An outdated daemon (older protocol): `None` untouched, `Some(true)`
    /// being replaced, `Some(false)` replaced once; no second try.
    replacing_daemon: Option<bool>,
    /// Toast when the new daemon answers.
    toast_when_up: bool,
    /// Show the Close Nyxov dialog.
    close_dialog: bool,
    /// "Remember my choice" in the close dialog.
    close_remember: bool,
    /// Ask before a close that stops the running job.
    job_dialog: bool,
    /// Show the Shortcuts & Help dialog.
    help_open: bool,
    /// Bypass the close dialog on intentional close/quit.
    force_close: bool,
    /// Shutdown IPC to daemon is in flight before exiting.
    quitting: bool,
    dir_stamp: Option<SystemTime>,
    scan_seq: u64,
    scan_task: Option<Task<()>>,
    /// Clips that wait for a thumbnail, and one message per clip that wakes
    /// a thumbnail task.
    thumb_queue: thumbs::Queue,
    thumbs: async_channel::Sender<()>,
    screen: Screen,
    /// The wizard or the settings page. The settings page stays alive when
    /// the user goes back to the clips, so unsaved changes stay.
    setup: Option<Entity<Setup>>,
    /// What the daemon reported on `Info`, once it runs.
    info: Option<DaemonInfo>,
    /// The newest release and what the app does with it.
    update: UpdateState,
    /// The update banner shows the release notes.
    update_open: bool,
    update_task: Option<Task<()>>,
    /// The report of the last unclean exit, until the user dismisses it.
    crash: Option<nyxov_core::crash::CrashReport>,
    _setup_events: Option<gpui_kit::Subscription>,
    _tasks: Vec<Task<()>>,
    _stage_events: gpui_kit::Subscription,
    _field_events: [gpui_kit::Subscription; 4],
    _focus_lost: gpui_kit::Subscription,
}

/// Thumbnails of the first scan that count as "on screen" in the startup log.
const VISIBLE_THUMBS: usize = 12;
/// Thumbnail results refresh the list at most this often.
const THUMB_FLUSH: Duration = Duration::from_millis(250);

impl NyxovApp {
    pub fn new(opts: AppOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        i18n::set_language(opts.prefs.language);
        let stage = cx.new(|cx| {
            let mut stage = Stage::new(
                opts.thumbs_dir.clone(),
                opts.socket.clone(),
                opts.share_hosts.clone(),
            );
            stage.init_volume(opts.prefs.volume, opts.prefs.muted, cx);
            stage
        });
        let stage_events = cx.subscribe_in(
            &stage,
            window,
            |this, _, ev: &StageEvent, window, cx| match ev {
                StageEvent::Created { .. } => this.rescan(cx),
                StageEvent::Open(path) => this.open_path(path, cx),
                StageEvent::Volume { volume, muted } => {
                    this.prefs.volume = *volume;
                    this.prefs.muted = *muted;
                    this.save_prefs();
                }
                StageEvent::TrackGain { title, percent } => {
                    this.prefs.set_track_gain(title, *percent);
                    this.save_prefs();
                    let gains = this.prefs.track_gains.clone();
                    this.stage
                        .update(cx, |s, cx| s.set_default_gains(gains, cx));
                }
                StageEvent::Clip(action) => {
                    if let Some(path) = this.target_path(cx) {
                        this.clip_action(*action, path, window, cx);
                    }
                }
                StageEvent::CancelRename => this.cancel_rename(window, cx),
                StageEvent::Message { error, text } => {
                    this.show_toast(*error, text.clone(), None, cx)
                }
                StageEvent::PrevClip => this.step_clip(false, cx),
                StageEvent::NextClip => this.step_clip(true, cx),
                StageEvent::ToggleDefaultMute(title) => {
                    let on = this.prefs.toggle_default_mute(title);
                    this.save_prefs();
                    let tracks = this.prefs.muted_tracks.clone();
                    this.stage
                        .update(cx, |s, cx| s.set_default_muted(tracks, cx));
                    this.show_toast(
                        false,
                        if on {
                            tf("Always mute {0} on new clips", &[&title])
                        } else {
                            tf("Removed auto-mute for {0}", &[&title])
                        },
                        None,
                        cx,
                    );
                }
            },
        );
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("Search clips (Ctrl+F)")));
        let search_events = cx.subscribe_in(
            &search,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    this.query = input.read(cx).value().to_string();
                    this.refilter(cx);
                }
                InputEvent::PressEnter { .. } => this.open_first_match(window, cx),
                _ => {}
            },
        );
        let date_from_input = cx.new(|cx| InputState::new(window, cx).placeholder("YYYY-MM-DD"));
        let date_from_events = cx.subscribe_in(
            &date_from_input,
            window,
            |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let parsed = library::parse_date(&input.read(cx).value());
                    if this.filters.date_from != parsed {
                        this.filters.date_from = parsed;
                        this.refilter(cx);
                    }
                }
            },
        );
        let date_to_input = cx.new(|cx| InputState::new(window, cx).placeholder("YYYY-MM-DD"));
        let date_to_events = cx.subscribe_in(
            &date_to_input,
            window,
            |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let parsed = library::parse_date(&input.read(cx).value());
                    if this.filters.date_to != parsed {
                        this.filters.date_to = parsed;
                        this.refilter(cx);
                    }
                }
            },
        );
        let rename_input = cx.new(|cx| InputState::new(window, cx));
        let rename_events = cx.subscribe_in(
            &rename_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if let Some(r) = this.rename.as_mut()
                        && r.error.take().is_some()
                    {
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.commit_rename(matches!(ev, InputEvent::Blur), window, cx)
                }
                _ => {}
            },
        );
        let (thumbs, thumb_rx) = async_channel::unbounded::<()>();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let close_entity = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            close_entity
                .update(cx, |this, cx| this.on_close_requested(cx))
                .unwrap_or(true)
        });
        // A focused control can leave the tree: a popover closes when its
        // job starts, a page closes. Keys then reach no view, so the
        // shortcuts stop. Give the focus back to the current screen.
        let focus_lost = cx.on_focus_lost(window, |this, window, cx| match this.screen {
            Screen::Main => window.focus(&this.focus, cx),
            Screen::Settings | Screen::Wizard => this.focus_setup(window, cx),
        });

        let mut tasks = Vec::new();
        // FFmpeg runs on the background executor. The results come back to
        // these tasks on the UI thread, so no other thread wakes them.
        for _ in 0..thumbs::workers() {
            let (jobs, dir) = (thumb_rx.clone(), opts.thumbs_dir.clone());
            tasks.push(cx.spawn(async move |this, cx| {
                while jobs.recv().await.is_ok() {
                    let Ok(job) = this.update(cx, |this, _| this.thumb_queue.pop()) else {
                        return;
                    };
                    let Some((clip, in_view)) = job else {
                        continue;
                    };
                    let dir = dir.clone();
                    let job = clip.clone();
                    let meta: ClipMeta = cx
                        .background_executor()
                        .spawn(async move { thumbs::make_meta(&dir, &clip) })
                        .await;
                    let alive = this.update(cx, |this, cx| {
                        let (queued, done, visible) = &mut this.thumb_counts;
                        *done += 1;
                        let all_done = *done == *queued;
                        let flush = *done <= *visible
                            || all_done
                            || this.thumb_flush.elapsed() >= THUMB_FLUSH;
                        if flush {
                            this.thumb_flush = Instant::now();
                        }
                        if *done == *visible {
                            crate::ui::startup_mark("visible thumbs done");
                        }
                        if all_done {
                            crate::ui::startup_mark("all thumbs done");
                        }
                        let is_selected = this.selected.as_deref() == Some(meta.path.as_path());
                        let has_duration = meta.duration.is_some();
                        let has_game = meta.game.is_some();
                        // Drop a result for a clip that was deleted, renamed or
                        // replaced while the job ran.
                        if library::is_listed(&this.clips, &job) {
                            this.meta.insert(meta.path.clone(), meta);
                        }
                        if flush {
                            if has_game || all_done {
                                this.refresh_game_counts();
                            }
                            if has_duration || has_game || all_done {
                                this.refresh_shown(cx);
                            }
                            this.refresh_stage_title(cx);
                            cx.notify();
                        } else if is_selected || in_view {
                            this.refresh_stage_title(cx);
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        return;
                    }
                }
            }));
        }
        if opts.background {
            tasks.push(cx.spawn(async move |this, cx| {
                loop {
                    let Ok((socket, save_dir)) = this.read_with(cx, |this, _| {
                        (this.opts.socket.clone(), this.opts.save_dir.clone())
                    }) else {
                        return;
                    };
                    let (state, stamp) = cx
                        .background_executor()
                        .spawn(async move {
                            let state = daemon::poll(&socket);
                            let stamp = library::dir_stamp(&save_dir);
                            (state, stamp)
                        })
                        .await;
                    if this
                        .update(cx, |this, cx| {
                            this.on_daemon(state, cx);
                            if stamp != this.dir_stamp && this.scan_task.is_none() {
                                this.rescan(cx);
                            }
                        })
                        .is_err()
                    {
                        return;
                    }
                    cx.background_executor().timer(STATUS_POLL).await;
                }
            }));
        }
        let mut app = Self {
            prefs: opts.prefs.clone(),
            focus,
            library: Library::Loading,
            clips: Vec::new(),
            shown_cache: Vec::new(),
            page: Page::Library,
            grid_list: ListState::new(0, ListAlignment::Top, px(400.)),
            grid_lines: Vec::new(),
            grid_heads: Vec::new(),
            grid_key: (0, 0),
            thumb_images: ThumbCache::new(cx),
            shown_gen: 1,
            heads_gen: 0,
            shown_bytes: 0,
            grid_top: false,
            reveal: false,
            card_w: 0.0,
            columns: 3,
            hover: None,
            leaving: None,
            deleting: HashSet::new(),
            renaming: HashSet::new(),
            entering: HashSet::new(),
            enter_seq: 0,
            meta: HashMap::new(),
            requested: HashSet::new(),
            first_frame: false,
            thumb_counts: (0, 0, 0),
            pruned: false,
            thumb_flush: Instant::now(),
            thumb_queue: thumbs::Queue::default(),
            selected: None,
            picked: HashSet::new(),
            anchor: None,
            confirm_delete: false,
            delete_ask: None,
            search,
            query: String::new(),
            filter: Filter::All,
            filters: LibraryFilters::default(),
            filters_open: false,
            date_from_input,
            date_to_input,
            game_counts: Vec::new(),
            search_keys: Vec::new(),
            rename_input,
            rename: None,
            toast: None,
            toast_undo: None,
            toast_id: 0,
            stage,
            daemon: if opts.background {
                DaemonState::Unknown
            } else {
                DaemonState::NotRunning
            },
            start_at: None,
            polled: false,
            daemon_was_running: false,
            replacing_daemon: None,
            toast_when_up: false,
            close_dialog: false,
            close_remember: false,
            job_dialog: false,
            help_open: false,
            force_close: false,
            quitting: false,
            dir_stamp: None,
            scan_seq: 0,
            scan_task: None,
            thumbs,
            screen: Screen::Main,
            setup: None,
            info: None,
            update: UpdateState::Idle,
            update_open: false,
            update_task: None,
            crash: nyxov_core::crash::last_crash(),
            _setup_events: None,
            _tasks: tasks,
            _stage_events: stage_events,
            _field_events: [
                search_events,
                rename_events,
                date_from_events,
                date_to_events,
            ],
            _focus_lost: focus_lost,
            opts,
        };
        app.rescan(cx);
        // An AppImage update stops the old daemon and asks the new app
        // to start its own one (see `restart`).
        if std::env::var_os(START_DAEMON_ENV).is_some() {
            // SAFETY: the UI starts no thread that reads the environment yet.
            unsafe { std::env::remove_var(START_DAEMON_ENV) };
            app.run_footer_action(FooterAction::StartDaemon, cx);
        }
        if app.prefs.updates != UpdateMode::Off
            && update::due(app.prefs.last_update_check, update::unix_now())
        {
            app.check_update(false, cx);
        }
        if app.opts.first_launch && app.opts.bench.is_none() {
            app.open_wizard(window, cx);
        }
        if let Some(path) = app.opts.open.clone() {
            // A relative path must match the scanned path of the same clip.
            // Strip Windows `\\?\` verbatim prefix from `canonicalize` so
            // FFmpeg `file` protocol and clip list lookups match cleanly.
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            #[cfg(windows)]
            let path = path
                .to_str()
                .and_then(|s| s.strip_prefix(r"\\?\"))
                .map(PathBuf::from)
                .unwrap_or(path);
            if let Some(bench) = app.opts.bench {
                app.stage.update(cx, |stage, _| stage.start_bench(bench));
            }
            app.open_path(&path, cx);
        }
        if app.opts.bench_library {
            app.bench_library(window, cx);
        }
        app
    }

    /// `--bench-library`: time the scan, the thumbnails, a scroll to the end
    /// and a search, print `bench-library: <phase> <value>`, then quit. The
    /// "stall" is the longest wait of a 1 ms timer on the UI thread.
    fn bench_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t0 = Instant::now();
        cx.spawn_in(window, async move |this, cx| {
            let out = |k: &str, v: String| eprintln!("bench-library: {k} {v}");
            let ms = |d: Duration| format!("{:.1}", d.as_secs_f64() * 1e3);
            let (mut scan, mut stall, mut last) = (false, Duration::ZERO, Instant::now());
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1))
                    .await;
                stall = stall.max(last.elapsed());
                last = Instant::now();
                let Ok((ready, n, (queued, done, _))) = this.read_with(cx, |t, _| {
                    (t.library != Library::Loading, t.clips.len(), t.thumb_counts)
                }) else {
                    return;
                };
                if ready && !scan {
                    scan = true;
                    out("clips", n.to_string());
                    out("scan_ms", ms(t0.elapsed()));
                }
                if ready && (n == 0 || (queued > 0 && done >= queued)) {
                    break;
                }
            }
            out("thumbs_ms", ms(t0.elapsed()));
            out("thumb_stall_ms", ms(stall));
            out("rss_after_load", rss());
            let lines = this.read_with(cx, |t, _| t.grid_lines.len()).unwrap_or(0);
            let (start, mut worst) = (Instant::now(), Duration::ZERO);
            for line in (0..lines).step_by(3) {
                let (tx, rx) = async_channel::bounded(1);
                let t = Instant::now();
                let _ = cx.update(|window, app| {
                    let _ = this.update(app, |t, cx| {
                        let to = ListOffset {
                            item_ix: line,
                            offset_in_item: px(0.),
                        };
                        t.grid_list.scroll_to(to);
                        cx.notify();
                    });
                    window.on_next_frame(move |_, _| {
                        let _ = tx.try_send(());
                    });
                });
                let _ = rx.recv().await;
                worst = worst.max(t.elapsed());
            }
            out("scroll_ms", ms(start.elapsed()));
            out("scroll_worst_frame_ms", ms(worst));
            out("rss_after_scroll", rss());
            let t = Instant::now();
            let _ = this.update(cx, |t, cx| {
                t.query = "a".into();
                t.refilter(cx);
            });
            let (tx, rx) = async_channel::bounded(1);
            let _ = cx.update(|window, _| {
                window.on_next_frame(move |_, _| {
                    let _ = tx.try_send(());
                });
            });
            let _ = rx.recv().await;
            out("filter_ms", ms(t.elapsed()));
            let _ = cx.update(|_, app| app.quit());
        })
        .detach();
    }

    pub fn clips(&self) -> &[Clip] {
        &self.clips
    }

    /// The clips of the list as the user sees them: filtered by the
    /// search and in the order of the sort.
    pub fn shown(&self) -> Vec<&Clip> {
        self.shown_cache.iter().map(|&ix| &self.clips[ix]).collect()
    }

    fn shown_ix(&self) -> &[usize] {
        &self.shown_cache
    }

    /// The game of a clip: its tag, else its game folder.
    fn game_of(&self, clip: &Clip) -> Option<String> {
        let tag = self.meta.get(&clip.path).and_then(|m| m.game.as_deref());
        library::game_label(clip, tag, &self.opts.save_dir)
    }

    /// Rebuild cached game label counts from current clips and metadata.
    fn refresh_game_counts(&mut self) {
        let save_dir = &self.opts.save_dir;
        let label = |clip: &Clip| {
            let tag = self.meta.get(&clip.path).and_then(|m| m.game.as_deref());
            library::game_label(clip, tag, save_dir)
        };
        self.game_counts = library::game_counts(&self.clips, label);
        self.search_keys = library::search_keys(&self.clips, label);
    }

    fn refresh_shown(&mut self, cx: &mut Context<Self>) {
        let search = library::Search {
            query: &self.query,
            keys: &self.search_keys,
        };
        let mut shown = library::arrange_with(
            &self.clips,
            self.prefs.sort,
            search,
            &self.filters,
            SystemTime::now(),
            |c| self.meta.get(&c.path).and_then(|m| m.duration),
            |c| self.game_of(c),
        );
        match self.filter {
            Filter::All => {}
            Filter::Starred => shown.retain(|&ix| self.prefs.is_starred(&self.clips[ix].path)),
            Filter::Edits => shown.retain(|&ix| library::is_edit(&self.clips[ix].path)),
        }
        if let Some(file) = self.recording_file() {
            shown.retain(|&ix| self.clips[ix].path != file);
        }
        self.shown_bytes = shown.iter().map(|&ix| self.clips[ix].bytes).sum();
        self.shown_gen += 1;
        self.shown_cache = shown;
        // A card the filter hides is no target for Delete or F2.
        if self.page == Page::Library && !self.is_shown(self.selected.as_deref()) {
            self.selected = None;
        }
        if !self.picked.is_empty() {
            let shown_set: HashSet<&Path> = self
                .shown_cache
                .iter()
                .map(|&ix| self.clips[ix].path.as_path())
                .collect();
            let keep: HashSet<PathBuf> = std::mem::take(&mut self.picked)
                .into_iter()
                .filter(|p| shown_set.contains(p.as_path()))
                .collect();
            self.set_picked(keep);
            if self.picked.is_empty() {
                self.confirm_delete = false;
            }
        }
        self.sync_stage_nav(cx);
    }

    /// The file that a running recording writes. The list hides it until
    /// the recording ends.
    fn recording_file(&self) -> Option<&Path> {
        match &self.daemon {
            DaemonState::Running(s) if s.recording => s.recording_path.as_deref(),
            _ => None,
        }
    }

    /// The search, a filter or the sort changed: the list starts at the
    /// top again.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        self.grid_top = true;
        self.refresh_shown(cx);
        cx.notify();
    }

    fn is_shown(&self, path: Option<&Path>) -> bool {
        path.is_some_and(|p| {
            self.shown_cache
                .iter()
                .any(|&ix| self.clips[ix].path.as_path() == p)
        })
    }

    pub fn selected(&self) -> Option<&Path> {
        self.selected.as_deref()
    }

    /// The clips of the multi-selection.
    pub fn picked(&self) -> &HashSet<PathBuf> {
        &self.picked
    }

    /// Keep `set` as the multi-selection. One clip is the plain selection.
    fn set_picked(&mut self, set: HashSet<PathBuf>) {
        if set.len() < 2 {
            self.picked.clear();
            if let Some(only) = set.into_iter().next() {
                self.selected = Some(only);
            }
        } else {
            self.picked = set;
        }
    }

    /// Ctrl+click toggles a card, Shift+click selects the cards from the
    /// last click to this one, in the order of the grid.
    fn pick_card(&mut self, path: &Path, range: bool, cx: &mut Context<Self>) {
        let mut set = if self.picked.is_empty() {
            self.selected.iter().cloned().collect()
        } else {
            std::mem::take(&mut self.picked)
        };
        if range {
            let at = |p: &Path| {
                self.shown_cache
                    .iter()
                    .position(|&ix| self.clips[ix].path == p)
            };
            let from = self.anchor.as_deref().or(self.selected.as_deref());
            if let (Some(a), Some(b)) = (from.and_then(at), at(path)) {
                set = self.shown_cache[a.min(b)..=a.max(b)]
                    .iter()
                    .map(|&ix| self.clips[ix].path.clone())
                    .collect();
            }
        } else {
            self.anchor = Some(path.to_path_buf());
            if !set.remove(path) {
                set.insert(path.to_path_buf());
            }
        }
        self.anchor.get_or_insert_with(|| path.to_path_buf());
        self.selected = Some(path.to_path_buf());
        if set.is_empty() {
            self.selected = None;
        }
        self.set_picked(set);
        cx.notify();
    }

    /// Ctrl+A in the library: select every shown clip.
    fn select_all(&mut self, cx: &mut Context<Self>) {
        let all = self
            .shown_cache
            .iter()
            .map(|&ix| self.clips[ix].path.clone())
            .collect();
        self.set_picked(all);
        cx.notify();
    }

    pub fn stage(&self) -> &Entity<Stage> {
        &self.stage
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn page(&self) -> Page {
        self.page
    }

    /// Columns of the clip grid in the last frame.
    pub fn columns(&self) -> usize {
        self.columns
    }

    /// The wizard or the settings page, while one exists.
    pub fn setup(&self) -> Option<&Entity<Setup>> {
        self.setup.as_ref()
    }

    pub fn prefs(&self) -> &Prefs {
        &self.prefs
    }

    pub fn update_state(&self) -> &UpdateState {
        &self.update
    }

    pub fn config(&self) -> &Config {
        &self.opts.config
    }

    fn setup_options(&self) -> SetupOptions {
        SetupOptions {
            config_path: self.opts.config_path.clone(),
            daemon_program: self.opts.daemon_program.clone(),
            session: self.opts.session,
            background: self.opts.background,
            install: self.opts.install.clone(),
            updates: self.prefs.updates,
            update: self.update.clone(),
            start_with_system: self.prefs.start_with_system,
            close_action: self.prefs.close_action,
            mic_device: self.prefs.mic_device.clone(),
            language: self.prefs.language,
            accent: self.prefs.accent.clone(),
            tint_icons: self.prefs.tint_icons,
            custom_titlebar: self.prefs.custom_titlebar,
            shortcuts: self.prefs.shortcuts.clone(),
            hidden_notices: self.prefs.hidden_notices.clone(),
        }
    }

    fn new_setup(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let opts = self.setup_options();
        let config = self.opts.config.clone();
        let look = self.prefs.theme;
        let info = self.info.clone();
        let running = matches!(self.daemon, DaemonState::Running(_));
        let setup = cx.new(|cx| Setup::new(mode, config, look, opts, info, running, cx));
        self._setup_events = Some(cx.subscribe_in(
            &setup,
            window,
            |this, _, ev: &SetupEvent, window, cx| this.on_setup(ev.clone(), window, cx),
        ));
        self.setup = Some(setup);
    }

    /// Show the first-launch wizard with the current config.
    pub fn open_wizard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_setup(Mode::Wizard(Step::Welcome), window, cx);
        self.screen = Screen::Wizard;
        self.focus_setup(window, cx);
        cx.notify();
    }

    /// Show the settings page at `category`.
    pub fn open_settings(
        &mut self,
        category: Category,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screen == Screen::Wizard {
            return;
        }
        let reuse = self
            .setup
            .as_ref()
            .is_some_and(|s| matches!(s.read(cx).mode(), Mode::Settings(_)));
        if !reuse {
            self.new_setup(Mode::Settings(category), window, cx);
        } else if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_mode(Mode::Settings(category), cx));
        }
        self.screen = Screen::Settings;
        self.focus_setup(window, cx);
        cx.notify();
    }

    fn focus_setup(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(setup) = &self.setup {
            let handle = gpui_kit::Focusable::focus_handle(setup.read(cx), cx);
            window.focus(&handle, cx);
        }
    }

    fn close_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.screen = Screen::Main;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_setup(&mut self, ev: SetupEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            SetupEvent::Saved { config, finish } => {
                self.apply_config(*config, finish, cx);
                if finish {
                    if self.opts.background {
                        autostart::apply(self.prefs.start_with_system);
                    }
                    self.setup = None;
                    self._setup_events = None;
                    self.close_setup(window, cx);
                }
            }
            SetupEvent::Close => {
                // A cancelled wizard is gone; Settings stays alive.
                if self.screen == Screen::Wizard {
                    self.setup = None;
                    self._setup_events = None;
                }
                self.close_setup(window, cx)
            }
            SetupEvent::Look(theme) => self.set_look(theme, window, cx),
            SetupEvent::Scale(scale) => {
                self.prefs.ui_scale = scale;
                self.apply_look(window, cx);
            }
            SetupEvent::Language(lang) => self.set_language(lang, window, cx),
            SetupEvent::RunWizard => self.open_wizard(window, cx),
            SetupEvent::Updates(mode) => {
                self.prefs.updates = mode;
                self.save_prefs();
            }
            SetupEvent::StartWithSystem(on) => {
                self.prefs.start_with_system = on;
                self.save_prefs();
                autostart::apply(on);
            }
            SetupEvent::CloseAction(action) => {
                self.prefs.close_action = action;
                self.save_prefs();
            }
            SetupEvent::HiddenNotices(ids) => {
                self.prefs.hidden_notices = ids;
                self.save_prefs();
            }
            SetupEvent::MicDevice(device) => {
                self.prefs.mic_device = device;
                self.save_prefs();
            }
            SetupEvent::ConfigureShortcuts => {
                let socket = self.opts.socket.clone();
                cx.spawn(async move |this, cx| {
                    let reply = cx
                        .background_executor()
                        .spawn(
                            async move { daemon::request(&socket, &Request::ConfigureShortcuts) },
                        )
                        .await;
                    let _ = this.update(cx, |this, cx| match reply {
                        Ok(Response::Ok) => this.fetch_info(cx),
                        Ok(Response::Error(e)) => {
                            log::warn!("configure shortcuts: {e}");
                        }
                        Err(e) => {
                            log::warn!("configure shortcuts ipc: {e}");
                        }
                        _ => {}
                    });
                })
                .detach();
            }
            SetupEvent::CheckUpdate => self.check_update(true, cx),
            SetupEvent::InstallUpdate => self.install_update(None, cx),
            SetupEvent::Restart => self.restart(cx),
            SetupEvent::Accent(hex) => {
                self.prefs.accent = hex;
                self.apply_look(window, cx);
            }
            SetupEvent::TintIcons(on) => {
                self.prefs.tint_icons = on;
                self.apply_look(window, cx);
            }
            SetupEvent::CustomTitlebar(on) => {
                self.prefs.custom_titlebar = on;
                self.save_prefs();
                if cfg!(target_os = "linux") {
                    window.request_decorations(if on {
                        gpui_kit::WindowDecorations::Client
                    } else {
                        gpui_kit::WindowDecorations::Server
                    });
                }
                cx.notify();
            }
            SetupEvent::Shortcuts(keys) => {
                super::rebind_keys(&keys, cx);
                self.prefs.shortcuts = keys;
                self.save_prefs();
            }
            SetupEvent::ResetApp => self.reset_prefs(false, window, cx),
            SetupEvent::ResetAll => self.reset_prefs(true, window, cx),
        }
    }

    /// Settings reset `ui.toml`: App & Appearance, or (`all`) every
    /// setting. Clip data (stars, volumes) stays.
    fn reset_prefs(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let titlebar = self.prefs.custom_titlebar;
        self.prefs.reset_app();
        if all {
            self.prefs.updates = Default::default();
            self.prefs.shortcuts.clear();
            super::rebind_keys(&self.prefs.shortcuts, cx);
        }
        if self.opts.background {
            autostart::apply(self.prefs.start_with_system);
        }
        if titlebar != self.prefs.custom_titlebar && cfg!(target_os = "linux") {
            window.request_decorations(gpui_kit::WindowDecorations::Client);
        }
        self.set_language(self.prefs.language, window, cx);
        self.apply_look(window, cx);
        if let Some(setup) = &self.setup {
            let prefs = self.prefs.clone();
            setup.update(cx, |s, cx| s.set_prefs(&prefs, cx));
        }
    }

    fn set_update(&mut self, state: UpdateState, cx: &mut Context<Self>) {
        self.update = state.clone();
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_update(state, cx));
        }
        cx.notify();
    }

    /// Ask GitHub for a newer release. An automatic check (`manual` false)
    /// stays silent when it fails. Both count for the 24 h limit.
    fn check_update(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Some(api) = self.opts.update_api.clone() else {
            return;
        };
        if matches!(
            self.update,
            UpdateState::Checking | UpdateState::Installing(_) | UpdateState::Ready(_)
        ) {
            return;
        }
        if manual {
            self.set_update(UpdateState::Checking, cx);
        }
        self.prefs.last_update_check = update::unix_now();
        self.save_prefs();
        self.update_task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { update::check(&api, update::VERSION) })
                .await;
            let _ = this.update(cx, |this, cx| this.on_checked(found, manual, cx));
        }));
    }

    fn on_checked(
        &mut self,
        found: Result<Option<Release>, String>,
        manual: bool,
        cx: &mut Context<Self>,
    ) {
        match found {
            Ok(Some(release)) => {
                // The Windows installer takes over the screen: the user starts it.
                let windows = matches!(self.opts.install, update::InstallKind::WindowsInstaller(_));
                if self.prefs.updates == UpdateMode::Auto
                    && self.opts.install.can_self_update()
                    && !windows
                {
                    self.install_update(Some(release), cx);
                } else {
                    self.set_update(UpdateState::Available(release), cx);
                }
            }
            Ok(None) => self.set_update(UpdateState::UpToDate, cx),
            Err(e) => {
                log::warn!("update check: {e}");
                let state = if manual {
                    UpdateState::Failed(e)
                } else {
                    UpdateState::Idle
                };
                self.set_update(state, cx);
            }
        }
    }

    /// Download and install `release`, or the one that the check found.
    fn install_update(&mut self, release: Option<Release>, cx: &mut Context<Self>) {
        let release = release.or_else(|| match &self.update {
            UpdateState::Available(r) => Some(r.clone()),
            _ => None,
        });
        let Some(release) = release else {
            return;
        };
        let kind = self.opts.install.clone();
        let key = self.opts.update_key.clone();
        self.set_update(UpdateState::Installing(release.clone()), cx);
        self.update_task = Some(cx.spawn(async move |this, cx| {
            let version = release.version.clone();
            let done = cx
                .background_executor()
                .spawn(async move { update::install(&kind, &release, &key) })
                .await;
            let _ = this.update(cx, |this, cx| match done {
                Ok(()) => this.set_update(UpdateState::Ready(version), cx),
                Err(e) => {
                    log::warn!("update install: {e}");
                    this.set_update(UpdateState::Failed(e), cx)
                }
            });
        }));
    }

    /// Start the new UI, ask a running daemon to restart (it then runs the
    /// new binary) and close this window.
    fn restart(&mut self, cx: &mut Context<Self>) {
        let Some(program) = self.opts.install.restart_program() else {
            return;
        };
        let socket = self.opts.socket.clone();
        let daemon_up = matches!(self.daemon, DaemonState::Running(_));
        let appimage = matches!(self.opts.install, update::InstallKind::AppImage(_));
        self.update_task = Some(cx.spawn(async move |this, cx| {
            let started = cx
                .background_executor()
                .spawn(async move {
                    let mut new_app = std::process::Command::new(&program);
                    if daemon_up && appimage {
                        // The daemon runs from the mount of the old AppImage, so a
                        // Restart runs the old version again. Stop it; the new
                        // app starts the daemon of the new AppImage.
                        if let Err(e) = daemon::request(&socket, &Request::Shutdown) {
                            log::warn!("daemon shutdown: {e}");
                        }
                        // The reply comes before the daemon exits. Wait until the
                        // socket stops answering, so the new daemon can bind it.
                        let until = Instant::now() + DAEMON_START_TIMEOUT;
                        while Instant::now() < until
                            && daemon::request(&socket, &Request::Status).is_ok()
                        {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        new_app.env(START_DAEMON_ENV, "1");
                    }
                    new_app
                        .spawn()
                        .map_err(|e| tf("Cannot start {0}: {1}", &[&program.display(), &e]))?;
                    if daemon_up
                        && !appimage
                        && let Err(e) = daemon::request(&socket, &Request::Restart)
                    {
                        log::warn!("daemon restart: {e}");
                    }
                    Ok::<(), String>(())
                })
                .await;
            let _ = this.update(cx, |this, cx| match started {
                Ok(()) => {
                    this.force_close = true;
                    cx.quit();
                }
                Err(e) => this.set_update(UpdateState::Failed(e), cx),
            });
        }));
    }

    /// Use a config that Settings or the wizard wrote. The daemon reads
    /// `config.toml` only at start, so a running daemon restarts. The
    /// wizard also starts a daemon that does not run yet.
    fn apply_config(&mut self, config: Config, finish: bool, cx: &mut Context<Self>) {
        self.opts.save_dir = config.resolved_save_dir();
        self.opts.hotkey = config.hotkey.save_clip.clone();
        // A config that failed to load says nothing about what the daemon runs.
        let restart = self.opts.config_error.is_some() || self.opts.config.restart_needed(&config);
        let live = Request::SetLive(config.live());
        self.opts.config = config;
        self.opts.config_error = None;
        self.rescan(cx);
        match &self.daemon {
            DaemonState::Running(_) => {
                if restart {
                    self.start_at = Some(Instant::now());
                    self.info = None;
                }
                let socket = self.opts.socket.clone();
                let req = if restart { Request::Restart } else { live };
                cx.background_executor()
                    .spawn(async move {
                        if let Err(e) = daemon::request(&socket, &req) {
                            log::warn!("daemon config: {e}");
                        }
                    })
                    .detach();
            }
            _ if finish && self.opts.background => {
                self.run_footer_action(FooterAction::StartDaemon, cx)
            }
            _ => {}
        }
    }

    /// Ask the daemon for its facts (GPU profile, bound key).
    fn fetch_info(&mut self, cx: &mut Context<Self>) {
        let socket = self.opts.socket.clone();
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { daemon::request(&socket, &Request::Info) })
                .await;
            if let Ok(Response::Info(info)) = reply {
                let _ = this.update(cx, |this, cx| this.set_info(Some(info), cx));
            }
        })
        .detach();
    }

    /// Set the daemon facts (the poller and tests call it).
    pub fn set_info(&mut self, info: Option<DaemonInfo>, cx: &mut Context<Self>) {
        self.info = info.clone();
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_info(info, cx));
        }
    }

    /// Set the daemon state (the poller and tests call it).
    pub fn on_daemon(&mut self, state: DaemonState, cx: &mut Context<Self>) {
        // A `--bench` run only measures: it never stops or starts a daemon.
        if matches!(state, DaemonState::Outdated(_)) && self.opts.bench.is_none() {
            match self.replacing_daemon {
                None => return self.replace_outdated_daemon(cx),
                Some(true) => return,
                Some(false) => {}
            }
        }
        if matches!(state, DaemonState::Running(_)) {
            self.daemon_was_running = true;
            if std::mem::take(&mut self.toast_when_up) {
                self.show_toast(
                    false,
                    t("Restarted the Nyxov daemon after the update"),
                    None,
                    cx,
                );
            }
        }
        // The first poll starts a daemon that is not running. If the daemon
        // was already running and cleanly exited (e.g. Quit from the tray),
        // never auto-respawn it.
        let first_poll = !std::mem::replace(&mut self.polled, true);
        if first_poll
            && !self.daemon_was_running
            && state == DaemonState::NotRunning
            && self.opts.background
            && !self.opts.first_launch
            && self.opts.bench.is_none()
        {
            self.run_footer_action(FooterAction::StartDaemon, cx);
        }
        let state = match (state, self.start_at) {
            (DaemonState::NotRunning, Some(at)) if at.elapsed() < DAEMON_START_TIMEOUT => {
                DaemonState::Starting
            }
            (DaemonState::NotRunning, Some(_)) => {
                self.start_at = None;
                DaemonState::Failed(tf(
                    "The daemon did not start. Run {0} in a terminal to see why.",
                    &[&self.opts.daemon_program.display()],
                ))
            }
            (state, _) => {
                if matches!(state, DaemonState::Running(_)) {
                    self.start_at = None;
                }
                state
            }
        };
        if self.daemon != state {
            let running = matches!(state, DaemonState::Running(_));
            let was_running = matches!(self.daemon, DaemonState::Running(_));
            self.stage
                .update(cx, |stage, cx| stage.set_daemon_running(running, cx));
            if let Some(setup) = &self.setup {
                setup.update(cx, |s, cx| s.set_daemon_running(running, cx));
            }
            if running && !was_running && self.opts.background {
                self.fetch_info(cx);
            }
            let recorded = self.recording_file().map(Path::to_path_buf);
            self.daemon = state;
            if self.recording_file() != recorded.as_deref() {
                self.refresh_shown(cx);
                // The finished file has its final size and length now.
                if recorded.is_some() {
                    self.rescan(cx);
                }
            }
            cx.notify();
        }
    }

    /// After an update the old daemon still runs with the old protocol:
    /// stop it and start this version, once. A failure shows as an error.
    fn replace_outdated_daemon(&mut self, cx: &mut Context<Self>) {
        let socket = self.opts.socket.clone();
        self.replacing_daemon = Some(true);
        self.start_at = Some(Instant::now());
        self.daemon = DaemonState::Starting;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_executor()
                .spawn(async move { nyxov_core::ipc::stop_outdated(&socket) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.replacing_daemon = Some(false);
                let failed = match stopped {
                    Ok(true) => daemon::start(&this.opts.daemon_program)
                        .map(|()| this.toast_when_up = true)
                        .err(),
                    Ok(false) => None,
                    Err(e) => Some(e),
                };
                if let Some(e) = failed {
                    this.start_at = None;
                    let msg = tf("Cannot restart the outdated daemon: {0}", &[&e]);
                    this.on_daemon(DaemonState::Failed(msg), cx);
                }
            });
        })
        .detach();
    }

    /// Read the clip folder again on the background executor. Selection
    /// survives by path.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        let dir = self.opts.save_dir.clone();
        self.scan_seq = self.scan_seq.wrapping_add(1);
        let seq = self.scan_seq;
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let (stamp, result) = cx
                .background_executor()
                .spawn(async move {
                    let stamp = library::dir_stamp(&dir);
                    let result = library::scan(&dir);
                    (stamp, result)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.scan_seq == seq {
                    this.scan_task = None;
                    // Mid-rename the open clip looks gone. The end of the
                    // rename scans again.
                    if this.renaming.is_empty() {
                        this.apply_scan(stamp, result, cx);
                    }
                }
            });
        }));
    }

    fn apply_scan(
        &mut self,
        stamp: Option<SystemTime>,
        result: Result<Vec<Clip>, ScanError>,
        cx: &mut Context<Self>,
    ) {
        self.dir_stamp = stamp;
        // A clip that is new after the first scan fades in.
        let before: Option<HashSet<PathBuf>> = (self.library == Library::Ready)
            .then(|| self.clips.iter().map(|c| c.path.clone()).collect());
        let old: HashMap<PathBuf, (u64, SystemTime)> = self
            .clips
            .iter()
            .map(|c| (c.path.clone(), (c.bytes, c.modified)))
            .collect();
        match result {
            Ok(clips) => {
                if let Some(before) = &before {
                    let fresh = clips
                        .iter()
                        .filter(|c| !before.contains(&c.path))
                        .map(|c| c.path.clone())
                        .collect();
                    self.fade_in(fresh, cx);
                }
                self.library = Library::Ready;
                self.clips = clips;
            }
            Err(ScanError::Missing(_)) => {
                self.library = Library::Missing;
                self.clips.clear();
            }
            Err(e) => {
                self.library = Library::Failed(e.to_string());
                self.clips.clear();
            }
        }
        // Drop facts of files that changed or left.
        let known: HashMap<&PathBuf, (u64, SystemTime)> = self
            .clips
            .iter()
            .map(|c| (&c.path, (c.bytes, c.modified)))
            .collect();
        let same = |p: &PathBuf| {
            known
                .get(p)
                .is_some_and(|now| old.get(p).is_none_or(|was| was == now))
        };
        self.meta.retain(|p, _| same(p));
        self.requested.retain(|p| same(p));
        // Once per run, after the first good scan: drop cache files of
        // clips that are gone. An empty list could be an unmounted folder.
        if self.library == Library::Ready && !self.clips.is_empty() && !self.pruned {
            self.pruned = true;
            let (dir, clips) = (self.opts.thumbs_dir.clone(), self.clips.clone());
            std::thread::spawn(move || {
                nyxov_core::debug::background_thread();
                thumbs::prune(&dir, &clips);
            });
        }
        self.refresh_game_counts();
        self.refresh_shown(cx);
        // The shown clips first, then the rest.
        let first_scan = self.thumb_counts.0 == 0;
        let mut shown = vec![false; self.clips.len()];
        for &ix in &self.shown_cache {
            if let Some(s) = shown.get_mut(ix) {
                *s = true;
            }
        }
        let order: Vec<usize> = self
            .shown_cache
            .iter()
            .copied()
            .filter(|&ix| ix < self.clips.len())
            .chain((0..self.clips.len()).filter(|&ix| !shown[ix]))
            .collect();
        let mut queued = 0;
        for ix in order {
            let clip = &self.clips[ix];
            if self.requested.insert(clip.path.clone()) && self.thumb_queue.push(clip.clone()) {
                let _ = self.thumbs.try_send(());
                queued += 1;
            }
        }
        crate::ui::startup_mark(&format!(
            "apply_scan ({} clips, {queued} queued)",
            self.clips.len()
        ));
        self.thumb_counts.0 += queued;
        if first_scan {
            self.thumb_counts.2 = queued.min(self.shown_cache.len()).min(VISIBLE_THUMBS);
        }
        let left = |p: &PathBuf| {
            before.as_ref().is_some_and(|b| b.contains(p))
                && !self.clips.iter().any(|c| &c.path == p)
        };
        if self.selected.as_ref().is_some_and(left) {
            self.selected = None;
        }
        // A clip opened from outside the library never was in it: it stays.
        let showing = self.stage.read(cx).clip().map(|c| c.path.clone());
        if showing.as_ref().is_some_and(left) {
            self.page = Page::Library;
            self.stage.update(cx, |stage, cx| stage.close(cx));
        }
        cx.notify();
    }

    /// Let the cards of `paths` fade in. The set clears itself when the
    /// fade ends, so a card that appears later does not fade.
    fn fade_in(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let motion = Motion::Enter.duration(cx.reduce_motion());
        if paths.is_empty() || motion.is_zero() {
            return;
        }
        self.entering.extend(paths);
        self.enter_seq += 1;
        let seq = self.enter_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion).await;
            let _ = this.update(cx, |this, _| {
                if this.enter_seq == seq {
                    this.entering.clear();
                }
            });
        })
        .detach();
    }

    fn stage_clip(&self, clip: &Clip) -> StageClip {
        let duration = self.meta.get(&clip.path).and_then(|m| m.duration);
        StageClip {
            path: clip.path.clone(),
            title: clip.title.clone().into(),
            detail: detail_line(clip, duration).into(),
            bytes: clip.bytes,
        }
    }

    fn refresh_stage_title(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Clip {
            return;
        }
        let Some(shown) = self.stage.read(cx).clip().map(|c| c.path.clone()) else {
            return;
        };
        let Some(clip) = self.clips.iter().find(|c| c.path == shown) else {
            return;
        };
        let starred = self.prefs.is_starred(&clip.path);
        let muted_tracks = self.prefs.muted_tracks.clone();
        let track_gains = self.prefs.track_gains.clone();
        let clip = self.stage_clip(clip);
        self.stage.update(cx, |stage, cx| {
            stage.set_starred(starred, cx);
            stage.set_default_muted(muted_tracks, cx);
            stage.set_default_gains(track_gains, cx);
            if stage.clip() != Some(&clip) {
                stage.open(clip, cx);
            }
        });
    }

    /// The clip an action acts on: the clip the stage shows on the Clip
    /// page, the selected card in the library.
    fn target_path(&self, cx: &App) -> Option<PathBuf> {
        if self.page == Page::Clip {
            self.stage.read(cx).clip().map(|c| c.path.clone())
        } else {
            self.selected
                .clone()
                .filter(|p| self.is_shown(Some(p.as_path())))
        }
    }

    fn stage_shows(&self, path: &Path, cx: &App) -> bool {
        self.stage.read(cx).clip().is_some_and(|c| c.path == path)
    }

    /// Open the clip in the player: the Clip page.
    fn open_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        let clip = self
            .clips
            .iter()
            .find(|c| c.path == path)
            .cloned()
            .unwrap_or_else(|| Clip {
                path: path.to_path_buf(),
                title: path
                    .file_stem()
                    .map(|s| library::title_for(&s.to_string_lossy()))
                    .unwrap_or_default(),
                bytes: std::fs::metadata(path).map_or(0, |m| m.len()),
                modified: SystemTime::now(),
            });
        // Enter must not rename the clip that was shown before.
        self.rename = None;
        self.selected = Some(clip.path.clone());
        self.anchor = self.selected.clone();
        self.picked.clear();
        let starred = self.prefs.is_starred(&clip.path);
        let muted_tracks = self.prefs.muted_tracks.clone();
        let track_gains = self.prefs.track_gains.clone();
        let stage_clip = self.stage_clip(&clip);
        self.stage.update(cx, |stage, cx| {
            stage.set_starred(starred, cx);
            stage.set_default_muted(muted_tracks, cx);
            stage.set_default_gains(track_gains, cx);
            stage.open(stage_clip, cx);
        });
        self.page = Page::Clip;
        self.sync_stage_nav(cx);
        cx.notify();
    }

    /// Update the stage's Previous / Next clip availability for the current clip.
    fn sync_stage_nav(&self, cx: &mut Context<Self>) {
        let current = self.stage.read(cx).clip().map(|c| c.path.clone());
        let (has_prev, has_next) = current
            .and_then(|path| {
                self.shown_cache
                    .iter()
                    .position(|&ix| self.clips[ix].path == path)
            })
            .map_or((false, false), |pos| {
                (pos > 0, pos + 1 < self.shown_cache.len())
            });
        self.stage
            .update(cx, |stage, cx| stage.set_nav(has_prev, has_next, cx));
    }

    /// Step to the previous (`next == false`) or next (`next == true`) clip in
    /// the current library order while on the Clip page.
    pub fn step_clip(&mut self, next: bool, cx: &mut Context<Self>) {
        if self.screen != Screen::Main || self.page != Page::Clip {
            return;
        }
        let Some(current) = self.stage.read(cx).clip().map(|c| c.path.clone()) else {
            return;
        };
        let Some(pos) = self
            .shown_cache
            .iter()
            .position(|&ix| self.clips[ix].path == current)
        else {
            return;
        };
        let target_pos = if next {
            pos.checked_add(1).filter(|&p| p < self.shown_cache.len())
        } else {
            pos.checked_sub(1)
        };
        if let Some(p) = target_pos {
            let path = self.clips[self.shown_cache[p]].path.clone();
            self.open_path(&path, cx);
        }
    }

    /// Select the card of `path` and scroll it into view.
    fn select_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.selected = Some(path.to_path_buf());
        self.anchor = self.selected.clone();
        self.picked.clear();
        self.scroll_to_selected();
        cx.notify();
    }

    /// Leave the clip: stop the player, keep the selection and the scroll
    /// position of the grid.
    fn back_to_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Library {
            return;
        }
        self.rename = None;
        self.page = Page::Library;
        self.stage.update(cx, |stage, cx| stage.close(cx));
        window.focus(&self.focus, cx);
        self.scroll_to_selected();
        cx.notify();
    }

    /// The card rows of the grid, as ranges of the shown list.
    fn card_rows(&self) -> Vec<Range<usize>> {
        grid_rows(self.shown_cache.len(), self.columns)
    }

    /// Scroll the selected card into view in the next frame, when the grid
    /// has its new lines.
    fn scroll_to_selected(&mut self) {
        self.reveal = true;
    }

    fn reveal_selected(&self) {
        let Some(sel) = &self.selected else {
            return;
        };
        let Some(at) = self
            .shown_cache
            .iter()
            .position(|&ix| &self.clips[ix].path == sel)
        else {
            return;
        };
        let line = self.grid_lines.iter().position(|r| r.contains(&at));
        if let Some(line) = line {
            self.grid_list.scroll_to_reveal_item(line);
        }
    }

    /// The first clip in view and how far its line is scrolled, unless the
    /// grid is at the top. From the lines of the last frame.
    fn grid_anchor(&self) -> Option<(u64, Pixels)> {
        let top = self.grid_list.logical_scroll_top();
        if top.item_ix == 0 && top.offset_in_item <= px(0.) {
            return None;
        }
        let at = top.item_ix;
        let line = (at..self.grid_heads.len()).find(|&l| self.grid_heads[l] != 0)?;
        let offset = if line == at {
            top.offset_in_item
        } else {
            px(0.)
        };
        Some((self.grid_heads[line], offset))
    }

    /// Scroll the new lines so that the clip `id` is first in view again.
    fn restore_anchor(&self, (id, offset): (u64, Pixels)) {
        let Some(at) = self
            .shown_cache
            .iter()
            .position(|&ix| self.clips[ix].id() == id)
        else {
            return;
        };
        let Some(line) = self.grid_lines.iter().position(|r| r.contains(&at)) else {
            return;
        };
        self.grid_list.scroll_to(ListOffset {
            item_ix: line,
            offset_in_item: offset,
        });
    }

    /// An arrow key in the grid moves the selection.
    fn select_step(&mut self, step: Arrow, cx: &mut Context<Self>) {
        let count = self.shown_cache.len();
        if count == 0 {
            return;
        }
        let current = self.selected.as_ref().and_then(|sel| {
            self.shown_cache
                .iter()
                .position(|&ix| &self.clips[ix].path == sel)
        });
        let next = match (current, step) {
            (None, Arrow::Right | Arrow::Down) => 0,
            (None, _) => count - 1,
            (Some(at), step) => grid_step(&self.card_rows(), at, step),
        };
        let path = self.clips[self.shown_cache[next]].path.clone();
        self.select_path(&path, cx);
    }

    /// Enter in the grid: open the selected clip.
    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.selected.clone() {
            self.open_path(&path, cx);
        }
    }

    fn set_hover(&mut self, item: Hover, on: bool, cx: &mut Context<Self>) {
        let next = match (on, self.hover) {
            (true, _) => Some(item),
            (false, Some(now)) if now == item => None,
            (false, _) => return,
        };
        if self.hover != next {
            self.hover = next;
            cx.notify();
        }
    }

    /// Enter in the search field: select the first match and go back to
    /// the grid, so the arrow keys work.
    fn open_first_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(&ix) = self.shown_cache.first() {
            let path = self.clips[ix].path.clone();
            self.select_path(&path, cx);
        }
        window.focus(&self.focus, cx);
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Main {
            return;
        }
        self.back_to_library(window, cx);
        let handle = gpui_kit::Focusable::focus_handle(self.search.read(cx), cx);
        window.focus(&handle, cx);
    }

    /// Escape in the search field: clear it and go back to the list.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.query.clear();
        self.refilter(cx);
        window.focus(&self.focus, cx);
    }

    fn open_clip_folder(&mut self, cx: &mut Context<Self>) {
        let dir = self.opts.save_dir.clone();
        let task = cx
            .background_executor()
            .spawn(async move { files::open_folder(&dir) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                let _ = this.update(cx, |this, cx| this.show_toast(true, e, None, cx));
            }
        })
        .detach();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.refilter(cx);
    }

    fn toggle_game_filter(&mut self, game: String, cx: &mut Context<Self>) {
        if !self.filters.games.remove(&game) {
            self.filters.games.insert(game);
        }
        self.refilter(cx);
    }

    fn clear_game_filters(&mut self, cx: &mut Context<Self>) {
        if !self.filters.games.is_empty() {
            self.filters.games.clear();
            self.refilter(cx);
        }
    }

    fn clear_advanced_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filters.clear_advanced();
        self.date_from_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.date_to_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.refilter(cx);
    }

    fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Filter::All;
        self.filters.clear_all();
        self.date_from_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.date_to_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.clear_search(window, cx);
    }

    pub fn set_sort(&mut self, sort: SortKey, cx: &mut Context<Self>) {
        self.prefs.sort = sort;
        self.refilter(cx);
        self.save_prefs();
    }

    /// Make the title of `path` a text field with the file stem.
    fn start_rename(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Main
            || self.renaming.contains(&path)
            || self.stage.read(cx).job_source() == Some(path.as_path())
        {
            return;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.rename = Some(Rename { path, error: None });
        self.scroll_to_selected();
        self.rename_input.update(cx, |s, cx| {
            s.set_value(stem, window, cx);
            s.select_all(window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// A clip action from the menu, the title bar or a key.
    fn clip_action(
        &mut self,
        action: ClipAction,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ClipAction::ToggleStar => {
                let starred = self.prefs.toggle_star(&path);
                self.save_prefs();
                if self.stage.read(cx).clip().map(|c| &c.path) == Some(&path) {
                    self.stage.update(cx, |s, cx| s.star_toggled(starred, cx));
                }
                self.refresh_shown(cx);
                self.show_toast(
                    false,
                    if starred {
                        t("Added to favorites")
                    } else {
                        t("Removed from favorites")
                    },
                    None,
                    cx,
                );
                cx.notify();
            }
            ClipAction::CopyFile => {
                let task = cx
                    .background_executor()
                    .spawn(async move { files::copy_file_to_clipboard(&path) });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| match result {
                        Ok(()) => this.show_toast(false, t("Copied clip to clipboard"), None, cx),
                        Err(e) => this.show_toast(true, e, None, cx),
                    });
                })
                .detach();
            }
            ClipAction::Rename => self.start_rename(path, window, cx),
            ClipAction::ShowInFileManager => {
                let task = cx
                    .background_executor()
                    .spawn(async move { files::show_in_file_manager(&path) });
                cx.spawn(async move |this, cx| {
                    if let Err(e) = task.await {
                        let _ = this.update(cx, |this, cx| this.show_toast(true, e, None, cx));
                    }
                })
                .detach();
            }
            ClipAction::Delete => self.delete_clip(path, cx),
        }
    }

    /// Show a message over the window. A success hides after `SNACK_HIDE`;
    /// an error stays until closed.
    fn show_toast(
        &mut self,
        error: bool,
        text: impl Into<SharedString>,
        undo: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.toast_id += 1;
        let id = self.toast_id;
        self.toast = Some(Toast::new(id, error, text));
        self.toast_undo = undo;
        if !error {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SNACK_HIDE).await;
                let _ = this.update(cx, |this, cx| {
                    if this.toast.as_ref().is_some_and(|t| t.id == id) {
                        this.hide_toast(cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Fade the toast out (Panel role), then drop it. The timer keeps a
    /// newer toast.
    fn hide_toast(&mut self, cx: &mut Context<Self>) {
        let Some(toast) = self.toast.as_mut().filter(|t| !t.leaving) else {
            return;
        };
        let motion = Motion::Panel.duration(cx.reduce_motion());
        if motion.is_zero() {
            self.toast = None;
            cx.notify();
            return;
        }
        toast.leaving = true;
        let id = toast.id;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion).await;
            let _ = this.update(cx, |this, cx| {
                if this.toast.as_ref().is_some_and(|t| t.id == id) {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Move the clip to the Trash. The next clip (or the one before it)
    /// becomes the selection, and opens when the Clip page is open. A toast
    /// offers Undo.
    fn delete_clip(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.screen != Screen::Main
            || self.leaving.as_ref() == Some(&path)
            || self.deleting.contains(&path)
            || self.renaming.contains(&path)
        {
            return;
        }
        if self.stage.read(cx).job_source() == Some(path.as_path()) {
            self.show_toast(
                true,
                t("Wait for the current job to finish before deleting this clip."),
                None,
                cx,
            );
            return;
        }
        let Some(clip) = self.clips.iter().find(|c| c.path == path).cloned() else {
            return;
        };
        let shown = self.shown_ix();
        let here = shown.iter().position(|&ix| self.clips[ix].path == path);
        let neighbor = here.and_then(|at| {
            shown
                .get(at + 1)
                .or_else(|| at.checked_sub(1).and_then(|before| shown.get(before)))
                .map(|&ix| self.clips[ix].path.clone())
        });
        // Windows cannot move a file the player still holds open.
        if cfg!(windows) && self.stage_shows(&path, cx) {
            self.stage.update(cx, |s, cx| s.release_file(cx));
        }
        self.deleting.insert(path.clone());
        let thumbs_dir = self.opts.thumbs_dir.clone();
        let task = cx
            .background_executor()
            .spawn(async move { files::trash_clip(&clip, &thumbs_dir) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.deleting.remove(&path);
                match result {
                    Ok(()) => this.collapse_then_delete(path, neighbor, cx),
                    Err(e) => {
                        if this.stage_shows(&path, cx) {
                            this.stage.update(cx, |s, cx| s.reopen(cx));
                        }
                        this.show_toast(true, e, None, cx)
                    }
                }
            });
        })
        .detach();
    }

    /// The file is in the Trash. A card in view collapses first (Panel
    /// role), then the clip leaves the list.
    fn collapse_then_delete(
        &mut self,
        path: PathBuf,
        neighbor: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let motion = Motion::Panel.duration(cx.reduce_motion());
        if motion.is_zero() || self.page != Page::Library {
            self.finish_delete(path, neighbor, cx);
            return;
        }
        // Select the neighbor now: a rescan during the collapse drops the
        // gone clip, and a second Delete must not hit it again.
        if self.selected.as_ref() == Some(&path) {
            self.selected = None;
            if let Some(next) = &neighbor {
                self.select_path(next, cx);
            }
        }
        self.leaving = Some(path.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion).await;
            let _ = this.update(cx, |this, cx| this.finish_delete(path, neighbor, cx));
        })
        .detach();
    }

    fn finish_delete(&mut self, path: PathBuf, neighbor: Option<PathBuf>, cx: &mut Context<Self>) {
        self.leaving = None;
        self.clips.retain(|c| c.path != path);
        self.meta.remove(&path);
        self.requested.remove(&path);
        self.refresh_game_counts();
        if self.rename.as_ref().is_some_and(|r| r.path == path) {
            self.rename = None;
        }
        // `refresh_shown` drops a selection that left the list.
        let was_selected = self.selected.as_ref() == Some(&path);
        self.refresh_shown(cx);
        if was_selected {
            self.selected = None;
            match neighbor {
                Some(next) if self.page == Page::Clip => self.open_path(&next, cx),
                Some(next) => self.select_path(&next, cx),
                None => {
                    self.page = Page::Library;
                    self.stage.update(cx, |stage, cx| stage.close(cx));
                }
            }
        }
        self.show_toast(false, t("Clip moved to Trash"), Some(path), cx);
        self.rescan(cx);
    }

    /// Bring the deleted clip back from the Trash. Its card fades in.
    fn undo_delete(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        // A second click while the toast fades out must not restore twice.
        if self.toast.as_ref().is_none_or(|t| t.leaving) {
            return;
        }
        self.hide_toast(cx);
        let original = path.clone();
        let task = cx
            .background_executor()
            .spawn(async move { files::restore_clip(&original) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.rescan(cx);
                    // On the Clip page the stage keeps its clip and `selected`
                    // stays in step with it.
                    if this.page == Page::Library {
                        this.select_path(&path, cx);
                    }
                }
                Err(e) => this.show_toast(true, e, None, cx),
            });
        })
        .detach();
    }

    fn render_toast(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toast = self.toast.as_ref()?;
        let undo = self.toast_undo.clone().map(|path| {
            Button::new("toast-undo")
                .ghost()
                .small()
                .label(t("Undo"))
                .on_click(cx.listener(move |this, _, _, cx| this.undo_delete(path.clone(), cx)))
        });
        let close = cx.listener(|this, _, _, cx| this.hide_toast(cx));
        Some(toast.render("toast", undo, close, look, cx.reduce_motion()))
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Rename the file. A bad name keeps the field open with the reason.
    /// `blur`: the user left the field. An unchanged name then just closes
    /// it.
    fn commit_rename(&mut self, blur: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.rename.as_ref().map(|r| r.path.clone()) else {
            return;
        };
        if self.stage.read(cx).job_source() == Some(path.as_path()) {
            if blur {
                self.cancel_rename(window, cx);
            } else if let Some(r) = self.rename.as_mut() {
                r.error = Some(t("Wait for the current job to finish before renaming.").into());
                cx.notify();
            }
            return;
        }
        if self.renaming.contains(&path) {
            return;
        }
        let name = self.rename_input.read(cx).value().to_string();
        let target = match library::rename_target(&path, &name) {
            Ok(target) => target,
            Err(e) => {
                if let Some(r) = self.rename.as_mut() {
                    r.error = Some(e);
                }
                cx.notify();
                return;
            }
        };
        if target == path {
            self.rename = None;
            // A blur comes from a click that already moved the focus.
            if !blur {
                window.focus(&self.focus, cx);
            }
            cx.notify();
            return;
        }
        // Windows cannot rename a file the player still holds open.
        if cfg!(windows) && self.stage_shows(&path, cx) {
            self.stage.update(cx, |s, cx| s.release_file(cx));
        }
        self.renaming.insert(path.clone());
        let (from, to) = (path.clone(), target.clone());
        let task = cx
            .background_executor()
            .spawn(async move { files::rename_noreplace(&from, &to) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.on_renamed(&path, target, result, window, cx)
            });
        })
        .detach();
    }

    /// The rename of `old` ended: close the field, or show why it failed.
    fn on_renamed(
        &mut self,
        old: &Path,
        new: PathBuf,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming.remove(old);
        let field = self.rename.as_mut().filter(|r| r.path == old);
        let now = match result {
            Ok(()) => {
                if field.is_some() {
                    self.rename = None;
                    // The user may have moved the focus since.
                    if self.rename_input.focus_handle(cx).is_focused(window) {
                        window.focus(&self.focus, cx);
                    }
                }
                self.finish_rename(old, new.clone(), cx);
                new
            }
            Err(e) => {
                match field {
                    Some(r) => r.error = Some(e),
                    None => self.show_toast(true, e, None, cx),
                }
                self.rescan(cx);
                old.to_path_buf()
            }
        };
        if self.stage_shows(&now, cx) {
            self.stage.update(cx, |s, cx| s.reopen(cx));
        }
        cx.notify();
    }

    /// The file moved from `old` to `new`. Keep its facts and its place,
    /// and open it again in the stage when it was open.
    fn finish_rename(&mut self, old: &Path, new: PathBuf, cx: &mut Context<Self>) {
        if let Some(mut meta) = self.meta.remove(old) {
            meta.path = new.clone();
            self.meta.insert(new.clone(), meta);
            self.requested.remove(old);
            self.requested.insert(new.clone());
        }
        let title = new
            .file_stem()
            .map(|s| library::title_for(&s.to_string_lossy()))
            .unwrap_or_default();
        if let Some(clip) = self.clips.iter_mut().find(|c| c.path == old) {
            clip.path = new.clone();
            clip.title = title.clone();
        }
        self.prefs.rename_star(old, &new);
        self.save_prefs();
        if self.selected.as_deref() == Some(old) {
            self.selected = Some(new.clone());
        }
        self.refresh_game_counts();
        self.refresh_shown(cx);
        self.rescan(cx);
        // A clip opened from outside the library is not in `clips`.
        let open = self.stage.read(cx).clip().filter(|c| c.path == old);
        if let Some(mut clip) = open.cloned() {
            clip.path = new;
            clip.title = title.into();
            self.stage.update(cx, |s, cx| s.set_path(clip, cx));
        }
    }

    fn set_look(&mut self, theme: ThemeName, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.theme = theme;
        self.apply_look(window, cx);
    }

    /// Install the look of the prefs (theme, size, accent, icon tint) and
    /// save `ui.toml`. The tray reads the accent from the file.
    pub fn apply_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = &self.prefs;
        Look::new(p.theme, p.ui_scale, p.accent_rgb(), p.tint_icons).apply(Some(window), cx);
        self.save_prefs();
        cx.notify();
        self.stage.update(cx, |_, cx| cx.notify());
        let theme = self.prefs.theme;
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_look(theme, cx));
        }
    }

    fn set_language(&mut self, language: Language, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.language = language;
        i18n::set_language(language);
        self.save_prefs();
        self.search.update(cx, |s, cx| {
            s.set_placeholder(t("Search clips (Ctrl+F)"), window, cx);
        });
        cx.notify();
        self.stage.update(cx, |_, cx| cx.notify());
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_language(language, window, cx));
        }
    }

    fn save_prefs(&self) {
        if let Some(path) = &self.opts.prefs_path
            && let Err(e) = self.prefs.save(path)
        {
            log::warn!("cannot save {}: {e}", path.display());
        }
    }

    fn mute(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.on_stage(cx, |s, cx| s.toggle_mute(ix, cx));
    }

    fn run_footer_action(&mut self, action: FooterAction, cx: &mut Context<Self>) {
        match action {
            FooterAction::StartDaemon => match daemon::start(&self.opts.daemon_program) {
                Ok(()) => {
                    self.start_at = Some(Instant::now());
                    self.daemon = DaemonState::Starting;
                }
                Err(e) => {
                    self.daemon = DaemonState::Failed(tf(
                        "{0}. Install nyxov-daemon or start it from a terminal.",
                        &[&e],
                    ));
                }
            },
            FooterAction::Pause => {
                self.send_daemon(Request::Pause, t("Cannot stop recording: {0}"), cx)
            }
            FooterAction::Resume => {
                self.send_daemon(Request::Resume, t("Cannot start recording: {0}"), cx)
            }
        }
        cx.notify();
    }

    /// Send `req` to the daemon, then show its new state. `error` is
    /// translated already and has the reason as `{0}`; `tf` only fills it.
    fn send_daemon(&mut self, req: Request, error: &'static str, cx: &mut Context<Self>) {
        let socket = self.opts.socket.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { daemon::request(&socket, &req).map(|_| daemon::poll(&socket)) })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(state) => this.on_daemon(state, cx),
                Err(e) => this.on_daemon(DaemonState::Failed(tf(error, &[&e])), cx),
            });
        })
        .detach();
    }

    /// Start or stop a full recording.
    fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        if matches!(self.daemon, DaemonState::Running(_)) {
            let req = Request::Record(RecordAction::Toggle);
            self.send_daemon(req, t("Cannot start or stop the recording: {0}"), cx);
        }
    }

    /// The toolbar of the library: search, filter, sort and the count with
    /// the total size of the shown clips.
    fn render_library_toolbar(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.shown_bytes;
        let entity = cx.entity();
        let current = self.prefs.sort;
        let sort = Button::new("sort")
            .outline()
            .icon(Icon::empty().path(ARROW_UP_DOWN))
            .label(current.label())
            .text_color(look.c(|p| p.text_muted))
            .tooltip(tf("Sort by {0}", &[&current.label()]))
            .dropdown_menu_with_anchor(Anchor::BottomRight, {
                let entity = entity.clone();
                move |menu, _, _| {
                    let entity = entity.clone();
                    sort_menu(menu, current, move |key, _, cx| {
                        entity.update(cx, |this, cx| this.set_sort(key, cx))
                    })
                }
            });
        let filters = [Filter::All, Filter::Starred, Filter::Edits];
        let segments = vec![
            Segment::new(t("All"), t("Show all clips")),
            Segment::new(t("Starred"), t("Show favorite clips only")),
            Segment::new(t("Edits"), t("Show saved edits only")),
        ];
        let adv_count = self.filters.advanced_count();
        let filters_label = if adv_count > 0 {
            tf("Filters ({0})", &[&adv_count])
        } else {
            t("Filters").to_string()
        };
        let filters_btn = Button::new("filters-toggle")
            .outline()
            .label(filters_label)
            .icon(IconName::ChevronDown)
            .text_color(if adv_count > 0 || self.filters_open {
                look.c(|p| p.text)
            } else {
                look.c(|p| p.text_muted)
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.filters_open = !this.filters_open;
                cx.notify();
            }));
        let has_any_filter = !self.filters.is_empty();
        h_flex()
            .id("library-header")
            .flex_shrink_0()
            .h(size::BAR)
            .px(space::XL)
            .gap(space::MD)
            .child(
                div()
                    .w(size::SEARCH_W)
                    .on_action(
                        cx.listener(|this, _: &Escape, window, cx| this.clear_search(window, cx)),
                    )
                    .child(Input::new(&self.search).id("search-input")),
            )
            .child(segmented(
                "filter",
                segments,
                filters.iter().position(|&f| f == self.filter),
                rems(4.5),
                look,
                move |ix, _, cx| entity.update(cx, |this, cx| this.set_filter(filters[ix], cx)),
            ))
            .child(div().flex_1())
            .when(has_any_filter, |el| {
                el.child(
                    Button::new("filters-clear-bar")
                        .ghost()
                        .label(t("Clear"))
                        .text_color(look.c(|p| p.text_muted))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.clear_all_filters(window, cx)),
                        ),
                )
            })
            .child(filters_btn)
            .child(sort)
            .child(
                div()
                    .id("clip-count")
                    .font_features(crate::fonts::tnum())
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child({
                        let args: [&dyn std::fmt::Display; 2] =
                            [&self.shown_cache.len(), &library::format_size(total)];
                        if self.shown_cache.len() == 1 {
                            tf("{0} clip \u{b7} {1}", &args)
                        } else {
                            tf("{0} clips \u{b7} {1}", &args)
                        }
                    })
                    .test_support(),
            )
            .test_support()
    }

    /// Game/app filter row built strictly from clip labels in the library.
    /// Shows chips (up to 8) or a compact multi-select dropdown when many.
    fn render_game_chips(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.game_counts.is_empty() {
            return None;
        }
        let all_active = self.filters.games.is_empty();
        if self.game_counts.len() > 8 {
            let selected_n = self.filters.games.len();
            let label = if selected_n > 0 {
                tf("Games ({0})", &[&selected_n])
            } else {
                t("Games").to_string()
            };
            let entity = cx.entity();
            let items = self.game_counts.clone();
            let selected = self.filters.games.clone();
            let dropdown = Button::new("games-dropdown")
                .outline()
                .small()
                .label(label)
                .icon(IconName::ChevronDown)
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                    let entity = entity.clone();
                    let items = items.clone();
                    let selected = selected.clone();
                    let menu = menu.item(
                        gpui_kit::component::menu::PopupMenuItem::element({
                            let all_active = selected.is_empty();
                            move |_, cx| {
                                let look = *Look::global(cx);
                                h_flex()
                                    .gap(space::SM)
                                    .py(space::XS)
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text))
                                    .child(
                                        div()
                                            .w(size::ICON)
                                            .flex_shrink_0()
                                            .when(all_active, |el| {
                                                el.child(Icon::new(IconName::Check).small())
                                            }),
                                    )
                                    .child(t("All"))
                            }
                        })
                        .on_click({
                            let entity = entity.clone();
                            move |_, _, cx| {
                                entity.update(cx, |this, cx| this.clear_game_filters(cx))
                            }
                        }),
                    );
                    items.into_iter().fold(menu, |menu, (name, count)| {
                        let checked = selected.contains(&name);
                        let toggle_name = name.clone();
                        let entity = entity.clone();
                        menu.item(
                            gpui_kit::component::menu::PopupMenuItem::element(move |_, cx| {
                                let look = *Look::global(cx);
                                h_flex()
                                    .gap(space::SM)
                                    .py(space::XS)
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text))
                                    .child(
                                        div().w(size::ICON).flex_shrink_0().when(checked, |el| {
                                            el.child(Icon::new(IconName::Check).small())
                                        }),
                                    )
                                    .child(format!("{name} \u{b7} {count}"))
                            })
                            .on_click(move |_, _, cx| {
                                let n = toggle_name.clone();
                                entity.update(cx, |this, cx| this.toggle_game_filter(n, cx));
                            }),
                        )
                    })
                });
            return Some(
                h_flex()
                    .id("game-chips")
                    .flex_shrink_0()
                    .px(space::XL)
                    .pb(space::SM)
                    .gap(space::XS)
                    .child(dropdown)
                    .when(!all_active, |el| {
                        el.child(
                            filter_chip("game-chip-all", t("All").into(), false, look).on_click(
                                cx.listener(|this, _, _, cx| this.clear_game_filters(cx)),
                            ),
                        )
                    })
                    .test_support()
                    .into_any_element(),
            );
        }
        let mut row = h_flex()
            .id("game-chips")
            .flex_shrink_0()
            .flex_wrap()
            .px(space::XL)
            .pb(space::SM)
            .gap(space::XS)
            .child(
                filter_chip("game-chip-all", t("All").into(), all_active, look)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_game_filters(cx)))
                    .test_support(),
            );
        for (ix, (name, count)) in self.game_counts.iter().enumerate() {
            let active = self.filters.games.contains(name);
            let toggle_name = name.clone();
            row = row.child(
                filter_chip(
                    ("game-chip", ix),
                    format!("{name} \u{b7} {count}"),
                    active,
                    look,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_game_filter(toggle_name.clone(), cx);
                }))
                .test_support(),
            );
        }
        Some(row.test_support().into_any_element())
    }

    /// Collapsed advanced filters panel (Date, Length, Size, Format).
    fn render_filters_panel(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.filters_open {
            return None;
        }
        let mut date_row = h_flex()
            .gap(space::XS)
            .items_center()
            .flex_wrap()
            .child(filter_group_label(t("Date"), look));
        for (ix, &preset) in DatePreset::ALL.iter().enumerate() {
            let active = self.filters.dates.contains(&preset);
            date_row = date_row.child(
                filter_chip(("date-chip", ix), preset.label().into(), active, look).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.filters.dates.remove(&preset) {
                            this.filters.dates.insert(preset);
                        }
                        this.refilter(cx);
                    }),
                ),
            );
        }
        date_row = date_row
            .child(
                div()
                    .w(rems(7.2))
                    .child(Input::new(&self.date_from_input).id("date-from")),
            )
            .child(
                div()
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(t("To")),
            )
            .child(
                div()
                    .w(rems(7.2))
                    .child(Input::new(&self.date_to_input).id("date-to")),
            );

        let mut length_row = h_flex()
            .gap(space::XS)
            .items_center()
            .child(filter_group_label(t("Length"), look));
        for (ix, &range) in LengthRange::ALL.iter().enumerate() {
            let active = self.filters.lengths.contains(&range);
            length_row = length_row.child(
                filter_chip(("length-chip", ix), range.label().into(), active, look).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.filters.lengths.remove(&range) {
                            this.filters.lengths.insert(range);
                        }
                        this.refilter(cx);
                    }),
                ),
            );
        }

        let mut size_row = h_flex()
            .gap(space::XS)
            .items_center()
            .child(filter_group_label(t("Size"), look));
        for (ix, &range) in SizeRange::ALL.iter().enumerate() {
            let active = self.filters.sizes.contains(&range);
            size_row = size_row.child(
                filter_chip(("size-chip", ix), range.label().into(), active, look).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.filters.sizes.remove(&range) {
                            this.filters.sizes.insert(range);
                        }
                        this.refilter(cx);
                    }),
                ),
            );
        }

        let mut format_row = h_flex()
            .gap(space::XS)
            .items_center()
            .child(filter_group_label(t("Format"), look));
        for (ix, &fmt) in Format::ALL.iter().enumerate() {
            let active = self.filters.formats.contains(&fmt);
            format_row = format_row.child(
                filter_chip(("format-chip", ix), fmt.label().into(), active, look).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !this.filters.formats.remove(&fmt) {
                            this.filters.formats.insert(fmt);
                        }
                        this.refilter(cx);
                    }),
                ),
            );
        }

        let clear_disabled = self.filters.advanced_count() == 0;
        Some(
            h_flex()
                .id("filters-panel")
                .flex_shrink_0()
                .flex_wrap()
                .mx(space::XL)
                .mb(space::SM)
                .px(space::MD)
                .py(space::SM)
                .gap(space::MD)
                .bg(look.c(|p| p.panel))
                .border_1()
                .border_color(look.c(|p| p.tick))
                .rounded(size::RADIUS_LG)
                .child(date_row)
                .child(length_row)
                .child(size_row)
                .child(format_row)
                .when(!clear_disabled, |el| {
                    el.child(
                        Button::new("filters-clear")
                            .ghost()
                            .small()
                            .label(t("Clear"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_advanced_filters(window, cx);
                            })),
                    )
                })
                .test_support()
                .into_any_element(),
        )
    }

    /// The bar of a multi-selection. It floats over the bottom of the
    /// library, like the bar of unsaved changes in Settings.
    fn render_pick_bar(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let count = self.picked.len();
        if count < 2 {
            return None;
        }
        let bar = h_flex()
            .id("pick-bar")
            .w(size::DIRTY_BAR_W)
            .max_w_full()
            .py(space::SM)
            .pl(space::LG)
            .pr(space::SM)
            .gap(space::MD)
            .bg(look.c(|p| p.panel))
            .border_1()
            .border_color(look.c(|p| p.tick))
            .rounded(size::RADIUS_LG)
            .child(
                div()
                    .id("pick-count")
                    .flex_1()
                    .min_w_0()
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text))
                    .child(tf("{0} selected", &[&count]))
                    .test_support(),
            )
            .child(
                Button::new("pick-clear")
                    .ghost()
                    .label(t("Clear selection"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.picked.clear();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("pick-delete")
                    .danger()
                    .label(t("Delete"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    })),
            )
            .test_support();
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(space::LG)
                .px(space::XL)
                .flex()
                .justify_center()
                .child(bar)
                .into_any_element(),
        )
    }

    /// Ask once before the picked clips, or the clip of the hover Delete
    /// button, go to the Trash.
    fn render_delete_dialog(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let single = self.delete_ask.clone();
        if !self.confirm_delete && single.is_none() {
            return None;
        }
        let (title, body) = match &single {
            Some(path) => {
                let name = self
                    .clips
                    .iter()
                    .find(|c| &c.path == path)
                    .map_or("", |c| c.title.as_str());
                (
                    t("Delete this clip?").to_string(),
                    tf("\u{201c}{0}\u{201d} moves to the Trash.", &[&name]),
                )
            }
            None => (
                if self.picked.len() == 1 {
                    tf("Delete {0} clip?", &[&1])
                } else {
                    tf("Delete {0} clips?", &[&self.picked.len()])
                },
                t("The clips move to the Trash.").to_string(),
            ),
        };
        let footer = h_flex()
            .child(
                Button::new("delete-cancel")
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.close_delete_dialog(cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("delete-confirm")
                    .danger()
                    .label(t("Delete"))
                    .on_click(cx.listener(|this, _, _, cx| match this.delete_ask.take() {
                        Some(path) => this.delete_clip(path, cx),
                        None => this.delete_picked(cx),
                    })),
            );
        Some(modal(
            "delete-dialog",
            Some(Icon::empty().path(TRASH)),
            title,
            size::DIALOG_W,
            div()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
                .child(body),
            Some(footer),
            cx.listener(|this, _, _, cx| this.close_delete_dialog(cx)),
            look,
            cx.reduce_motion(),
        ))
    }

    fn close_delete_dialog(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        self.delete_ask = None;
        cx.notify();
    }

    /// Move the picked clips to the Trash, one by one as a single delete
    /// does. The list keeps its scroll position.
    fn delete_picked(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        let busy = self.stage.read(cx).job_source().map(Path::to_path_buf);
        let clips: Vec<Clip> = self
            .clips
            .iter()
            .filter(|c| self.picked.contains(&c.path))
            .cloned()
            .collect();
        self.picked.clear();
        let thumbs_dir = self.opts.thumbs_dir.clone();
        let task = cx.background_executor().spawn(async move {
            clips
                .into_iter()
                .map(|clip| {
                    let result = if busy.as_deref() == Some(clip.path.as_path()) {
                        Err(
                            t("Wait for the current job to finish before deleting this clip.")
                                .to_string(),
                        )
                    } else {
                        files::trash_clip(&clip, &thumbs_dir)
                    };
                    (clip.path, result)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let done = task.await;
            let _ = this.update(cx, |this, cx| {
                let mut failed = 0;
                for (path, result) in done {
                    match result {
                        Ok(()) => {
                            this.clips.retain(|c| c.path != path);
                            this.meta.remove(&path);
                            this.refresh_game_counts();
                            this.requested.remove(&path);
                            if this.rename.as_ref().is_some_and(|r| r.path == path) {
                                this.rename = None;
                            }
                        }
                        Err(e) => {
                            failed += 1;
                            log::warn!("cannot delete {}: {e}", path.display());
                        }
                    }
                }
                this.refresh_shown(cx);
                if failed > 0 {
                    this.show_toast(
                        true,
                        if failed == 1 {
                            tf("{0} clip could not be deleted", &[&failed])
                        } else {
                            tf("{0} clips could not be deleted", &[&failed])
                        },
                        None,
                        cx,
                    );
                }
                this.rescan(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The Library page: header, then the grid or a message.
    fn render_library(
        &mut self,
        look: &Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match &self.library {
            Library::Loading => div()
                .id("library-loading")
                .flex_1()
                .flex()
                .justify_center()
                .pt(space::XL)
                .child(Spinner::new().color(look.c(|p| p.text_muted)))
                .into_any_element(),
            Library::Failed(msg) => div()
                .id("library-error")
                .flex_1()
                .p(space::LG)
                .child(message(
                    t("Cannot read the clip folder"),
                    tf(
                        "{0}. Check the folder permissions or set save_dir in config.toml.",
                        &[&msg],
                    ),
                    look,
                ))
                .into_any_element(),
            Library::Missing | Library::Ready if self.clips.is_empty() => v_flex()
                .id("library-empty")
                .flex_1()
                .items_center()
                .justify_center()
                .gap(space::MD)
                .p(space::XL)
                .child(message(
                    t("No clips yet"),
                    t(
                        "Nyxov keeps the last moments in a replay buffer. Save one when \
                       something good happens.",
                    ),
                    look,
                ))
                .child(key_hint(
                    t("Press {0} in-game to capture your first clip"),
                    &self.opts.hotkey,
                    look,
                ))
                .child(
                    Button::new("open-clip-folder")
                        .outline()
                        .icon(IconName::FolderOpen)
                        .label(t("Open clip folder"))
                        .on_click(cx.listener(|this, _, _, cx| this.open_clip_folder(cx))),
                )
                .test_support()
                .into_any_element(),
            Library::Ready if self.shown_cache.is_empty() => v_flex()
                .id("library-no-match")
                .flex_1()
                .items_center()
                .justify_center()
                .gap(space::MD)
                .p(space::XL)
                .child(message(
                    t("No clips match"),
                    t("Nothing fits the search or the filter."),
                    look,
                ))
                .child(
                    Button::new("clear-filters")
                        .outline()
                        .label(t("Clear filters"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.clear_all_filters(window, cx)),
                        ),
                )
                .test_support()
                .into_any_element(),
            _ => self.render_grid(look, window, cx),
        };
        let show_controls = self.library == Library::Ready && !self.clips.is_empty();
        v_flex()
            .id("library")
            .relative()
            .size_full()
            .when(show_controls, |el| {
                el.child(self.render_library_toolbar(look, cx))
                    .children(self.render_game_chips(look, cx))
                    .children(self.render_filters_panel(look, cx))
            })
            .child(body)
            .children(self.render_pick_bar(look, cx))
            .into_any_element()
    }

    /// The grid: rows of cards in one list. Only the lines
    /// in view render; `grid_list` scrolls to a line.
    fn render_grid(
        &mut self,
        look: &Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rem = window.rem_size();
        let pad = space::XL.to_pixels(rem);
        let gap = f32::from(space::MD.to_pixels(rem));
        // The client-side frame keeps a transparent shadow margin and a
        // border on each side that is not tiled.
        let frame = match window.window_decorations() {
            gpui_kit::Decorations::Client { tiling } => {
                let side = |tiled: bool| {
                    if tiled {
                        px(0.)
                    } else {
                        window.client_inset().unwrap_or(px(20.)) + size::HAIRLINE
                    }
                };
                side(tiling.left) + side(tiling.right)
            }
            _ => px(0.),
        };
        let avail = f32::from(window.viewport_size().width - frame - pad * 2.0);
        let cols = grid_columns(avail, f32::from(size::CARD_MIN_W.to_pixels(rem)), gap);
        self.columns = cols;
        let width = card_width(avail, cols, gap).floor();
        let key = (self.shown_cache.len(), cols);
        let lines = (key != self.grid_key).then(|| grid_rows(key.0, cols));
        self.grid_key = key;
        let to_top = std::mem::take(&mut self.grid_top);
        let changed = lines.as_ref().is_some_and(|l| *l != self.grid_lines);
        if changed || to_top {
            // A new clip or another column count keeps the first clip in
            // view; a new search, filter or sort starts at the top.
            let anchor = (!to_top).then(|| self.grid_anchor()).flatten();
            self.grid_list
                .reset(lines.as_ref().map_or(self.grid_lines.len(), Vec::len));
            if let Some(lines) = lines {
                self.grid_lines = lines;
            }
            if let Some(anchor) = anchor {
                self.restore_anchor(anchor);
            }
        } else if width != self.card_w {
            self.grid_list.remeasure();
        }
        if std::mem::take(&mut self.reveal) {
            self.reveal_selected();
        }
        if changed || self.heads_gen != self.shown_gen {
            self.heads_gen = self.shown_gen;
            self.grid_heads = self
                .grid_lines
                .iter()
                .map(|r| self.clips[self.shown_cache[r.start]].id())
                .collect();
        }
        self.card_w = width;
        // The lines of this frame fill it again (`render_grid_line`).
        self.thumb_queue.clear_view();
        let look = *look;
        div()
            .id("clip-grid")
            .flex_1()
            .min_h_0()
            .child(
                list(
                    self.grid_list.clone(),
                    cx.processor(move |this, ix, window, cx| {
                        this.render_grid_line(ix, gap, &look, window, cx)
                    }),
                )
                .size_full()
                .px(pad)
                .pt(space::XXS)
                .pb(space::XL),
            )
            .test_support()
            .into_any_element()
    }

    /// Row `ix` of the grid.
    fn render_grid_line(
        &mut self,
        ix: usize,
        gap: f32,
        look: &Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(range) = self.grid_lines.get(ix) else {
            return div().into_any_element();
        };
        for &clip in &self.shown_cache[range.clone()] {
            self.thumb_queue.view(self.clips[clip].id());
        }
        let focused = self.focus.is_focused(window);
        h_flex()
            .id(("row", ix))
            .gap(px(gap))
            .pb(px(gap))
            .items_start()
            .children(
                range
                    .clone()
                    .map(|i| {
                        let clip = &self.clips[self.shown_cache[i]];
                        self.render_card(clip, self.card_w, focused, look, window, cx)
                    })
                    .collect::<Vec<_>>(),
            )
            .test_support()
            .into_any_element()
    }

    /// One card: thumbnail with the length, then title, size and date. It
    /// rises and takes an accent edge under the pointer (Press spring).
    fn render_card(
        &self,
        clip: &Clip,
        width: f32,
        focused: bool,
        look: &Look,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let look = *look;
        let id = clip.id();
        let favorited = self.prefs.is_starred(&clip.path);
        let keyed = self.selected.as_ref() == Some(&clip.path);
        let selected = if self.picked.is_empty() {
            keyed
        } else {
            self.picked.contains(&clip.path)
        };
        let hovered = self.hover == Some(Hover::Card(id));
        let renaming = self
            .rename
            .as_ref()
            .filter(|r| r.path == clip.path)
            .map(|r| r.error.clone());
        let meta = self.meta.get(&clip.path);
        let duration = meta.and_then(|m| m.duration);
        let thumb = meta.map(|m| m.thumb.clone());
        let thumb_h = (width * 9.0 / 16.0).round();
        let thumb_images = self.thumb_images.clone();
        let reduce = cx.reduce_motion();
        let fade_in = self.entering.contains(&clip.path);
        let collapse = (self.leaving.as_ref() == Some(&clip.path))
            .then(|| Motion::Panel.duration(reduce))
            .filter(|d| !d.is_zero());
        let rename_field = renaming.as_ref().map(|_| {
            div()
                .on_action(
                    cx.listener(|this, _: &Escape, window, cx| this.cancel_rename(window, cx)),
                )
                .child(Input::new(&self.rename_input).id("rename-input").small())
        });
        let (open_path, menu_path, star_path, copy_path, folder_path, delete_path) = (
            clip.path.clone(),
            clip.path.clone(),
            clip.path.clone(),
            clip.path.clone(),
            clip.path.clone(),
            clip.path.clone(),
        );
        let on_click = cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
            if this.rename.as_ref().is_some_and(|r| r.path == open_path) {
                // A click in the title field is not a card click.
                return;
            }
            this.commit_rename(true, window, cx);
            window.focus(&this.focus, cx);
            let keys = ev.modifiers();
            if keys.shift || keys.control {
                this.pick_card(&open_path, keys.shift, cx);
                return;
            }
            this.open_path(&open_path, cx);
        });
        let on_hover = cx.listener(move |this, hovered: &bool, _, cx| {
            this.set_hover(Hover::Card(id), *hovered, cx)
        });
        let app = cx.entity();
        let game = self.game_of(clip);
        let clip = clip.clone();
        // `pick` eases the selected look in and out.
        Eased::new(("card-pick", id), selected, move |pick| {
            Eased::new(("card-lift", id), hovered, move |lift| {
                // Flat: the accent edge marks the pick and the hover.
                let ring = Look::mix(look.c(|p| p.border), look.accent(), pick.max(lift));
                let mut shadow: Vec<BoxShadow> = Vec::new();
                if keyed && focused {
                    // The keyboard focus ring sits outside the selection ring.
                    shadow.push(BoxShadow {
                        color: look.c(|p| p.focus),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: size::FOCUS,
                        inset: false,
                    });
                }
                let title = match renaming {
                    Some(error) => v_flex()
                        .gap(space::XXS)
                        .children(rename_field)
                        .child(match error {
                            Some(e) => error_line("rename-error", e, &look)
                                .test_support()
                                .into_any_element(),
                            None => {
                                card_detail_line(&clip, game.as_deref(), &look).into_any_element()
                            }
                        })
                        .into_any_element(),
                    None => v_flex()
                        .gap(space::XXS)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(text::BODY)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(look.c(|p| p.text))
                                .child(clip.title.clone()),
                        )
                        .child(card_detail_line(&clip, game.as_deref(), &look))
                        .into_any_element(),
                };
                let overlay = hovered.then(|| {
                    let button = |name: &'static str, icon: Icon, tip: &'static str| {
                        Button::new((name, id))
                            .ghost()
                            .small()
                            .icon(icon)
                            .tooltip(tip)
                    };
                    let (star, copy, folder, delete) = (
                        star_path.clone(),
                        copy_path.clone(),
                        folder_path.clone(),
                        delete_path.clone(),
                    );
                    h_flex()
                        .absolute()
                        .top(space::XS)
                        .right(space::XS)
                        .gap(space::XXS)
                        .p(space::XXS)
                        .rounded(size::RADIUS)
                        .bg(look.c(|p| p.stage).opacity(0.78))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            button(
                                "card-star",
                                if favorited {
                                    IconName::StarFill.into()
                                } else {
                                    IconName::Star.into()
                                },
                                if favorited {
                                    t("Remove favorite")
                                } else {
                                    t("Favorite")
                                },
                            )
                            .on_click({
                                let app = app.clone();
                                move |_, window, cx| {
                                    let path = star.clone();
                                    app.update(cx, |this, cx| {
                                        this.clip_action(ClipAction::ToggleStar, path, window, cx)
                                    })
                                }
                            }),
                        )
                        .child(
                            button(
                                "card-copy",
                                IconName::Copy.into(),
                                t("Copy clip to clipboard"),
                            )
                            .on_click({
                                let app = app.clone();
                                move |_, window, cx| {
                                    let path = copy.clone();
                                    app.update(cx, |this, cx| {
                                        this.clip_action(ClipAction::CopyFile, path, window, cx)
                                    })
                                }
                            }),
                        )
                        .child(
                            button(
                                "card-folder",
                                IconName::FolderOpen.into(),
                                t("Show in folder"),
                            )
                            .on_click({
                                let app = app.clone();
                                move |_, window, cx| {
                                    let path = folder.clone();
                                    app.update(cx, |this, cx| {
                                        this.clip_action(
                                            ClipAction::ShowInFileManager,
                                            path,
                                            window,
                                            cx,
                                        )
                                    })
                                }
                            }),
                        )
                        .child(
                            button("card-delete", Icon::empty().path(TRASH), t("Delete")).on_click(
                                {
                                    let app = app.clone();
                                    move |_, _, cx| {
                                        let path = delete.clone();
                                        app.update(cx, |this, cx| {
                                            this.delete_ask = Some(path);
                                            cx.notify();
                                        })
                                    }
                                },
                            ),
                        )
                });
                let card = div()
                    .id(("clip", id))
                    .w(px(width))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .rounded(size::RADIUS_LG)
                    .border_1()
                    .border_color(ring)
                    .bg(Look::mix(
                        Look::mix(look.c(|p| p.panel), look.c(|p| p.lift), lift),
                        look.c(|p| p.selected),
                        pick,
                    ))
                    .shadow(shadow)
                    .cursor_pointer()
                    .child(
                        card_thumb(thumb, &thumb_images, thumb_h, duration, favorited, &look)
                            .children(overlay),
                    )
                    .child(div().px(space::SM).py(space::SM).min_w_0().child(title))
                    .on_click(on_click)
                    .on_hover(on_hover)
                    .test_support()
                    .context_menu(move |menu, _, _| {
                        let (app, path) = (app.clone(), menu_path.clone());
                        clip_menu(menu, favorited, move |action, window, cx| {
                            let path = path.clone();
                            app.update(cx, |this, cx| this.clip_action(action, path, window, cx))
                        })
                    });
                let slot = div().w(px(width)).flex_shrink_0().relative().child(card);
                if let Some(motion) = collapse {
                    slot.overflow_hidden()
                        .with_animation(
                            ("card-out", id),
                            Animation::new(motion).with_easing(Motion::ease),
                            move |el, t| el.w(px(width * (1.0 - t))).opacity(1.0 - t),
                        )
                        .into_any_element()
                } else if fade_in {
                    enter(slot, ("card-in", id), reduce)
                } else {
                    slot.into_any_element()
                }
            })
            .into_any_element()
        })
        .into_any_element()
    }

    /// The Clip page: the stage. The rename field shows in its inspector.
    fn render_clip_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let renaming = self
            .rename
            .as_ref()
            .map(|r| (self.rename_input.clone(), r.error.clone()));
        self.stage.update(cx, |s, cx| s.set_rename(renaming, cx));
        v_flex()
            .id("clip-page")
            .size_full()
            .child(div().flex_1().min_h_0().child(self.stage.clone()))
            .into_any_element()
    }

    /// The capture pills of the top bar. With the daemon up: the replay
    /// buffer `[● 28s | ⏸]` and the full recording `[● Rec]`, accent-filled
    /// with its time while it records. Else one status pill that says why
    /// nothing records, with Start when the daemon can start.
    fn render_capture_pills(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let view = self.daemon.footer();
        let full: SharedString = match &view.hint {
            Some(hint) => format!("{}. {hint}", view.text).into(),
            None => view.text.clone().into(),
        };
        let muted = look.c(|p| p.text_muted);
        let pill = |id: &'static str| {
            h_flex()
                .id(id)
                .flex_shrink_0()
                .h(size::PILL_H)
                .pl(space::SM)
                .pr(space::XXS)
                .gap(space::XS)
                .items_center()
                .rounded(size::RADIUS)
                .border_1()
                .border_color(look.c(|p| p.border))
                .bg(look.c(|p| p.canvas))
                .text_size(text::DETAIL)
                // A press on a pill must not move the window.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        let status_text = |mark: AnyElement, label: SharedString, color: gpui_kit::Hsla| {
            let full = full.clone();
            h_flex()
                .id("status-text")
                .min_w_0()
                .gap(space::XS)
                .items_center()
                .child(mark)
                .child(
                    div()
                        .max_w(size::SEARCH_W)
                        .truncate()
                        .font_features(crate::fonts::tnum())
                        .text_color(color)
                        .child(label),
                )
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                })
                .test_support()
        };
        let DaemonState::Running(status) = &self.daemon else {
            let mark = match (&self.daemon, view.tone) {
                (_, Tone::Busy) => Spinner::new().xsmall().color(muted).into_any_element(),
                // `○`: stopped, not broken.
                (DaemonState::NotRunning, _) => div()
                    .flex_shrink_0()
                    .size(size::DOT)
                    .rounded_full()
                    .border_1()
                    .border_color(muted)
                    .into_any_element(),
                _ => dot(look.c(|p| p.danger_text)).into_any_element(),
            };
            let (label, color): (SharedString, _) = match &self.daemon {
                DaemonState::NotRunning => (t("Daemon stopped").into(), muted),
                _ if view.tone == Tone::Error => {
                    (view.text.clone().into(), look.c(|p| p.danger_text))
                }
                _ => (view.text.clone().into(), muted),
            };
            let start = (view.action == Some(FooterAction::StartDaemon)).then(|| {
                Button::new("daemon-start")
                    .ghost()
                    .xsmall()
                    .label(FooterAction::StartDaemon.label())
                    .tooltip(t("Start the replay buffer daemon"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_footer_action(FooterAction::StartDaemon, cx)
                    }))
            });
            return pill("capture-status")
                .when(start.is_none(), |el| el.pr(space::SM))
                .child(status_text(mark, label, color))
                .children(start.map(|b| {
                    h_flex()
                        .gap(space::XS)
                        .child(div().text_color(muted).child("·"))
                        .child(b)
                }))
                .into_any_element();
        };
        let warn_color: gpui_kit::Hsla = gpui_kit::rgb(0xe5a00d).into();
        let (mark_color, text_color) = match view.tone {
            Tone::Live => (look.accent(), look.c(|p| p.text)),
            Tone::Warn => (warn_color, warn_color),
            _ => (muted, muted),
        };
        let toggle = match view.action {
            Some(FooterAction::Pause) => Some((
                FooterAction::Pause,
                Lucide::Pause,
                t("Stop recording the replay buffer"),
            )),
            Some(FooterAction::Resume) => Some((
                FooterAction::Resume,
                Lucide::Play,
                t("Start recording the replay buffer"),
            )),
            _ => None,
        };
        let buffer = pill("capture-buffer")
            .child(status_text(
                dot(mark_color).into_any_element(),
                self.daemon.short().into(),
                text_color,
            ))
            .child(
                div()
                    .w(size::HAIRLINE)
                    .h(space::LG)
                    .bg(look.c(|p| p.border)),
            )
            .child(match toggle {
                Some((action, icon, tip)) => Button::new("daemon-action")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(icon))
                    .tooltip(tip)
                    .accessibility_label(tip)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.run_footer_action(action, cx)),
                    ),
                None => Button::new("daemon-action")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::Pause))
                    .disabled(true),
            });
        let recording = status.recording;
        let record_tip: SharedString = match (recording, &status.recording_path) {
            (true, Some(path)) => tf("Recording to {0}. Click to stop.", &[&path.display()]).into(),
            (true, None) => t("Recording. Click to stop.").into(),
            (false, _) => t("Start a full recording").into(),
        };
        let record = Button::new("record-toggle")
            .small()
            .h(size::PILL_H)
            .map(|b| if recording { b.primary() } else { b.outline() })
            .child(if recording {
                let elapsed = format_duration(std::time::Duration::from_secs(
                    status.recording_seconds.into(),
                ));
                h_flex()
                    .id("recording-time")
                    .gap(space::XS)
                    .items_center()
                    .text_size(text::DETAIL)
                    .child(
                        Icon::new(Lucide::Square)
                            .xsmall()
                            .text_color(look.on_accent()),
                    )
                    .child(div().font_features(crate::fonts::tnum()).child(elapsed))
                    .test_support()
                    .into_any_element()
            } else {
                h_flex()
                    .gap(space::XS)
                    .items_center()
                    .text_size(text::DETAIL)
                    .child(dot(look.accent()))
                    .child(t("Rec"))
                    .into_any_element()
            })
            .tooltip(record_tip.clone())
            .accessibility_label(record_tip)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_recording(cx)));
        h_flex()
            .gap(space::SM)
            .items_center()
            .child(buffer.when(view.tone == Tone::Quiet, |el| el.opacity(0.6)))
            .child(record)
            .into_any_element()
    }

    /// One navigation tab of the top bar: active, it has the main text and
    /// a 2 px accent underline.
    #[allow(clippy::too_many_arguments)]
    fn nav_tab(
        &self,
        id: &'static str,
        label: &'static str,
        back: bool,
        active: bool,
        look: &Look,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let color = if active {
            look.c(|p| p.text)
        } else {
            look.c(|p| p.text_muted)
        };
        let hover = look.c(|p| p.text);
        h_flex()
            .id(id)
            .relative()
            .h_full()
            .px(space::SM)
            .gap(space::XS)
            .items_center()
            .cursor_pointer()
            .text_size(text::BODY)
            .text_color(color)
            .hover(move |s| s.text_color(hover))
            .when(back, |el| {
                el.child(Icon::new(Lucide::ArrowLeft).small().text_color(color))
            })
            .child(label)
            .when(active, |el| {
                el.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(size::TAB_LINE)
                        .bg(look.accent()),
                )
            })
            // A press on a tab must not move the window.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(
                cx.listener(move |this, _: &gpui_kit::ClickEvent, window, cx| {
                    on_click(this, window, cx)
                }),
            )
            .test_support()
    }

    /// The single-row top bar. On Linux with client-side decorations it
    /// moves the window and holds the window buttons; the close button
    /// follows `close_action`. Elsewhere it sits under the system title bar.
    fn render_top_bar(
        &self,
        bar: TopBar,
        look: &Look,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let full = bar == TopBar::Full;
        let main = self.screen == Screen::Main;
        let in_clip = main && self.page == Page::Clip;
        let csd = cfg!(target_os = "linux")
            && matches!(
                window.window_decorations(),
                gpui_kit::Decorations::Client { .. }
            );
        let left = h_flex()
            .id("top-bar-left")
            .h_full()
            .items_center()
            .gap(space::XS)
            .child(div().mr(space::XS).child(brand_mark(look).size(size::ICON)))
            .when(full, |el| {
                el.child(self.nav_tab(
                    "nav-clips",
                    t("Clips"),
                    in_clip,
                    main,
                    look,
                    |this, window, cx| this.show_library(window, cx),
                    cx,
                ))
                .child(self.nav_tab(
                    "nav-settings",
                    t("Settings"),
                    false,
                    self.screen == Screen::Settings,
                    look,
                    |this, window, cx| this.open_settings(Category::Capture, window, cx),
                    cx,
                ))
            });
        let center = h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .justify_center()
            .items_center()
            .gap(space::LG)
            .when(full, |el| el.child(self.render_capture_pills(look, cx)))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text_muted))
                    .child("Nyxov"),
            );
        let right = h_flex()
            .h_full()
            .items_center()
            .gap(space::XS)
            .when(full, |el| {
                el.child(
                    Button::new("help")
                        .small()
                        .map(|b| {
                            if self.help_open {
                                b.primary()
                            } else {
                                b.ghost()
                            }
                        })
                        .icon(Icon::new(Lucide::CircleQuestionMark))
                        .tooltip(t("Shortcuts & Help"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.help_open = !this.help_open;
                            cx.notify();
                        })),
                )
            })
            .when(full && csd, |el| {
                el.child(
                    div()
                        .w(size::HAIRLINE)
                        .h(space::LG)
                        .mx(space::XS)
                        .bg(look.c(|p| p.border)),
                )
            })
            .when(!csd, |el| el.pr(space::SM));
        gpui_kit::component::TitleBar::new()
            .h(size::TOP_BAR)
            .pl(space::MD)
            .bg(look.c(|p| p.panel))
            .border_color(look.c(|p| p.border))
            .text_color(look.c(|p| p.text))
            // Windows keeps the system title bar and its buttons.
            .window_controls(cfg!(target_os = "linux"))
            .on_close_window(cx.listener(|this, _: &gpui_kit::ClickEvent, window, cx| {
                if this.on_close_requested(cx) {
                    window.remove_window();
                }
            }))
            .child(left)
            .child(center)
            .child(right)
            .into_any_element()
    }

    /// The Shortcuts & Help dialog: the keys of the app and the global
    /// hotkeys of the daemon (`config.toml`).
    fn render_help(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.help_open {
            return None;
        }
        let row = |keys: &str, label: &str| {
            let caps = keys.split(' ').map(|key| match key {
                "+" | "/" => div()
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(key.to_string())
                    .into_any_element(),
                _ => super::widgets::keycap(key.to_string(), look).into_any_element(),
            });
            // Long keys widen their column and long labels wrap: nothing
            // spills out of the dialog.
            h_flex()
                .gap(space::MD)
                .child(
                    h_flex()
                        // Fits three keycaps (Ctrl + Shift + S), so every
                        // label in a column starts at the same x.
                        .min_w(size::HELP_KEYS_W)
                        .flex_shrink_0()
                        .gap(space::XXS)
                        .children(caps),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(label.to_string()),
                )
        };
        let heading = |title: &str| {
            div()
                .pb(space::XXS)
                .text_size(text::BODY)
                .font_weight(FontWeight::MEDIUM)
                .text_color(look.c(|p| p.text))
                .child(title.to_string())
        };
        let column = |title: &str, rows: &[(&str, &str)]| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(space::XS)
                .child(heading(title))
                .children(rows.iter().map(|&(keys, label)| row(keys, label)))
        };
        // In-app keys: `bind_keys` in `ui/mod.rs`. Rebindable ones show
        // the key the user set.
        let key = |id: &str| {
            SHORTCUTS
                .iter()
                .find(|s| s.id == id)
                .map_or_else(String::new, |s| {
                    crate::setup::shortcut_label(s.key_in(&self.prefs.shortcuts))
                        .replace('+', " + ")
                })
        };
        let pair = |a: &str, b: &str| format!("{} / {}", key(a), key(b));
        let (undo, redo) = (key("undo"), key("redo"));
        let (play, seek, in_out, split) = (
            key("play"),
            pair("seek-back", "seek-forward"),
            pair("set-in", "set-out"),
            key("split"),
        );
        let (save, share, format) = (key("save"), key("share"), key("format"));
        let playback = column(
            t("Playback & Trim"),
            &[
                (&play, t("Play / Pause")),
                (&seek, t("Seek 5 s")),
                (&in_out, t("Set In / Out")),
                (&split, t("Split")),
                (&undo, t("Undo")),
                (&redo, t("Redo")),
                ("F", t("Full screen")),
                ("M", t("Mute")),
                ("Alt + 1..9", t("Mute track")),
                ("[ / ]", t("Previous / next clip")),
            ],
        );
        let hk = &self.opts.config.hotkey;
        let global: Vec<(String, &str)> = [
            (&hk.save_clip, t("Save replay")),
            (&hk.toggle_buffer, t("Pause buffer")),
            (&hk.toggle_recording, t("Full recording")),
        ]
        .into_iter()
        .filter(|(key, _)| !key.trim().is_empty())
        .map(|(key, label)| (key.split('+').collect::<Vec<_>>().join(" + "), label))
        .collect();
        let global: Vec<(&str, &str)> = global.iter().map(|(k, l)| (k.as_str(), *l)).collect();
        let clips = column(
            t("Clips & Global"),
            &[
                (&save, t("Save clip")),
                (&share, t("Save & Share")),
                ("Ctrl + Shift + S", t("Shrink to Size")),
                (&format, t("Toggle format")),
                ("F2", t("Rename")),
                ("Del", t("Delete")),
                ("Ctrl + F", t("Search clips")),
                ("Ctrl + ,", t("Settings")),
                ("Esc", t("Cancel or close")),
            ],
        )
        .when(!global.is_empty(), |el| {
            el.child(div().pt(space::SM).child(heading(t("Global (daemon)"))))
                .children(global.iter().map(|&(keys, label)| row(keys, label)))
        });
        let body = h_flex()
            .items_start()
            .gap(space::XL)
            .child(playback)
            .child(clips);
        let footer = h_flex()
            .justify_between()
            .child(
                Button::new("help-rebind")
                    .outline()
                    .label(t("Rebind in Settings"))
                    .icon(Icon::new(Lucide::ArrowRight))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.help_open = false;
                        this.open_settings(Category::Clips, window, cx);
                    })),
            )
            .child(
                h_flex()
                    .gap(space::SM)
                    .child(
                        Button::new("help-site")
                            .outline()
                            .icon(Icon::new(Lucide::Link))
                            .label(t("Website"))
                            .tooltip(crate::ui::SITE)
                            .on_click(cx.listener(|_, _, _, cx| cx.open_url(crate::ui::SITE))),
                    )
                    .child(
                        Button::new("help-faq")
                            .outline()
                            .icon(Icon::new(Lucide::CircleQuestionMark))
                            .label(t("FAQ"))
                            .tooltip(crate::ui::FAQ)
                            .on_click(cx.listener(|_, _, _, cx| cx.open_url(crate::ui::FAQ))),
                    )
                    .child(
                        Button::new("help-done")
                            .outline()
                            .label(t("Close"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.help_open = false;
                                cx.notify();
                            })),
                    ),
            );
        Some(modal(
            "help-dialog",
            Some(Icon::new(Lucide::CircleQuestionMark)),
            t("Shortcuts & Help"),
            size::HELP_W,
            body,
            Some(footer),
            cx.listener(|this, _, _, cx| {
                this.help_open = false;
                cx.notify();
            }),
            look,
            cx.reduce_motion(),
        ))
    }

    pub fn set_crash(
        &mut self,
        report: Option<nyxov_core::crash::CrashReport>,
        cx: &mut Context<Self>,
    ) {
        self.crash = report;
        cx.notify();
    }

    /// A note above the update banner after an unexpected exit.
    fn render_crash(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let report = self.crash.as_ref()?;
        let text = report.text();
        let column = v_flex()
            .id("crash-banner")
            .flex_shrink_0()
            .gap(space::XS)
            .px(space::MD)
            .py(space::SM)
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .test_support()
            .child(
                div()
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text))
                    .child(t("Nyxov closed unexpectedly last time.")),
            )
            .child(
                h_flex()
                    .gap(space::SM)
                    .child(
                        Button::new("crash-copy")
                            .outline()
                            .label(t("Copy report"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            })),
                    )
                    .child(
                        Button::new("crash-logs")
                            .ghost()
                            .label(t("Open logs folder"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                let dir = nyxov_core::config::state_dir();
                                let task = cx
                                    .background_executor()
                                    .spawn(async move { files::open_folder(&dir) });
                                cx.spawn(async move |this, cx| {
                                    if let Err(e) = task.await {
                                        let _ = this.update(cx, |this, cx| {
                                            this.show_toast(true, e, None, cx)
                                        });
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(
                        Button::new("crash-dismiss")
                            .ghost()
                            .label(t("Dismiss"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                nyxov_core::crash::dismiss_last_crash();
                                this.set_crash(None, cx);
                            })),
                    ),
            );
        Some(enter(column, "crash-banner-in", cx.reduce_motion()))
    }

    /// A quiet note above the status footer when a release is out.
    fn render_update(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let can = self.opts.install.can_self_update();
        let column = v_flex()
            .id("update-banner")
            .flex_shrink_0()
            .gap(space::XS)
            .px(space::MD)
            .py(space::SM)
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .test_support();
        let line = |text: String| {
            div()
                .id("update-text")
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text))
                .child(text)
                .test_support()
        };
        let column = match &self.update {
            UpdateState::Available(release) => {
                let toggle = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
                    Button::new(id)
                        .ghost()
                        .label(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_open = !this.update_open;
                            cx.notify();
                        }))
                };
                let mut buttons = h_flex().gap(space::SM).child(toggle(
                    "update-notes-toggle",
                    t("What's new"),
                    cx,
                ));
                buttons = if can {
                    buttons.child(
                        Button::new("update-install")
                            .outline()
                            .label(t("Install"))
                            .tooltip(t("Download, verify and install this version"))
                            .on_click(cx.listener(|this, _, _, cx| this.install_update(None, cx))),
                    )
                } else {
                    buttons.child(toggle("update-how", t("How to update"), cx))
                };
                // The notes open and close as a drawer, like Advanced in
                // Settings.
                let notes = v_flex()
                    .gap(space::XS)
                    .child(
                        div()
                            .id("update-notes")
                            .max_h(size::UPDATE_NOTES_H)
                            .overflow_y_scroll()
                            .child(note(update::plain_notes(&release.notes, 600), look))
                            .test_support(),
                    )
                    .children(
                        self.opts
                            .install
                            .how_to_update()
                            .map(|how| note(how, look).id("update-how-text").test_support()),
                    )
                    .children(
                        self.opts
                            .install
                            .update_command(release)
                            .map(|cmd| command_box("update-copy-command", cmd, look)),
                    );
                column
                    .child(line(tf("Nyxov {0} is available.", &[&release.version])))
                    .child(
                        Collapsible::new()
                            .motion_id("update-notes-drawer")
                            .open(self.update_open)
                            .content(notes),
                    )
                    .child(buttons)
            }
            UpdateState::Installing(release) => column.child(
                h_flex()
                    .gap(space::SM)
                    .child(super::stage::reveal(
                        div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                        "update-installing-spin",
                        cx,
                    ))
                    .child(line(tf("Installing Nyxov {0}...", &[&release.version]))),
            ),
            UpdateState::Ready(version) => column
                .child(line(tf(
                    "Nyxov {0} is ready. Restart to use it.",
                    &[&version],
                )))
                .child(
                    Button::new("update-restart")
                        .outline()
                        .label(t("Restart"))
                        .tooltip(t("Close Nyxov and open the new version"))
                        .on_click(cx.listener(|this, _, _, cx| this.restart(cx))),
                ),
            UpdateState::Failed(e) => column.child(error_line("update-error", e.clone(), look)),
            _ => return None,
        };
        // The banner rises in once; a state change inside keeps it.
        Some(enter(column, "update-banner-in", cx.reduce_motion()))
    }

    /// The Library item: close Settings, leave the clip.
    fn show_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen == Screen::Settings {
            self.close_setup(window, cx);
        }
        self.back_to_library(window, cx);
    }
}

/// The owl mark in the accent (or default red with icon tint off).
pub(super) fn brand_mark(look: &Look) -> gpui_kit::Svg {
    gpui_kit::svg()
        .path(NYXOV_MARK)
        .flex_shrink_0()
        .size(size::BRAND)
        .text_color(look.logo())
}

/// The thumbnail of a card: 16:9, with the length in a badge. The slot
/// keeps its height while the image loads, so cards do not move.
fn card_thumb(
    thumb: Option<Result<PathBuf, String>>,
    cache: &Entity<ThumbCache>,
    height: f32,
    duration: Option<std::time::Duration>,
    favorited: bool,
    look: &Look,
) -> Div {
    let slot = div()
        .relative()
        .w_full()
        .h(px(height))
        .overflow_hidden()
        .bg(look.c(|p| p.stage))
        .flex()
        .items_center()
        .justify_center();
    let slot = match thumb {
        Some(Ok(path)) => slot.child(
            img(path)
                .image_cache(cache)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_fallback({
                    let color = look.c(|p| p.on_stage);
                    move || {
                        gpui_kit::component::Icon::new(IconName::TriangleAlert)
                            .text_color(color)
                            .into_any_element()
                    }
                }),
        ),
        Some(Err(_)) => slot.child(
            gpui_kit::component::Icon::new(IconName::TriangleAlert)
                .small()
                .text_color(look.c(|p| p.on_stage)),
        ),
        None => slot.bg(look.c(|p| p.hover)),
    };
    let slot = slot.when(favorited, |el| {
        el.child(
            div()
                .absolute()
                .top(space::XS)
                .left(space::XS)
                .p(space::XXS)
                .rounded(size::RADIUS)
                .bg(look.c(|p| p.stage).opacity(0.78))
                .child(favorite_icon(true, look).small()),
        )
    });
    slot.children(duration.map(|d| {
        div()
            .absolute()
            .bottom(space::XS)
            .right(space::XS)
            .px(space::XS)
            .rounded(size::RADIUS)
            .bg(look.c(|p| p.stage).opacity(0.78))
            .font_features(crate::fonts::tnum())
            .text_size(text::DETAIL)
            .text_color(look.c(|p| p.on_stage))
            .child(format_duration(d))
    }))
}

/// Size and date under the title of a card.
fn filter_group_label(label: &'static str, look: &Look) -> impl IntoElement {
    div()
        .text_size(text::DETAIL)
        .text_color(look.c(|p| p.text_muted))
        .mr(space::XXS)
        .child(label)
}

fn filter_chip(
    id: impl Into<gpui_kit::ElementId>,
    label: String,
    active: bool,
    look: &Look,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let accent = look.c(|p| p.signal);
    let bg = if active { accent } else { look.c(|p| p.panel) };
    let border = if active { accent } else { look.c(|p| p.tick) };
    let fg = if active {
        look.on_accent()
    } else {
        look.c(|p| p.text)
    };
    div()
        .id(id)
        .px(space::SM)
        .py(space::XXS)
        .rounded(size::RADIUS)
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(text::DETAIL)
        .text_color(fg)
        .cursor_pointer()
        .child(label)
}

fn card_detail_line(clip: &Clip, game: Option<&str>, look: &Look) -> impl IntoElement {
    div()
        .truncate()
        .font_features(crate::fonts::tnum())
        .text_size(text::DETAIL)
        .text_color(look.c(|p| p.text_muted))
        .child(card_detail(clip, game))
}

impl NyxovApp {
    /// Run `f` on the stage only while the Clip page shows, so keys do not
    /// change a clip that is hidden behind the library or Settings.
    fn on_stage(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Stage, &mut Context<Stage>),
    ) {
        if self.screen == Screen::Main && self.page == Page::Clip {
            self.stage.update(cx, f);
        }
    }

    /// Handle a window close (`X`) request. Returns `true` to allow the window
    /// to close immediately, or `false` to intercept (asking first or
    /// shutting down the daemon).
    pub fn on_close_requested(&mut self, cx: &mut Context<Self>) -> bool {
        if self.force_close {
            return true;
        }
        if self.stage.read(cx).job_source().is_some() {
            self.job_dialog = true;
            cx.notify();
            return false;
        }
        self.apply_close_action(cx)
    }

    /// Close as the settings say. With no choice saved (Ask), the Close
    /// Nyxov dialog shows only while the buffer or a recording runs.
    fn apply_close_action(&mut self, cx: &mut Context<Self>) -> bool {
        match self.prefs.close_action {
            None if self.capture_label().is_some() => {
                self.close_dialog = true;
                self.close_remember = false;
                cx.notify();
                false
            }
            None | Some(CloseAction::Tray) => true,
            Some(CloseAction::Quit) => {
                self.quit_completely(cx);
                false
            }
        }
    }

    /// What runs now, for the close dialog: the buffer length or the
    /// recording time. `None` when nothing records.
    fn capture_label(&self) -> Option<String> {
        let DaemonState::Running(s) = &self.daemon else {
            return None;
        };
        if s.recording {
            Some(format_duration(std::time::Duration::from_secs(
                s.recording_seconds.into(),
            )))
        } else {
            (s.buffering && !s.paused && !s.halted).then(|| self.daemon.short())
        }
    }

    pub fn close_dialog_open(&self) -> bool {
        self.close_dialog
    }

    fn hide_job_dialog(&mut self, cx: &mut Context<Self>) {
        self.job_dialog = false;
        cx.notify();
    }

    /// The dialog before a close that stops a running save, shrink or upload.
    fn render_job_dialog(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.job_dialog {
            return None;
        }
        let footer = h_flex()
            .child(
                Button::new("job-close-cancel")
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.hide_job_dialog(cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("job-close-confirm")
                    .danger()
                    .label(t("Close"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.hide_job_dialog(cx);
                        if this.apply_close_action(cx) {
                            this.force_close = true;
                            cx.quit();
                        }
                    })),
            );
        Some(modal(
            "job-close-dialog",
            Some(Icon::new(IconName::TriangleAlert)),
            t("Close Nyxov?"),
            size::DIALOG_W,
            div()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
                .child(t(
                    "A save, shrink or upload is still running. Closing stops it, and its result is lost.",
                )),
            Some(footer),
            cx.listener(|this, _, _, cx| this.hide_job_dialog(cx)),
            look,
            cx.reduce_motion(),
        ))
    }

    fn hide_close_dialog(&mut self, cx: &mut Context<Self>) {
        if self.close_dialog {
            self.close_dialog = false;
            cx.notify();
        }
    }

    fn choose_close_action(&mut self, action: CloseAction, cx: &mut Context<Self>) {
        if self.close_remember {
            self.prefs.close_action = Some(action);
            self.save_prefs();
        }
        self.hide_close_dialog(cx);
        match action {
            CloseAction::Tray => {
                self.force_close = true;
                cx.quit();
            }
            CloseAction::Quit => self.quit_completely(cx),
        }
    }

    fn quit_completely(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.hide_close_dialog(cx);
        let socket = self.opts.socket.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    let _ = daemon::request(&socket, &Request::Shutdown);
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.force_close = true;
                cx.quit();
            });
        })
        .detach();
        cx.notify();
    }

    /// The Close Nyxov dialog: keep recording in the tray or quit.
    fn render_close_dialog(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.close_dialog {
            return None;
        }
        let running = self.capture_label().unwrap_or_default();
        let body = v_flex()
            .gap(space::MD)
            .child(
                div()
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text_muted))
                    .child(tf(
                        "Nyxov is recording ({0}). Keep recording in the background or quit completely?",
                        &[&running],
                    )),
            )
            .child(
                gpui_kit::component::checkbox::Checkbox::new("close-remember")
                    .label(t("Remember my choice (changeable in Settings)"))
                    .checked(self.close_remember)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.close_remember = *on;
                        cx.notify();
                    })),
            );
        let footer = h_flex()
            .child(
                Button::new("close-choice-cancel")
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.hide_close_dialog(cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("close-choice-quit")
                    .outline()
                    .label(t("Quit Nyxov"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_close_action(CloseAction::Quit, cx)
                    })),
            )
            .child(
                Button::new("close-choice-tray")
                    .primary()
                    .label(t("Minimize to Tray"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_close_action(CloseAction::Tray, cx)
                    })),
            );
        Some(modal(
            "close-dialog",
            Some(Icon::new(IconName::TriangleAlert)),
            t("Close Nyxov?"),
            size::DIALOG_W,
            body,
            Some(footer),
            cx.listener(|this, _, _, cx| this.hide_close_dialog(cx)),
            look,
            cx.reduce_motion(),
        ))
    }

    /// Escape: close the close or help dialog, leave full screen, else close the rename field, else the popover or message of the
    /// stage, else leave the clip. On the Library page it does nothing.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.job_dialog {
            self.hide_job_dialog(cx);
            return;
        }
        if self.close_dialog {
            self.hide_close_dialog(cx);
            return;
        }
        if self.help_open {
            self.help_open = false;
            cx.notify();
            return;
        }
        if self.confirm_delete || self.delete_ask.is_some() {
            self.close_delete_dialog(cx);
            return;
        }
        if self.screen == Screen::Main && self.page == Page::Library && !self.picked.is_empty() {
            self.picked.clear();
            cx.notify();
            return;
        }
        match (self.screen, self.page) {
            (Screen::Main, Page::Clip) if self.stage.read(cx).is_fullscreen() => self
                .stage
                .update(cx, |s, cx| s.set_fullscreen(false, window, cx)),
            (Screen::Main, _) if self.rename.is_some() => self.cancel_rename(window, cx),
            (Screen::Main, Page::Clip) => {
                if !self.stage.update(cx, |s, cx| s.dismiss(cx)) {
                    self.back_to_library(window, cx);
                }
            }
            (Screen::Main, Page::Library) => {}
            (Screen::Wizard, _) => {
                let recording =
                    (self.setup.as_ref()).is_some_and(|s| s.read(cx).is_recording_key());
                if !recording && let Some(setup) = self.setup.clone() {
                    setup.update(cx, |s, cx| s.wizard_cancel(cx));
                }
            }
            (Screen::Settings, _) => {
                let recording = self
                    .setup
                    .as_ref()
                    .is_some_and(|s| s.read(cx).is_recording_key());
                let closed_confirm = self
                    .setup
                    .clone()
                    .is_some_and(|s| s.update(cx, |s, cx| s.dismiss_confirm(cx)));
                if !recording && !closed_confirm {
                    self.close_setup(window, cx);
                }
            }
        }
    }

    /// The top bar, the page and the update note.
    fn render_shell(
        &self,
        look: &Look,
        page: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .size_full()
            .child(self.render_top_bar(TopBar::Full, look, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(page),
            )
            .children(self.render_crash(look, cx))
            .children(self.render_update(look, cx))
            .children(self.render_toast(look, cx))
            .when_some(self.opts.config_error.clone(), |el, err| {
                el.child(
                    div()
                        .id("config-error")
                        .absolute()
                        .bottom_0()
                        .right_0()
                        .m(space::LG)
                        .p(space::MD)
                        .max_w(size::MESSAGE_W)
                        .bg(look.c(|p| p.panel))
                        .border_1()
                        .border_color(look.c(|p| p.border))
                        .rounded(size::RADIUS)
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.danger_text))
                        .child(tf(
                            "{0}. Using the default settings; fix the file and restart.",
                            &[&err],
                        )),
                )
            })
            .into_any_element()
    }
}

impl Render for NyxovApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_frame {
            self.first_frame = true;
            crate::ui::startup_mark("first render");
            // After the first frame: nothing here delays the window.
            // A `--bench` run only measures: it leaves the login entry to
            // the installed app.
            let background =
                self.opts.background && !self.opts.first_launch && self.opts.bench.is_none();
            let on = self.prefs.start_with_system;
            cx.background_executor()
                .spawn(async move {
                    // On the first launch the wizard asks first (see `on_setup`).
                    if background {
                        autostart::apply(on);
                    }
                    #[cfg(not(target_os = "windows"))]
                    autostart::apply_cli_link();
                })
                .detach();
        }
        let look = *Look::global(cx);
        let reduce = cx.reduce_motion();
        // Full screen belongs to the Clip page: any other page leaves it.
        let on_clip = self.screen == Screen::Main && self.page == Page::Clip;
        if !on_clip && self.stage.read(cx).is_fullscreen() {
            self.stage
                .update(cx, |s, cx| s.set_fullscreen(false, window, cx));
        }
        self.stage.update(cx, |s, _| s.sync_fullscreen(window));
        let fullscreen = on_clip && self.stage.read(cx).is_fullscreen();
        // The page enters once when the page changes (Enter role): the
        // final layout is built first, then one animation runs.
        let body = match (&self.screen, &self.setup) {
            (Screen::Wizard, Some(setup)) => v_flex()
                .size_full()
                .child(self.render_top_bar(TopBar::Minimal, &look, window, cx))
                .child(enter(
                    div().flex_1().min_h_0().w_full().child(setup.clone()),
                    ("page", 1usize),
                    reduce,
                ))
                .into_any_element(),
            (Screen::Settings, Some(setup)) => {
                let page = enter(
                    div().size_full().child(setup.clone()),
                    ("page", 2usize),
                    reduce,
                );
                self.render_shell(&look, page, window, cx)
            }
            _ if fullscreen => div()
                .size_full()
                .child(self.stage.clone())
                .into_any_element(),
            _ => {
                let (key, page) = match self.page {
                    Page::Library => (3usize, self.render_library(&look, window, cx)),
                    Page::Clip => (4usize, self.render_clip_page(cx)),
                };
                let page = enter(div().size_full().child(page), ("page", key), reduce);
                self.render_shell(&look, page, window, cx)
            }
        };
        div()
            .id("nyxov-app")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .bg(look.c(|p| p.canvas))
            .text_color(look.c(|p| p.text))
            .font_family(crate::fonts::FAMILY)
            .on_action(cx.listener(|this, _: &TogglePlay, _, cx| {
                this.on_stage(cx, |s, cx| s.toggle_play(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleFullscreen, window, cx| {
                this.on_stage(cx, |s, cx| s.toggle_fullscreen(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleMute, _, cx| {
                this.on_stage(cx, |s, cx| s.toggle_volume_mute(cx));
            }))
            .on_action(cx.listener(|this, _: &SeekBack, _, cx| match this.page {
                Page::Library if this.screen == Screen::Main => this.select_step(Arrow::Left, cx),
                _ => this.on_stage(cx, |s, cx| s.seek_by(true, SEEK_STEP, cx)),
            }))
            .on_action(cx.listener(|this, _: &SeekForward, _, cx| match this.page {
                Page::Library if this.screen == Screen::Main => this.select_step(Arrow::Right, cx),
                _ => this.on_stage(cx, |s, cx| s.seek_by(false, SEEK_STEP, cx)),
            }))
            .on_action(cx.listener(|this, _: &SetIn, _, cx| {
                this.on_stage(cx, |s, cx| s.mark_in(cx));
            }))
            .on_action(cx.listener(|this, _: &SetOut, _, cx| {
                this.on_stage(cx, |s, cx| s.mark_out(cx));
            }))
            .on_action(cx.listener(|this, _: &SplitAtPlayhead, _, cx| {
                this.on_stage(cx, |s, cx| s.split_at_playhead(cx));
            }))
            .on_action(cx.listener(|this, _: &UndoTrim, _, cx| {
                this.on_stage(cx, |s, cx| s.undo_trim(false, cx));
            }))
            .on_action(cx.listener(|this, _: &RedoTrim, _, cx| {
                this.on_stage(cx, |s, cx| s.undo_trim(true, cx));
            }))
            .on_action(cx.listener(
                |this, _: &SaveClip, _, cx| match (this.screen, &this.setup) {
                    (Screen::Settings, Some(setup)) => setup.update(cx, |s, cx| s.save(false, cx)),
                    _ => this.on_stage(cx, |s, cx| s.save(cx)),
                },
            ))
            .on_action(cx.listener(|this, _: &OpenShrink, _, cx| {
                this.on_stage(cx, |s, cx| s.open_shrink(cx));
            }))
            .on_action(cx.listener(|this, _: &OpenUpload, _, cx| {
                this.on_stage(cx, |s, cx| s.open_upload(cx));
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(Category::Capture, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleFormat, _, cx| {
                this.on_stage(cx, |s, cx| s.toggle_format(cx));
            }))
            .on_action(cx.listener(|this, _: &MuteTrack1, _, cx| this.mute(0, cx)))
            .on_action(cx.listener(|this, _: &MuteTrack2, _, cx| this.mute(1, cx)))
            .on_action(cx.listener(|this, _: &MuteTrack3, _, cx| this.mute(2, cx)))
            .on_action(cx.listener(|this, _: &MuteTrack4, _, cx| this.mute(3, cx)))
            .on_action(cx.listener(|this, _: &MuteTrack5, _, cx| this.mute(4, cx)))
            .on_action(cx.listener(|this, _: &MuteTrack6, _, cx| this.mute(5, cx)))
            .on_action(cx.listener(|this, _: &MuteTrack7, _, cx| this.mute(6, cx)))
            .on_action(cx.listener(|this, _: &MuteTrack8, _, cx| this.mute(7, cx)))
            .on_action(cx.listener(|this, _: &MuteTrack9, _, cx| this.mute(8, cx)))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_step(Arrow::Up, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_step(Arrow::Down, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &OpenClip, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.open_selected(cx)
                }
            }))
            .on_action(
                cx.listener(|this, _: &FocusSearch, window, cx| this.focus_search(window, cx)),
            )
            .on_action(cx.listener(|this, _: &RenameClip, window, cx| {
                if let Some(path) = this.target_path(cx) {
                    this.start_rename(path, window, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteClip, _, cx| {
                if this.confirm_delete {
                    return;
                }
                if this.picked.len() >= 2 && this.screen == Screen::Main {
                    this.confirm_delete = true;
                    cx.notify();
                } else if this.page == Page::Clip {
                    this.stage.update(cx, |stage, cx| stage.ask_delete(cx));
                } else if let Some(path) = this.target_path(cx) {
                    this.delete_clip(path, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_all(cx)
                }
            }))
            .on_action(
                cx.listener(|this, _: &ThemeOled, w, cx| this.set_look(ThemeName::Oled, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ThemeDark, w, cx| this.set_look(ThemeName::Dark, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ThemeLight, w, cx| this.set_look(ThemeName::Light, w, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowHelp, _, cx| {
                // Not over the wizard, which has no help button.
                if this.screen != Screen::Wizard {
                    this.help_open = !this.help_open;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &StartDaemon, _, cx| {
                this.run_footer_action(FooterAction::StartDaemon, cx)
            }))
            .on_action(cx.listener(|this, _: &PauseDaemon, _, cx| {
                this.run_footer_action(FooterAction::Pause, cx)
            }))
            .on_action(cx.listener(|this, _: &ResumeDaemon, _, cx| {
                this.run_footer_action(FooterAction::Resume, cx)
            }))
            .on_action(cx.listener(|this, _: &Quit, _, cx| {
                // Without a job the app-wide handler quits.
                if this.stage.read(cx).job_source().is_some() {
                    this.job_dialog = true;
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &PrevClip, _, cx| this.step_clip(false, cx)))
            .on_action(cx.listener(|this, _: &NextClip, _, cx| this.step_clip(true, cx)))
            .child(body)
            .children(self.render_help(&look, cx))
            .children(self.render_close_dialog(&look, cx))
            .children(self.render_job_dialog(&look, cx))
            .children(self.render_delete_dialog(&look, cx))
    }
}

impl gpui_kit::Focusable for NyxovApp {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
}

/// `VmRSS` and `VmHWM` of this process (Linux only).
fn rss() -> String {
    let Ok(s) = std::fs::read_to_string("/proc/self/status") else {
        return "n/a".into();
    };
    let kb = |k: &str| {
        s.lines()
            .find_map(|l| l.strip_prefix(k)?.split_whitespace().next())
            .unwrap_or("?")
    };
    format!("{} kB (peak {} kB)", kb("VmRSS:"), kb("VmHWM:"))
}
