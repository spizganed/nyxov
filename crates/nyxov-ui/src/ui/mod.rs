//! Views. `NyxovApp` is the window content: the top bar with the
//! navigation and the capture pills, and the page (library grid, the
//! editor, or settings).

mod app;
mod button;
mod setup;
mod stage;
mod thumb_cache;
mod widgets;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::{
    App, AppContext, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowDecorations,
    WindowOptions, size,
};
use nyxov_core::config::{Config, config_path};

use crate::assets::Lucide;
use crate::i18n::t;
use crate::setup::Session;

pub use app::{NyxovApp, Page, Screen};
pub use setup::{Mode, Setup, SetupEvent, SetupOptions};
pub use stage::{PlayStats, Stage, StageEvent};
pub(crate) use stage::{host_logo, host_note, hosts};

use crate::prefs::{self, Prefs};
use crate::tokens::{self, Look};
use crate::update::{self, InstallKind};

gpui_kit::actions!(
    nyxov,
    [
        /// Play or pause the open clip.
        TogglePlay,
        /// Mute or unmute the player.
        ToggleMute,
        /// Seek back by `SEEK_STEP`.
        SeekBack,
        /// Seek forward by `SEEK_STEP`.
        SeekForward,
        /// Select the card above in the library grid.
        SelectPrev,
        /// Select the card below in the library grid.
        SelectNext,
        /// Focus the choice above in an open popover list.
        ListPrev,
        /// Focus the choice below in an open popover list.
        ListNext,
        /// Open the selected clip.
        OpenClip,
        /// Focus the clip search field.
        FocusSearch,
        /// Rename the selected clip.
        RenameClip,
        /// Move the selected clip to the Trash.
        DeleteClip,
        /// Select every shown clip in the library.
        SelectAll,
        /// Copy the selected clips to the clipboard.
        CopyClips,
        /// Star or unstar the selected clips.
        ToggleFavorite,
        /// Extend the selection one card to the left.
        ExtendLeft,
        /// Extend the selection one card to the right.
        ExtendRight,
        /// Extend the selection one row up.
        ExtendUp,
        /// Extend the selection one row down.
        ExtendDown,
        /// Go to the first clip; in the editor, to the start of the clip.
        JumpStart,
        /// Go to the last clip; in the editor, to the end of the clip.
        JumpEnd,
        /// Show the frame before this one.
        FrameBack,
        /// Show the frame after this one.
        FrameForward,
        /// Remove the active part of the timeline.
        RemovePart,
        /// Go a screen of cards up in the library.
        PagePrev,
        /// Go a screen of cards down in the library.
        PageNext,
        ThemeOled,
        ThemeDark,
        ThemeLight,
        /// The next larger interface size.
        ZoomIn,
        /// The next smaller interface size.
        ZoomOut,
        /// The default interface size.
        ZoomReset,
        /// Open the Shortcuts & Help dialog.
        ShowHelp,
        /// Start `nyxov-daemon`.
        StartDaemon,
        /// Pause the replay buffer.
        PauseDaemon,
        /// Resume the replay buffer.
        ResumeDaemon,
        /// Open the previous clip while in the clip editor/preview.
        PrevClip,
        /// Open the next clip while in the clip editor/preview.
        NextClip,
        /// Go to the marker before the playhead.
        PrevMarker,
        /// Go to the marker after the playhead.
        NextMarker,
        /// Set the In point at the playhead.
        SetIn,
        /// Set the Out point at the playhead.
        SetOut,
        /// Split the kept part at the playhead.
        SplitAtPlayhead,
        /// Undo the last edit; in the library, the last delete.
        UndoTrim,
        /// Redo the edit that Undo took back.
        RedoTrim,
        /// Save the frame on screen as a PNG next to the clip.
        SaveFrame,
        /// Save the edit as a new file.
        SaveClip,
        /// Open Save & Share on Shrink to Size.
        OpenShrink,
        /// Open Save & Share.
        OpenUpload,
        /// Open the settings page.
        OpenSettings,
        /// Close the dialog, else cancel the running save, shrink or upload,
        /// else close the message.
        Dismiss,
        /// Enter or leave full screen for the player.
        ToggleFullscreen,
        /// Cycle the Save & Share format: MKV, MP4, WebM, GIF.
        ToggleFormat,
        /// Mute or unmute audio track 1 to 9.
        MuteTrack1,
        MuteTrack2,
        MuteTrack3,
        MuteTrack4,
        MuteTrack5,
        MuteTrack6,
        MuteTrack7,
        MuteTrack8,
        MuteTrack9,
        Quit,
    ]
);

