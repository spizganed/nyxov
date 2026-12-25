//! The window content: the top bar (navigation, capture pills, help and
//! window buttons) and the page (library grid, clip or settings).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::ui::button::Button;
use gpui_kit::TestSupportExt;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, Animation, AnimationExt, AnyElement, AppContext, BoxShadow, ClipboardItem, Context,
    Div, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, KeyContext,
    KeyDownEvent, KeyUpEvent, ListAlignment, ListOffset, ListState, MouseButton, ObjectFit,
    ParentElement, Pixels, Render, Role, SharedString, StatefulInteractiveElement, Styled,
    StyledImage, Task, Window, div, img, list, point, px,
};
use nyxov_core::Config;
use nyxov_core::ipc::{DaemonInfo, RecordAction, Request, Response};

use super::setup::{Mode, Setup, SetupEvent, SetupOptions};
use super::stage::{QuickShare, Stage, StageClip, StageEvent};
use super::thumb_cache::ThumbCache;
use super::widgets::{
    ClipAction, Eased, Toast, clip_menu, command_box, control, dialog_first, dot, enter,
    enter_from, error_line, favorite_icon, key_hint, keycap, marked, message, modal, note,
    shade_out, shown,
};
use super::*;
use crate::assets::{Lucide, NYXOV_MARK, TRASH};
use crate::autostart;
use crate::daemon::{self, DaemonState, FooterAction, Tone};
use crate::files;
use crate::i18n::{self, Language, t, tf};
use crate::library::{
    self, Arrow, Clip, DatePreset, Filter, Format, GridFit, LibraryFilters, Limit, ScanError,
    SortKey, card_detail, detail_line, fit_grid, format_duration, grid_rows, grid_step,
};
use crate::prefs::{CloseAction, Prefs};
use crate::setup::{Category, Step};
use crate::thumbs::{self, ClipMeta};
use crate::tokens::{
    DAEMON_START_TIMEOUT, Look, Motion, SNACK_HIDE, STATUS_POLL, ThemeName, UNDO_HIDE, UiScale,
    size, space, text,
};
use crate::update::{self, Release, UpdateMode, UpdateState};
use gpui_kit::component::collapsible::Collapsible;

mod capture;
mod clip_files;
mod closing;
mod filters;
mod grid;
mod help;
mod review;
mod scan;
mod setup_page;
mod top_bar;
mod updates;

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

/// What the user asked for while a job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobStop {
    Close,
    /// Restart into the installed update.
    Restart,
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

/// What a key does that must not repeat while it is held.
type OnceKey = fn(&mut NyxovApp, &mut Context<NyxovApp>);

