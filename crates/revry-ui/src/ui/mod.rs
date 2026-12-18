//! Views. `RevryApp` is the window content: the top bar with the
//! navigation and the capture pills, and the page (library grid, the stage
//! with player, transport and the Edit, Export and Share steps, or settings).

mod app;
mod setup;
mod stage;
mod widgets;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::{
    App, AppContext, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowDecorations,
    WindowOptions, size,
};
use revry_core::config::{Config, config_path};

use crate::setup::Session;

pub use app::{Page, RevryApp, Screen};
pub use setup::{Mode, Setup, SetupEvent, SetupOptions};
pub use stage::{DeckTab, PlayStats, Stage, StageEvent, Step};

use crate::prefs::{self, Prefs};
use crate::tokens::{self, Look};
use crate::update::{self, InstallKind};

gpui_kit::actions!(
    revry,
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
        ThemeOled,
        ThemeDark,
        ThemeLight,
        /// Open the Shortcuts & Help dialog.
        ShowHelp,
        /// Start `revry-daemon`.
        StartDaemon,
        /// Pause the replay buffer.
        PauseDaemon,
        /// Resume the replay buffer.
        ResumeDaemon,
        /// Open the previous clip while in the clip editor/preview.
        PrevClip,
        /// Open the next clip while in the clip editor/preview.
        NextClip,
        /// Set the In point at the playhead.
        SetIn,
        /// Set the Out point at the playhead.
        SetOut,
        /// Split the kept part at the playhead.
        SplitAtPlayhead,
        /// Save the edit as a new file.
        SaveClip,
        /// Go to the Export step.
        OpenShrink,
        /// Go to the Share step and open the link popover.
        OpenUpload,
        /// Open the settings page.
        OpenSettings,
        /// Cancel the running save, shrink or upload, else close the popover
        /// or the message.
        Dismiss,
        /// Enter or leave full screen for the player.
        ToggleFullscreen,
        /// Switch the output format between MKV and MP4.
        ToggleFormat,
        ShowTrimTab,
        ShowAudioTab,
        /// Mute or unmute audio track 1 to 4.
        MuteTrack1,
        MuteTrack2,
        MuteTrack3,
        MuteTrack4,
        Quit,
    ]
);

/// Key context of the main view.
pub const CONTEXT: &str = "RevryApp";
/// Keys with a modifier work outside the hotkey recorder, which takes
/// every key itself (Esc cancels it).
const KEYS: &str = "RevryApp && !KeyRecorder";
/// Keys without a modifier work only outside a text field.
const PLAIN: &str = "RevryApp && !KeyRecorder && !Input";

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
    pub share_hosts: revry_cloud::ShareHosts,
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
    pub open: Option<PathBuf>,
    pub bench: Option<Duration>,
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
        Self {
            first_launch: crate::setup::is_first_launch(&path),
            config_path: path,
            share_hosts: revry_cloud::ShareHosts::default(),
            session: Session::detect(),
            save_dir: config.resolved_save_dir(),
            config_error,
            hotkey: config.hotkey.save_clip.clone(),
            config,
            socket: revry_core::ipc::socket_path(),
            daemon_program: crate::daemon::daemon_program(),
            thumbs_dir: crate::thumbs::cache_dir(),
            prefs: Prefs::load(&prefs_path),
            prefs_path: Some(prefs_path),
            background: true,
            open: None,
            bench: None,
            install: InstallKind::detect_here(),
            update_api: Some(update::API.to_string()),
            update_key: update::UPDATE_KEY.to_vec(),
        }
    }
}

/// Register keys. The window content handles the actions.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some(KEYS);
    let plain = Some(PLAIN);
    cx.bind_keys([
        KeyBinding::new("space", TogglePlay, plain),
        KeyBinding::new("k", TogglePlay, plain),
        KeyBinding::new("m", ToggleMute, plain),
        KeyBinding::new("left", SeekBack, plain),
        KeyBinding::new("j", SeekBack, plain),
        KeyBinding::new("right", SeekForward, plain),
        KeyBinding::new("l", SeekForward, plain),
        KeyBinding::new("up", SelectPrev, plain),
        KeyBinding::new("down", SelectNext, plain),
        KeyBinding::new("enter", OpenClip, plain),
        KeyBinding::new("i", SetIn, plain),
        KeyBinding::new("o", SetOut, plain),
        KeyBinding::new("s", SplitAtPlayhead, plain),
        KeyBinding::new("f", ToggleFullscreen, plain),
        KeyBinding::new("shift-f", ToggleFormat, plain),
        KeyBinding::new("f2", RenameClip, plain),
        KeyBinding::new("delete", DeleteClip, plain),
        KeyBinding::new("ctrl-a", SelectAll, plain),
        KeyBinding::new("escape", Dismiss, plain),
        KeyBinding::new("ctrl-s", SaveClip, ctx),
        KeyBinding::new("ctrl-shift-s", OpenShrink, ctx),
        KeyBinding::new("ctrl-u", OpenUpload, ctx),
        KeyBinding::new("ctrl-,", OpenSettings, ctx),
        KeyBinding::new("ctrl-1", ShowTrimTab, ctx),
        KeyBinding::new("ctrl-2", ShowAudioTab, ctx),
        KeyBinding::new("alt-1", MuteTrack1, ctx),
        KeyBinding::new("alt-2", MuteTrack2, ctx),
        KeyBinding::new("alt-3", MuteTrack3, ctx),
        KeyBinding::new("alt-4", MuteTrack4, ctx),
        KeyBinding::new("ctrl-f", FocusSearch, ctx),
        KeyBinding::new("[", PrevClip, plain),
        KeyBinding::new("]", NextClip, plain),
        KeyBinding::new("alt-left", PrevClip, ctx),
        KeyBinding::new("alt-right", NextClip, ctx),
        KeyBinding::new("?", ShowHelp, plain),
        KeyBinding::new("ctrl-/", ShowHelp, ctx),
        KeyBinding::new("ctrl-q", Quit, None),
    ]);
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
    crate::media::init();
    let p = &opts.prefs;
    Look::new(p.theme, p.ui_scale, p.accent_rgb(), p.tint_icons).apply(None, cx);
    bind_keys(cx);
    cx.on_action(|_: &Quit, cx| cx.quit());
}

/// Window options of the main window. `custom_titlebar` (Linux) asks for
/// client-side decorations: the top bar then holds the window buttons.
pub fn window_options(custom_titlebar: bool, cx: &App) -> WindowOptions {
    use tokens::size::*;
    let bounds = Bounds::centered(None, size(WINDOW_W, WINDOW_H), cx);
    let csd = cfg!(target_os = "linux") && custom_titlebar;
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Revry".into()),
            ..Default::default()
        }),
        window_decorations: Some(if csd {
            WindowDecorations::Client
        } else {
            WindowDecorations::Server
        }),
        app_id: Some("dev.revry.Revry".into()),
        window_min_size: Some(size(WINDOW_MIN_W, WINDOW_MIN_H)),
        icon: window_icon(),
        // GPUI caps an inactive window at about 30 fps. The stage asks for
        // frames only while a clip plays, and a clip must play at its own
        // rate when the user watches it with the focus elsewhere.
        inactive_frame_interval: None,
        ..Default::default()
    }
}

/// Run the GUI until the window closes.
pub fn run(opts: AppOptions) {
    gpui_kit::application()
        .with_assets(crate::assets::Assets)
        .run(move |cx| {
            init(&opts, cx);
            let options = window_options(opts.prefs.custom_titlebar, cx);
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| RevryApp::new(opts, window, cx))
            })
            .detach_and_log_err(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}