/// Key context of the main view.
pub const CONTEXT: &str = "NyxovApp";
/// Keys with a modifier work outside the hotkey recorder, which takes
/// every key itself (Esc cancels it). An open dialog (`Modal`) stops the
/// keys of the page behind it.
const KEYS: &str = "NyxovApp && !KeyRecorder && !Modal";
/// Keys without a modifier work only outside a text field.
const PLAIN: &str = "NyxovApp && !KeyRecorder && !Modal && !Input";
/// The keys that press or move a focused control. While one has the focus
/// (`Control`), they do nothing else, whatever they are bound to.
const CONTROL_KEYS: [&str; 6] = ["space", "enter", "left", "right", "up", "down"];

/// `context` for `key`: the keys of a control leave it alone.
fn key_context(key: &str, context: &str) -> String {
    if CONTROL_KEYS.contains(&key) {
        format!("{context} && !Control")
    } else {
        context.to_string()
    }
}

/// Seek step of the arrow keys.
pub const SEEK_STEP: Duration = Duration::from_secs(5);

/// Inputs of the UI. `from_config` reads the real files; tests build it.
#[derive(Debug, Clone)]
pub struct AppOptions {
    /// `config.toml`. Settings and the wizard write it.
    pub config_path: PathBuf,
    /// The config as read at start. Defaults when the file is missing or bad.
    pub config: Config,
    /// No `config.toml` yet: show the first-launch wizard.
    pub first_launch: bool,
    /// The link hosts of Upload. Tests point them at a local server.
    pub share_hosts: nyxov_cloud::ShareHosts,
    pub session: Session,
    pub save_dir: PathBuf,
    /// Error text if `config.toml` could not be read.
    pub config_error: Option<String>,
    /// Save-clip hotkey, for the empty library hint.
    pub hotkey: String,
    pub socket: PathBuf,
    pub daemon_program: PathBuf,
    pub thumbs_dir: PathBuf,
    /// `ui.toml`. `None` keeps preferences in memory only (tests).
    pub prefs_path: Option<PathBuf>,
    pub prefs: Prefs,
    /// Poll the daemon and the clip folder. Off in tests.
    pub background: bool,
    /// Start the daemon: an update stopped the old one (see `restart_now`).
    pub start_daemon: bool,
    pub open: Option<PathBuf>,
    /// Calls of later starts of the app (`handover`).
    #[cfg(target_os = "linux")]
    pub handover: Option<async_channel::Receiver<crate::handover::Call>>,
    pub bench: Option<Duration>,
    /// `--bench-library`: measure the clip library and quit.
    pub bench_library: bool,
    /// How this copy was installed. It decides if the app updates itself.
    pub install: InstallKind,
    /// The release API root. `None` makes no request (tests).
    pub update_api: Option<String>,
    /// The key that signs releases: `update::UPDATE_KEY` (tests use their own).
    pub update_key: Vec<u8>,
}

impl AppOptions {
    pub fn from_config() -> Self {
        let path = config_path();
        let (config, config_error) = match Config::load(&path) {
            Ok(config) => (config, None),
            Err(e) => (Config::default(), Some(e.to_string())),
        };
        let prefs_path = prefs::path();
        let install = InstallKind::detect_here();
        // Flatpak updates the app, so it asks GitHub for nothing.
        let update_api = (install != InstallKind::Flatpak).then(|| update::API.to_string());
        Self {
            first_launch: crate::setup::is_first_launch(&path),
            config_path: path,
            share_hosts: nyxov_cloud::ShareHosts::default(),
            session: Session::detect(),
            save_dir: config.resolved_save_dir(),
            config_error,
            hotkey: config.hotkey.save_clip.clone(),
            config,
            socket: nyxov_core::ipc::socket_path(),
            daemon_program: crate::daemon::daemon_program(),
            thumbs_dir: crate::thumbs::cache_dir(),
            prefs: Prefs::load(&prefs_path),
            prefs_path: Some(prefs_path),
            background: true,
            start_daemon: false,
            open: None,
            #[cfg(target_os = "linux")]
            handover: None,
            bench: None,
            bench_library: false,
            install,
            update_api,
            update_key: update::UPDATE_KEY.to_vec(),
        }
    }
}