pub struct NyxovApp {
    opts: AppOptions,
    prefs: Prefs,
    focus: FocusHandle,
    library: Library,
    clips: Vec<Clip>,
    /// Filtered and sorted indices into `clips`, refreshed on state changes.
    shown_cache: Vec<usize>,
    page: Page,
    /// A review runs on the Clip page: how many clips it decided.
    review: Option<usize>,
    /// The grid list: only the lines in view render.
    grid_list: ListState,
    /// The grid lines and card width of the last frame, and the id of the
    /// first clip of each line.
    grid_lines: Vec<Range<usize>>,
    grid_heads: Vec<u64>,
    /// The shape of the cards, and the window that it was made for.
    grid_fit: GridFit,
    /// The height of a row with its gap: the page has whole rows.
    grid_row_h: f32,
    grid_seen: Option<(gpui_kit::Size<Pixels>, Pixels)>,
    /// A wheel notch moves the grid: since when, from and to which row.
    grid_scroll: Option<(Instant, f32, usize)>,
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
    /// The page of the first frame, 0 after the first page change. It shows
    /// at once, without the Enter animation.
    start_page: usize,
    /// The page of the last frame, and if the shown one is left of the one
    /// before it.
    last_page: usize,
    page_back: bool,
    /// Bumps when a tab, a filter or the sort changes the library, and where
    /// the new list comes from.
    list_seq: usize,
    list_from: gpui_kit::Point<Pixels>,
    /// The number in the bar of a multi-selection while it fades out.
    pick_count: usize,
    thumb_counts: (usize, usize, usize),
    /// The thumbnail cache was pruned in this run.
    pruned: bool,
    /// When thumbnail results last refreshed the list.
    /// Restart after an update runs.
    restarting: bool,
    thumb_flush: Instant,
    /// Durations and game names came since the last flush.
    thumb_news: (bool, bool),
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
    /// The open filter menu of the library bar.
    /// The filter panel is open.
    filters_open: bool,
    /// Clips in each of `filters::TABS`.
    tab_counts: [usize; filters::TABS.len()],
    sort_open: bool,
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
    /// The delete in `deleted` that the toast names: it shows Undo.
    toast_undo: Option<u64>,
    /// A copied clip that Discord does not play as it is, and its toast.
    toast_fit: Option<(u64, PathBuf)>,
    /// The clips of the last deletes by toast id, newest last. Undo (the
    /// toast, Ctrl+Z in the library) brings them back from the Trash.
    deleted: Vec<(u64, Vec<PathBuf>)>,
    toast_id: u64,
    stage: Entity<Stage>,
    daemon: DaemonState,
    start_at: Option<Instant>,
    /// Why the last start of the daemon failed. It shows until the daemon runs.
    start_error: Option<String>,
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
    /// Ask before a close or a restart that stops the running job.
    job_dialog: Option<JobStop>,
    /// The clip whose quick share menu is open.
    share_menu: Option<PathBuf>,
    /// The card of a job without its clip was drawn last time.
    job_card: bool,
    /// Show the Shortcuts & Help dialog.
    help_open: bool,
    /// The work of the key that is being dispatched (see `press_once`), and
    /// the key until it goes up.
    once: Option<OnceKey>,
    once_down: Option<String>,
    /// The focus of the last frame, and whether a key moved it there. Then a
    /// focused control takes Space, Enter and the arrows (`CONTROL_KEYS`).
    /// After a click they stay with the page.
    focused: Option<FocusHandle>,
    focus_by_key: bool,
    /// `top_dialog` of the last frame.
    dialog: Option<&'static str>,
    /// What had the focus before the dialog opened.
    focus_before: Option<FocusHandle>,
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
    _field_events: [gpui_kit::Subscription; 2],
    _focus_lost: gpui_kit::Subscription,
}