/// An in-app shortcut that Settings › Hotkeys rebinds. `ui.toml`
/// (`Prefs::shortcuts`) keeps the keys that differ from `key`.
pub struct Shortcut {
    /// The `ui.toml` id.
    pub id: &'static str,
    pub label: fn() -> &'static str,
    pub icon: Lucide,
    /// The default key in the GPUI form (`ctrl-s`).
    pub key: &'static str,
    action: fn() -> Box<dyn gpui_kit::Action>,
}

impl Shortcut {
    /// The key the user set, else the default.
    pub fn key_in<'a>(&'a self, keys: &'a BTreeMap<String, String>) -> &'a str {
        keys.get(self.id).map_or(self.key, String::as_str)
    }
}

const fn sc(
    id: &'static str,
    icon: Lucide,
    label: fn() -> &'static str,
    key: &'static str,
    action: fn() -> Box<dyn gpui_kit::Action>,
) -> Shortcut {
    Shortcut {
        id,
        label,
        icon,
        key,
        action,
    }
}

#[rustfmt::skip]
pub static SHORTCUTS: [Shortcut; 15] = [
    sc("play", Lucide::Play, || t("Play / Pause"), "space", || Box::new(TogglePlay)),
    sc("seek-back", Lucide::Rewind, || t("Seek back"), "left", || Box::new(SeekBack)),
    sc("seek-forward", Lucide::FastForward, || t("Seek forward"), "right", || Box::new(SeekForward)),
    sc("set-in", Lucide::ArrowRightToLine, || t("Set In"), "i", || Box::new(SetIn)),
    sc("set-out", Lucide::ArrowLeftToLine, || t("Set Out"), "o", || Box::new(SetOut)),
    sc("split", Lucide::Scissors, || t("Split clip"), "s", || Box::new(SplitAtPlayhead)),
    sc("prev-marker", Lucide::ChevronsLeft, || t("Previous marker"), "shift-n", || Box::new(PrevMarker)),
    sc("next-marker", Lucide::ChevronsRight, || t("Next marker"), "n", || Box::new(NextMarker)),
    sc("undo", Lucide::Undo2, || t("Undo"), "ctrl-z", || Box::new(UndoTrim)),
    sc("redo", Lucide::Redo2, || t("Redo"), "ctrl-shift-z", || Box::new(RedoTrim)),
    sc("save", Lucide::Save, || t("Save clip"), "ctrl-s", || Box::new(SaveClip)),
    sc("share", Lucide::Share2, || t("Save & Share"), "ctrl-u", || Box::new(OpenUpload)),
    sc("format", Lucide::FilePlay, || t("Toggle format"), "shift-f", || Box::new(ToggleFormat)),
    sc("cancel", Lucide::CircleX, || t("Cancel job"), "escape", || Box::new(Dismiss)),
    sc("help", Lucide::CircleQuestionMark, || t("Shortcuts help"), "?", || Box::new(ShowHelp)),
];