/// How many deletes Undo can take back.
const UNDO_MAX: usize = 50;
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
            stage.set_links(opts.prefs.links(), cx);
            stage
        });
        // The progress of a job shows on the other pages too.
        cx.observe(&stage, |this, stage, cx| {
            let job = stage.read(cx).job_source().is_some();
            let clip = this.screen == Screen::Main && this.page == Page::Clip;
            if !clip && (job || this.job_card) {
                cx.notify();
            }
            this.job_card = job;
        })
        .detach();
        let stage_events = cx.subscribe_in(
            &stage,
            window,
            |this, _, ev: &StageEvent, window, cx| match ev {
                StageEvent::Created { path } => {
                    // Replace Original gives an old clip a new time.
                    this.mark_reviewed(path);
                    this.rescan(cx)
                }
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
                StageEvent::ConnectStreamable => this.open_settings(Category::Clips, window, cx),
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
        // job starts, a page or a dialog closes. Keys then reach no view, so
        // the shortcuts stop. Give the focus back to what had it before the
        // dialog, else to the current screen.
        let focus_lost = cx.on_focus_lost(window, |this, window, cx| {
            let before = this.focus_before.take();
            match before.filter(|f| f.is_rendered(window)) {
                Some(before) => window.focus(&before, cx),
                None if this.screen == Screen::Main => window.focus(&this.focus, cx),
                None => this.focus_setup(window, cx),
            }
        });

        let mut tasks = Vec::new();
        // FFmpeg runs on the background executor. The results come back to
        // these tasks on the UI thread, so no other thread wakes them.
        for _ in 0..thumbs::workers() {
            let (jobs, dir) = (thumb_rx.clone(), opts.thumbs_dir.clone());
            tasks.push(cx.spawn(async move |this, cx| {
                while jobs.recv().await.is_ok() {
                    let Ok(job) = this.update(cx, |this, _| {
                        let in_view = this.cards_in_view();
                        this.thumb_queue.pop(in_view)
                    }) else {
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
                        // Kept until a flush: it speaks for all results since the last.
                        this.thumb_news.0 |= meta.duration.is_some();
                        this.thumb_news.1 |= meta.game.is_some();
                        // Drop a result for a clip that was deleted, renamed or
                        // replaced while the job ran.
                        if library::is_listed(&this.clips, &job) {
                            this.meta.insert(meta.path.clone(), meta);
                        }
                        if flush {
                            let (has_duration, has_game) = std::mem::take(&mut this.thumb_news);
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
        #[cfg(target_os = "linux")]
        if let Some(calls) = opts.handover.clone() {
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok(call) = calls.recv().await {
                    let shown = this.update_in(cx, |this, window, cx| {
                        if let Some(path) = &call.message.open {
                            if this.screen == Screen::Settings {
                                this.close_setup(window, cx);
                            }
                            this.open_path(path, cx);
                        }
                        crate::handover::activate(window, call.message.token.as_deref());
                    });
                    if shown.is_err() {
                        return;
                    }
                    call.done();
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
            review: None,
            grid_list: ListState::new(0, ListAlignment::Top, px(400.)),
            grid_lines: Vec::new(),
            grid_heads: Vec::new(),
            grid_fit: crate::library::fit_grid((0.0, 0.0), 0, 1.0, 0.0, 0.0),
            grid_row_h: 1.0,
            grid_seen: None,
            grid_scroll: None,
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
            start_page: 0,
            last_page: 0,
            page_back: false,
            list_seq: 0,
            list_from: Default::default(),
            pick_count: 0,
            thumb_counts: (0, 0, 0),
            pruned: false,
            restarting: false,
            thumb_flush: Instant::now(),
            thumb_news: (false, false),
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
            tab_counts: [0; filters::TABS.len()],
            sort_open: false,
            game_counts: Vec::new(),
            search_keys: Vec::new(),
            rename_input,
            rename: None,
            toast: None,
            toast_undo: None,
            toast_fit: None,
            deleted: Vec::new(),
            toast_id: 0,
            stage,
            daemon: if opts.background {
                DaemonState::Unknown
            } else {
                DaemonState::NotRunning
            },
            start_at: None,
            start_error: None,
            polled: false,
            daemon_was_running: false,
            replacing_daemon: None,
            toast_when_up: false,
            close_dialog: false,
            close_remember: false,
            job_dialog: None,
            share_menu: None,
            job_card: false,
            help_open: false,
            once: None,
            once_down: None,
            focused: None,
            focus_by_key: false,
            dialog: None,
            focus_before: None,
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
            _field_events: [search_events, rename_events],
            _focus_lost: focus_lost,
            opts,
        };
        app.rescan(cx);
        if app.opts.start_daemon {
            app.run_footer_action(FooterAction::StartDaemon, cx);
        }
        if let update::InstallKind::Portable(dir) = app.opts.install.clone() {
            cx.background_executor()
                .spawn(async move { update::remove_old_stages(&dir) })
                .detach();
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
                .and_then(files::without_verbatim)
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

    /// `--bench-library`: time the scan, the thumbnails, a jump to the middle
    /// while they load (until its cards are done), a scroll to the end and a search, print `bench-library: <phase> <value>`, then quit. The
    /// "stall" is the longest wait of a 1 ms timer on the UI thread.
    fn bench_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t0 = Instant::now();
        cx.spawn_in(window, async move |this, cx| {
            let out = |k: &str, v: String| eprintln!("bench-library: {k} {v}");
            let ms = |d: Duration| format!("{:.1}", d.as_secs_f64() * 1e3);
            let (mut scan, mut stall, mut last) = (false, Duration::ZERO, Instant::now());
            // The jump: when it is due, then its start and the cards that wait.
            let mut jump_at = None;
            let mut jump: Option<(Instant, Vec<PathBuf>)> = None;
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
                    jump_at = Some(Instant::now() + Duration::from_secs(1));
                }
                if jump_at.is_some_and(|at| at <= Instant::now()) {
                    jump_at = None;
                    let t = Instant::now();
                    let (tx, rx) = async_channel::bounded(1);
                    let _ = this.update_in(cx, |t, window, cx| {
                        t.grid_list.scroll_to(ListOffset {
                            item_ix: t.grid_lines.len() / 2,
                            offset_in_item: px(0.),
                        });
                        cx.notify();
                        // The first callback runs before the new rows are drawn.
                        cx.on_next_frame(window, move |_, window, cx| {
                            cx.on_next_frame(window, move |t, _, _| {
                                let waiting = |id| Some(t.thumb_queue.waiting(id)?.path.clone());
                                let cards = t.cards_in_view();
                                let _ =
                                    tx.try_send(cards.into_iter().filter_map(waiting).collect());
                            });
                        });
                    });
                    let cards: Vec<PathBuf> = rx.recv().await.unwrap_or_default();
                    out("jump_cards", cards.len().to_string());
                    jump = Some((t, cards));
                }
                if let Some((t, cards)) = &jump
                    && this
                        .read_with(cx, |t, _| cards.iter().all(|c| t.meta.contains_key(c)))
                        .unwrap_or(true)
                {
                    out("jump_thumbs_ms", ms(t.elapsed()));
                    jump = None;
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

    pub fn daemon(&self) -> &DaemonState {
        &self.daemon
    }

    pub fn update_state(&self) -> &UpdateState {
        &self.update
    }

    pub fn config(&self) -> &Config {
        &self.opts.config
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

    /// The quick share menu of a clip: run `what`, or open the clip with the
    /// Save & Share dialog.
    fn quick_share(&mut self, path: &Path, what: Option<QuickShare>, cx: &mut Context<Self>) {
        self.share_menu = None;
        let Some(what) = what else {
            self.open_path(path, cx);
            self.stage.update(cx, |stage, cx| stage.open_upload(cx));
            return;
        };
        let muted_tracks = self.prefs.muted_tracks.clone();
        let track_gains = self.prefs.track_gains.clone();
        self.stage.update(cx, |stage, cx| {
            stage.set_default_muted(muted_tracks, cx);
            stage.set_default_gains(track_gains, cx);
            stage.quick_share(path, what, cx);
        });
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
            self.stage.update(cx, |s, _| s.stepped(next));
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
        self.leave_clip(cx);
        window.focus(&self.focus, cx);
    }

    fn leave_clip(&mut self, cx: &mut Context<Self>) {
        self.rename = None;
        self.review = None;
        self.page = Page::Library;
        self.stage.update(cx, |stage, cx| stage.close(cx));
        self.scroll_to_selected();
        cx.notify();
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

    /// Show a message over the window. A success hides after `SNACK_HIDE`,
    /// one with Undo for the clips of `undo` after `UNDO_HIDE`; an error
    /// stays until closed.
    fn show_toast(
        &mut self,
        error: bool,
        text: impl Into<SharedString>,
        undo: Option<Vec<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        self.toast_id += 1;
        let id = self.toast_id;
        self.toast = Some(Toast::new(id, error, text));
        self.toast_undo = undo.is_some().then_some(id);
        let hide = if undo.is_some() {
            UNDO_HIDE
        } else {
            SNACK_HIDE
        };
        if let Some(paths) = undo {
            self.deleted.push((id, paths));
            if self.deleted.len() > UNDO_MAX {
                self.deleted.remove(0);
            }
        }
        if !error {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(hide).await;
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

    /// The job of a clip that is not open: on every page but the clip page.
    fn render_loose_job(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.screen == Screen::Main && self.page == Page::Clip {
            return None;
        }
        let look = *look;
        let card = self
            .stage
            .update(cx, |stage, cx| stage.render_loose_job(&look, cx))?;
        let card = div().shadow_lg().child(card);
        Some(
            div()
                .id("loose-job")
                .absolute()
                .bottom(space::LG)
                .right(space::LG)
                .occlude()
                .child(enter(card, "loose-job-in", cx.reduce_motion()))
                .into_any_element(),
        )
    }

    fn render_toast(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toast = self.toast.as_ref()?;
        let undo = self.toast_undo.map(|id| {
            Button::new("toast-undo")
                .ghost()
                .small()
                .label(t("Undo"))
                .on_click(cx.listener(move |this, _, _, cx| this.undo_delete(Some(id), cx)))
        });
        let fit = (self.toast_fit.as_ref())
            .filter(|(id, _)| *id == toast.id)
            .map(|(_, path)| {
                let path = path.clone();
                Button::new("toast-fit")
                    .ghost()
                    .small()
                    .label(tf("Fit into Discord ({0} MB)", &[&crate::edit::DISCORD_MB]))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.hide_toast(cx);
                        this.quick_share(&path, Some(QuickShare::Discord), cx)
                    }))
            });
        let close = cx.listener(|this, _, _, cx| this.hide_toast(cx));
        Some(toast.render("toast", undo.or(fit), close, look, cx.reduce_motion()))
    }

    fn save_prefs(&self) {
        // Logged there.
        let _ = self.try_save_prefs();
    }

    fn try_save_prefs(&self) -> std::io::Result<()> {
        let Some(path) = &self.opts.prefs_path else {
            return Ok(());
        };
        self.prefs
            .save(path)
            .inspect_err(|e| log::warn!("cannot save {}: {e}", path.display()))
    }

    fn mute(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.on_stage(cx, |s, cx| s.toggle_mute(ix, cx));
    }

    /// The Clip page: the stage. The rename field shows in its inspector.
    fn render_clip_page(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let renaming = self
            .rename
            .as_ref()
            .map(|r| (self.rename_input.clone(), r.error.clone()));
        self.stage.update(cx, |s, cx| s.set_rename(renaming, cx));
        v_flex()
            .id("clip-page")
            .size_full()
            .children(self.render_review_bar(look, cx))
            .child(div().flex_1().min_h_0().child(self.stage.clone()))
            .into_any_element()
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

    /// Run `f` for the key of this action, but not for its repeats. Only the
    /// key event says if the key is held, and it comes after the action.
    fn press_once(&mut self, f: OnceKey, cx: &mut Context<Self>) {
        self.once = Some(f);
        cx.propagate();
    }

    fn run_once(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(f) = self.once.take() else {
            return;
        };
        cx.stop_propagation();
        // X11 does not mark repeats, but sends no key up between them.
        let down = self.once_down.replace(ev.keystroke.key.clone());
        if !ev.is_held && down != self.once_down {
            f(self, cx);
        }
    }

    /// The Delete key.
    fn delete_key(&mut self, cx: &mut Context<Self>) {
        // Never a clip behind Settings or behind a dialog that names
        // another one.
        if self.screen != Screen::Main || self.top_dialog(cx).is_some() {
            return;
        }
        if self.picked.len() >= 2 {
            self.confirm_delete = true;
            cx.notify();
        } else if self.page == Page::Clip && self.review.is_none() {
            self.stage.update(cx, |stage, cx| stage.ask_delete(cx));
        } else if let Some(path) = self.target_path(cx) {
            self.delete_clip(path, cx)
        }
    }

    /// The dialog on top, by its element id. While one is open, the keys of
    /// the page do nothing (`KEYS`).
    fn top_dialog(&self, cx: &App) -> Option<&'static str> {
        if self.job_dialog.is_some() {
            Some("job-close-dialog")
        } else if self.close_dialog {
            Some("close-dialog")
        } else if self.help_open {
            Some("help-dialog")
        } else if self.confirm_delete || self.delete_ask.is_some() {
            Some("delete-dialog")
        } else if self.screen != Screen::Main {
            self.setup.as_ref()?.read(cx).dialog()
        } else if self.page == Page::Clip {
            self.stage.read(cx).dialog()
        } else {
            None
        }
    }

    /// Escape: close the top dialog, leave full screen, else close the rename field, else the popover or message of the
    /// stage, else leave the clip. On the Library page it does nothing.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The recorder of a key can wait without the focus.
        if let Some(setup) = self.setup.clone()
            && setup.read(cx).is_recording_key()
        {
            setup.update(cx, |s, cx| s.stop_key_recording(window, cx));
            return;
        }
        if self.job_dialog.is_some() {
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
            (Screen::Main, Page::Clip) if self.stage.read(cx).dialog().is_some() => {
                self.stage.update(cx, |s, cx| s.dismiss(cx));
            }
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
            .children(self.render_loose_job(look, cx))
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
                            "{0}. Using default settings. Fix config.toml and restart.",
                            &[&err],
                        )),
                )
            })
            .into_any_element()
    }
}

impl Render for NyxovApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let key = match (&self.screen, &self.setup) {
            (Screen::Wizard, Some(_)) => 1usize,
            (Screen::Settings, Some(_)) => 2,
            _ if self.page == Page::Library => 3,
            _ => 4,
        };
        if !self.first_frame {
            self.first_frame = true;
            self.start_page = key;
            crate::ui::startup_mark("first render");
            window.on_next_frame(|window, _| {
                window.on_next_frame(|_, _| crate::ui::startup_mark("first frame shown"));
            });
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
                        let _ = autostart::apply(on);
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
        if self.start_page != key {
            self.start_page = 0;
        }
        let still = self.start_page == key;
        // It comes from the side where its tab is.
        let order = |key: usize| match key {
            3 => 0,
            4 => 1,
            _ => 2,
        };
        if self.last_page != key {
            self.page_back = order(key) < order(self.last_page);
            self.last_page = key;
        }
        let side = if self.page_back { -1.0 } else { 1.0 };
        let from = point(size::STEP_SHIFT * side, px(0.));
        let page_in = |el: Div| {
            if still {
                el.into_any_element()
            } else {
                enter_from(el, ("page", key), from, reduce)
            }
        };
        let body = match (&self.screen, &self.setup) {
            (Screen::Wizard, Some(setup)) => v_flex()
                .size_full()
                .child(self.render_top_bar(TopBar::Minimal, &look, window, cx))
                .child(page_in(
                    div().flex_1().min_h_0().w_full().child(setup.clone()),
                ))
                .into_any_element(),
            (Screen::Settings, Some(setup)) => {
                let page = page_in(div().size_full().child(setup.clone()));
                self.render_shell(&look, page, window, cx)
            }
            _ if fullscreen => div()
                .size_full()
                .child(self.stage.clone())
                .into_any_element(),
            _ => {
                let page = match self.page {
                    Page::Library => self.render_library(&look, window, cx),
                    Page::Clip => self.render_clip_page(&look, cx),
                };
                let page = page_in(div().size_full().child(page));
                self.render_shell(&look, page, window, cx)
            }
        };
        let dialog = self.top_dialog(cx);
        let app_dialog = self.job_dialog.is_some()
            || self.close_dialog
            || self.help_open
            || self.confirm_delete
            || self.delete_ask.is_some();
        if dialog != self.dialog {
            if self.dialog.is_none() {
                self.focus_before = window.focused(cx);
            }
            if let Some(id) = dialog {
                window.focus(&dialog_first(id, cx), cx);
            }
            self.dialog = dialog;
        } else if dialog.is_none() {
            self.focus_before = None;
        }
        let focused = window.focused(cx);
        if focused != self.focused {
            self.focus_by_key = window.last_input_was_keyboard();
            self.focused = focused;
        }
        let mut keys = KeyContext::default();
        keys.add(CONTEXT);
        // Outside the clips these keys have no other use.
        let on_page = self.focused.as_ref().is_none_or(|f| *f == self.focus);
        if self.screen != Screen::Main || dialog.is_some() || (self.focus_by_key && !on_page) {
            keys.add("Control");
        }
        if let Some(dialog) = dialog {
            keys.add("Modal");
            keys.add(dialog);
        }
        div()
            .id("nyxov-app")
            // It has the focus in the library: without a role a screen reader
            // does not see it, nor the card that the arrows reach.
            .role(Role::Group)
            .key_context(keys)
            .track_focus(&self.focus)
            .size_full()
            .bg(look.c(|p| p.canvas))
            .text_color(look.c(|p| p.text))
            .font_family(crate::fonts::FAMILY)
            .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                if std::mem::take(&mut this.focus_by_key) {
                    // A menu button keeps Enter for itself while it has the
                    // focus, so the page takes the focus back.
                    let on = |name| window.context_stack().iter().any(|c| c.contains(name));
                    if this.screen == Screen::Main && on("Popover") && !on("PopoverContent") {
                        window.focus(&this.focus, cx);
                    }
                    cx.notify();
                }
            }))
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
                Page::Library if this.screen == Screen::Main => {
                    this.select_step(Arrow::Left, false, cx)
                }
                _ => this.on_stage(cx, |s, cx| s.seek_by(true, SEEK_STEP, cx)),
            }))
            .on_action(cx.listener(|this, _: &SeekForward, _, cx| match this.page {
                Page::Library if this.screen == Screen::Main => {
                    this.select_step(Arrow::Right, false, cx)
                }
                _ => this.on_stage(cx, |s, cx| s.seek_by(false, SEEK_STEP, cx)),
            }))
            .on_action(cx.listener(|this, _: &SetIn, _, cx| {
                this.on_stage(cx, |s, cx| s.mark_in(cx));
            }))
            .on_action(cx.listener(|this, _: &SetOut, _, cx| {
                this.on_stage(cx, |s, cx| s.mark_out(cx));
            }))
            .on_action(cx.listener(|this, _: &FrameBack, _, cx| {
                this.on_stage(cx, |s, cx| s.step_frame(true, cx));
            }))
            .on_action(cx.listener(|this, _: &FrameForward, _, cx| {
                this.on_stage(cx, |s, cx| s.step_frame(false, cx));
            }))
            .on_action(cx.listener(|this, _: &PrevMarker, _, cx| {
                this.on_stage(cx, |s, cx| s.jump_marker(true, cx));
            }))
            .on_action(cx.listener(|this, _: &NextMarker, _, cx| {
                this.on_stage(cx, |s, cx| s.jump_marker(false, cx));
            }))
            .on_action(cx.listener(|this, _: &RemovePart, _, cx| {
                this.on_stage(cx, |s, cx| s.remove_active_part(cx));
            }))
            .on_action(cx.listener(|this, _: &SplitAtPlayhead, _, cx| {
                this.on_stage(cx, |s, cx| s.split_at_playhead(cx));
            }))
            .on_action(cx.listener(|this, _: &UndoTrim, _, cx| match this.page {
                Page::Library if this.screen == Screen::Main => this.undo_delete(None, cx),
                _ if this.reviewing() && !this.stage.read(cx).can_undo() => {
                    this.undo_delete(None, cx)
                }
                _ => this.on_stage(cx, |s, cx| s.undo_edit(false, cx)),
            }))
            .on_action(cx.listener(|this, _: &RedoTrim, _, cx| {
                this.on_stage(cx, |s, cx| s.undo_edit(true, cx));
            }))
            .on_action(cx.listener(
                |this, _: &SaveClip, _, cx| match (this.screen, &this.setup) {
                    (Screen::Settings, Some(setup)) => setup.update(cx, |s, cx| s.save(false, cx)),
                    _ => this.on_stage(cx, |s, cx| s.save(cx)),
                },
            ))
            .on_action(cx.listener(|this, _: &SaveFrame, _, cx| {
                this.press_once(|this, cx| this.on_stage(cx, |s, cx| s.save_frame(cx)), cx);
            }))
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
                    this.select_step(Arrow::Up, false, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_step(Arrow::Down, false, cx)
                }
            }))
            .on_action(|_: &ListPrev, window, cx| window.focus_prev(cx))
            .on_action(|_: &ListNext, window, cx| window.focus_next(cx))
            .on_action(cx.listener(|this, _: &OpenClip, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.open_selected(cx)
                } else if this.reviewing() {
                    this.press_once(Self::review_keep, cx);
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
                this.press_once(Self::delete_key, cx);
            }))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.run_once(ev, cx);
            }))
            .capture_key_up(cx.listener(|this, ev: &KeyUpEvent, _, _| {
                if this.once_down.as_ref() == Some(&ev.keystroke.key) {
                    this.once_down = None;
                }
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_all(cx)
                }
            }))
            .on_action(cx.listener(|this, _: &CopyClips, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.copy_clips(this.targets(cx), cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleFavorite, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.toggle_stars(&this.targets(cx), cx)
                } else if this.reviewing() {
                    this.press_once(Self::review_star, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ExtendLeft, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_step(Arrow::Left, true, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ExtendRight, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_step(Arrow::Right, true, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ExtendUp, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_step(Arrow::Up, true, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &ExtendDown, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_step(Arrow::Down, true, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &JumpStart, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_at(0, false, cx)
                }
                this.on_stage(cx, |s, cx| s.jump(false, cx));
            }))
            .on_action(cx.listener(|this, _: &JumpEnd, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_at(usize::MAX, false, cx)
                }
                this.on_stage(cx, |s, cx| s.jump(true, cx));
            }))
            .on_action(cx.listener(|this, _: &PagePrev, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_page(Arrow::Up, cx)
                }
            }))
            .on_action(cx.listener(|this, _: &PageNext, _, cx| {
                if this.screen == Screen::Main && this.page == Page::Library {
                    this.select_page(Arrow::Down, cx)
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
            .on_action(cx.listener(|this, _: &ZoomIn, w, cx| {
                this.set_scale(this.prefs.ui_scale.step(true), w, cx)
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, w, cx| {
                this.set_scale(this.prefs.ui_scale.step(false), w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ZoomReset, w, cx| this.set_scale(UiScale::Default, w, cx)),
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
                    this.job_dialog = Some(JobStop::Close);
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &PrevClip, _, cx| this.step_clip(false, cx)))
            .on_action(cx.listener(|this, _: &NextClip, _, cx| this.step_clip(true, cx)))
            .child(body)
            .child(shade_out("app-shade", app_dialog))
            // The last one is on top, in the order of `top_dialog`.
            .children(self.render_delete_dialog(&look, cx))
            .children(self.render_help(&look, cx))
            .children(self.render_close_dialog(&look, cx))
            .children(self.render_job_dialog(&look, cx))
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