/// Register keys. The window content handles the actions. `shortcuts`
/// holds the rebound keys of `SHORTCUTS`.
pub fn bind_keys(shortcuts: &BTreeMap<String, String>, cx: &mut App) {
    let ctx = Some(KEYS);
    let plain = Some(PLAIN);
    // The interface size also changes behind a dialog.
    let zoom = Some("NyxovApp && !KeyRecorder");
    let control = key_context("up", PLAIN);
    let control = Some(control.as_str());
    cx.bind_keys([
        KeyBinding::new("k", TogglePlay, plain),
        KeyBinding::new("m", ToggleMute, plain),
        KeyBinding::new("j", SeekBack, plain),
        KeyBinding::new("l", SeekForward, plain),
        KeyBinding::new("up", SelectPrev, control),
        KeyBinding::new("down", SelectNext, control),
        KeyBinding::new("enter", OpenClip, control),
        KeyBinding::new("f", ToggleFullscreen, plain),
        KeyBinding::new("p", SaveFrame, plain),
        KeyBinding::new("f2", RenameClip, plain),
        KeyBinding::new("delete", DeleteClip, plain),
        KeyBinding::new("ctrl-a", SelectAll, plain),
        KeyBinding::new("ctrl-c", CopyClips, plain),
        KeyBinding::new("b", ToggleFavorite, plain),
        KeyBinding::new("shift-left", ExtendLeft, control),
        KeyBinding::new("shift-right", ExtendRight, control),
        KeyBinding::new("shift-up", ExtendUp, control),
        KeyBinding::new("shift-down", ExtendDown, control),
        KeyBinding::new("home", JumpStart, control),
        KeyBinding::new("end", JumpEnd, control),
        KeyBinding::new("pageup", PagePrev, control),
        KeyBinding::new("pagedown", PageNext, control),
        KeyBinding::new(",", FrameBack, plain),
        KeyBinding::new(".", FrameForward, plain),
        KeyBinding::new("x", RemovePart, plain),
        KeyBinding::new("ctrl-shift-s", OpenShrink, ctx),
        KeyBinding::new("ctrl-,", OpenSettings, ctx),
        KeyBinding::new("alt-1", MuteTrack1, ctx),
        KeyBinding::new("alt-2", MuteTrack2, ctx),
        KeyBinding::new("alt-3", MuteTrack3, ctx),
        KeyBinding::new("alt-4", MuteTrack4, ctx),
        KeyBinding::new("alt-5", MuteTrack5, ctx),
        KeyBinding::new("alt-6", MuteTrack6, ctx),
        KeyBinding::new("alt-7", MuteTrack7, ctx),
        KeyBinding::new("alt-8", MuteTrack8, ctx),
        KeyBinding::new("alt-9", MuteTrack9, ctx),
        KeyBinding::new("ctrl-f", FocusSearch, ctx),
        KeyBinding::new("[", PrevClip, plain),
        KeyBinding::new("]", NextClip, plain),
        KeyBinding::new("alt-left", PrevClip, ctx),
        KeyBinding::new("alt-right", NextClip, ctx),
        KeyBinding::new("ctrl-/", ShowHelp, ctx),
        KeyBinding::new("ctrl-=", ZoomIn, zoom),
        KeyBinding::new("ctrl-+", ZoomIn, zoom),
        KeyBinding::new("ctrl--", ZoomOut, zoom),
        KeyBinding::new("ctrl-0", ZoomReset, zoom),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("up", ListPrev, Some("PopoverContent && !Input")),
        KeyBinding::new("down", ListNext, Some("PopoverContent && !Input")),
        // Esc closes a dialog from its text fields too, and also when the
        // user moved "Cancel job" to another key.
        KeyBinding::new("escape", Dismiss, Some("NyxovApp && Modal && !KeyRecorder")),
    ]);
    let bindings: Vec<KeyBinding> = SHORTCUTS
        .iter()
        .filter_map(|s| {
            let key = s.key_in(shortcuts);
            // A key with Ctrl or Alt works in a text field too.
            let context = if key.contains("ctrl-") || key.contains("alt-") {
                KEYS
            } else {
                PLAIN
            };
            // Two shortcuts work in a dialog: "Cancel job" closes it, and
            // "Toggle format" changes the format of Save & Share.
            let context = match s.id {
                "cancel" => context.replace(" && !Modal", ""),
                "format" => context.replace("!Modal", "(!Modal || share-dialog)"),
                _ => context.to_string(),
            };
            let context = key_context(key, &context);
            let predicate = gpui_kit::KeyBindingContextPredicate::parse(&context)
                .ok()
                .map(std::rc::Rc::new);
            KeyBinding::load(key, (s.action)(), predicate, false, None, cx)
                .inspect_err(|e| log::warn!("shortcut {}: {e}", s.id))
                .ok()
        })
        .collect();
    cx.bind_keys(bindings);
}

/// `key` does something else than `action` in the app now, also as a key
/// that is not in `SHORTCUTS`.
pub fn key_in_use(key: &str, action: &dyn gpui_kit::Action, cx: &App) -> bool {
    let Ok(key) = gpui_kit::Keystroke::parse_with_os(key, cx.platform_info().os) else {
        return false;
    };
    cx.key_bindings().borrow().bindings().any(|b| {
        let name = b.action().name();
        name.starts_with("nyxov::")
            && name != action.name()
            && matches!(b.keystrokes(), [k] if *k.inner() == key)
    })
}

/// Bind the keys again after Settings changed a shortcut: the bindings of
/// other crates (text fields) stay.
pub fn rebind_keys(shortcuts: &BTreeMap<String, String>, cx: &mut App) {
    let keep: Vec<KeyBinding> = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|b| !b.action().name().starts_with("nyxov::"))
        .cloned()
        .collect();
    cx.clear_key_bindings();
    cx.bind_keys(keep);
    bind_keys(shortcuts, cx);
}

fn window_icon() -> Option<Arc<image::RgbaImage>> {
    let png = include_bytes!("../../../../assets/icons/hicolor/256x256.png");
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()
        .map(|img| Arc::new(img.to_rgba8()))
}

/// Install fonts, look and keys. Tests call it too.
pub fn init(opts: &AppOptions, cx: &mut App) {
    gpui_kit::init(cx);
    crate::fonts::register(cx);
    let p = &opts.prefs;
    Look::new(p.theme, p.ui_scale, p.accent_rgb(), p.tint_icons).apply(None, cx);
    bind_keys(&p.shortcuts, cx);
    cx.on_action(|_: &Quit, cx| cx.quit());
}

/// Window options of the main window. `custom_titlebar` (Linux) asks for
/// client-side decorations: the top bar then holds the window buttons.
/// On Windows it always does.
pub fn window_options(custom_titlebar: bool, cx: &App) -> WindowOptions {
    use tokens::size::*;
    let bounds = Bounds::centered(None, size(WINDOW_W, WINDOW_H), cx);
    let csd = cfg!(target_os = "linux") && custom_titlebar;
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Nyxov".into()),
            appears_transparent: cfg!(windows),
            ..Default::default()
        }),
        window_decorations: Some(if csd {
            WindowDecorations::Client
        } else {
            WindowDecorations::Server
        }),
        app_id: Some("io.github.spizganed.Nyxov".into()),
        window_min_size: Some(size(WINDOW_MIN_W, WINDOW_MIN_H)),
        icon: window_icon(),
        // GPUI caps an inactive window at about 30 fps. The stage asks for
        // frames only while a clip plays, and a clip must play at its own
        // rate when the user watches it with the focus elsewhere.
        inactive_frame_interval: None,
        ..Default::default()
    }
}

pub use nyxov_core::logger::startup_mark;

/// Run the GUI until the window closes.
pub fn run(opts: AppOptions) {
    let app = gpui_kit::application().with_assets(crate::assets::Assets);
    startup_mark("platform");
    app.run(move |cx| {
        startup_mark("gpui run");
        init(&opts, cx);
        startup_mark("init");
        let options = window_options(opts.prefs.custom_titlebar, cx);
        gpui_kit::open_window(options, cx, move |window, cx| {
            startup_mark("open_window");
            let app = cx.new(|cx| NyxovApp::new(opts, window, cx));
            startup_mark("NyxovApp::new");
            app
        })
        .detach_and_log_err(cx);
        // D-Bus can be slow, so the window does not wait for the answer.
        let less = (cx.background_executor()).spawn(async { crate::files::less_motion() });
        cx.spawn(async move |cx| {
            if less.await {
                cx.update(|cx| cx.set_reduce_motion(true));
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
}

/// The website and its FAQ (the FAQ sections the settings link to).
pub const SITE: &str = "https://spizganed.github.io/nyxov/";
pub const FAQ: &str = "https://spizganed.github.io/nyxov/faq.html";
pub const FAQ_ENCODER: &str = "https://spizganed.github.io/nyxov/faq.html#why-hardware-encoders-first-and-the-cpu-as-a-real-option";
pub const FAQ_FORMAT: &str =
    "https://spizganed.github.io/nyxov/faq.html#why-are-clips-mp4-and-recordings-mkv";
