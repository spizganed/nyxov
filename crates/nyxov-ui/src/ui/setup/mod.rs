//! The first-launch wizard and the settings page. Both edit one draft of
//! `config.toml`, so one entity holds the draft, the inputs, the shared
//! rows (monitor, apps, GPU, keys, sound) and the Pick Running App dialog.
//! `wizard.rs` and `settings.rs` lay the rows out.
//! The rules are pure functions in `crate::setup`.

mod settings;
mod wizard;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AppContext, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    NavigationDirection, ParentElement, PathPromptOptions, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, WindowAppearance, div,
};
use nyxov_core::gpu::PciGpu;
use nyxov_core::hotkey::Hotkey;
use nyxov_core::ipc::{self, DaemonInfo, HotkeyBackend};
use nyxov_core::{CaptureMode, Config, ContainerKind, CueSound};

use super::widgets::{
    Notices, Segment, error_line, keycap, modal, note, notice, segmented, setting_block,
    setting_row,
};
use crate::assets::Lucide;
use crate::i18n::{Language, t, tf};
use crate::prefs::CloseAction;
use crate::pwapps::{self, AudioApp, AudioSource};
use crate::running::{self, RunningApp, ScanRoots};
use crate::setup::{
    self, Category, GpuReport, Mods, Session, Step, generation_label, vendor_label,
};
use crate::tokens::{Look, ThemeName, UiScale, size, space, text};
use crate::update::{InstallKind, UpdateMode, UpdateState};

/// How often the list of apps that play sound refreshes.
const APPS_POLL: Duration = Duration::from_secs(2);

/// Which layout the entity shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Wizard(Step),
    Settings(Category),
}

/// Events for `NyxovApp`.
#[derive(Debug, Clone, PartialEq)]
pub enum SetupEvent {
    /// `config.toml` was written. `finish` is true when the wizard ended.
    Saved { config: Box<Config>, finish: bool },
    /// Leave the settings page.
    Close,
    /// Change the theme (App & Appearance). `ui.toml` keeps it.
    Look(ThemeName),
    /// Change the interface size. `ui.toml` keeps it.
    Scale(UiScale),
    /// Change the display language. `ui.toml` keeps it.
    Language(Language),
    /// The accent colour, `#RRGGBB`. `ui.toml` keeps it.
    Accent(String),
    /// Tint the app and tray icons with the accent. `ui.toml` keeps it.
    TintIcons(bool),
    /// Linux: draw the title bar in the window. `ui.toml` keeps it.
    CustomTitlebar(bool),
    /// The rebound in-app shortcuts (`Prefs::shortcuts`). `ui.toml` keeps them.
    Shortcuts(BTreeMap<String, String>),
    /// The user chose "Don't show again" for a notice. `ui.toml` keeps the
    /// ids (`Prefs::hidden_notices`).
    HiddenNotices(Vec<String>),
    /// Reset category of App & Appearance: those `ui.toml` values go back
    /// to the defaults. The app sends them back with `set_prefs`.
    ResetApp,
    /// Reset all settings: `ui.toml` too (the draft resets and saves itself).
    ResetAll,
    /// Open the wizard again (from Settings).
    RunWizard,
    /// The user chose what the app does about updates. `ui.toml` keeps it.
    Updates(UpdateMode),
    /// The user turned "Start with system" on or off. `ui.toml` keeps it.
    StartWithSystem(bool),
    /// The user changed what happens when closing the window. `ui.toml` keeps it.
    CloseAction(Option<CloseAction>),
    /// The user selected a microphone device. `ui.toml` keeps it.
    MicDevice(Option<String>),
    /// Ask the daemon to open the Wayland GlobalShortcuts picker.
    ConfigureShortcuts,
    /// Check for a new release now.
    CheckUpdate,
    /// Download and install the release that was found.
    InstallUpdate,
    /// Start the new version.
    Restart,
}

/// Inputs of the setup pages. Tests build it.
#[derive(Debug, Clone)]
pub struct SetupOptions {
    pub config_path: PathBuf,
    /// `nyxov-daemon`, for the save sound preview (`--play-cue`).
    pub daemon_program: PathBuf,
    pub session: Session,
    /// Probe the GPU and poll PipeWire. Off in tests.
    pub background: bool,
    pub install: InstallKind,
    /// The update mode and state when the page opens. The app pushes
    /// changes after that.
    pub updates: UpdateMode,
    pub update: UpdateState,
    /// The "Start with system" preference when the page opens.
    pub start_with_system: bool,
    /// What happens when the window close button is clicked.
    pub close_action: Option<CloseAction>,
    /// Preferred microphone device name.
    pub mic_device: Option<String>,
    /// Display language preference.
    pub language: Language,
    pub accent: String,
    pub tint_icons: bool,
    pub custom_titlebar: bool,
    pub shortcuts: BTreeMap<String, String>,
    /// Ids of the notices the user hid for good.
    pub hidden_notices: Vec<String>,
}

/// The hotkey a row edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HotkeyField {
    Save,
    ToggleBuffer,
    ToggleRecording,
}

impl HotkeyField {
    fn key_mut(self, h: &mut nyxov_core::config::HotkeyConfig) -> &mut String {
        match self {
            Self::Save => &mut h.save_clip,
            Self::ToggleBuffer => &mut h.toggle_buffer,
            Self::ToggleRecording => &mut h.toggle_recording,
        }
    }

    fn key(self, h: &nyxov_core::config::HotkeyConfig) -> &String {
        match self {
            Self::Save => &h.save_clip,
            Self::ToggleBuffer => &h.toggle_buffer,
            Self::ToggleRecording => &h.toggle_recording,
        }
    }

    fn change_id(self) -> &'static str {
        match self {
            Self::Save => "change-key",
            Self::ToggleBuffer => "change-key-buffer",
            Self::ToggleRecording => "change-key-record",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Gpu {
    Unknown,
    Probing,
    Ready(Box<GpuReport>),
}

#[derive(Debug, Clone, PartialEq)]
enum Apps {
    Loading,
    Ready(Vec<AudioApp>),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Sources {
    Loading,
    Ready(Vec<AudioSource>),
    Failed(String),
}

/// What the Pick Running App dialog adds to: the allowlist of Specific
/// apps, or the excluded audio apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickTarget {
    Capture,
    Exclude,
}

/// The key the recorder waits for: a daemon hotkey, or an in-app shortcut
/// (index into `ui::SHORTCUTS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyTarget {
    Daemon(HotkeyField),
    App(usize),
}

/// A destructive action that waits for its confirm dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Confirm {
    ResetAll,
    /// Remove the AppImage at this path (Linux).
    #[cfg_attr(windows, allow(dead_code))]
    Uninstall(PathBuf),
}

/// The apps in the "Pick a running app" list.
#[derive(Debug, Clone, PartialEq)]
enum Running {
    Loading,
    Ready(Vec<RunningApp>),
}

/// Output of `nyxov doctor` in Settings › System & About.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Diagnostics {
    Idle,
    Running,
    Ready(String),
    Failed(String),
}

/// The number fields of the Advanced drawer of Recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Num {
    Quality,
    Bitrate,
    BFrames,
    Gop,
    /// Custom replay length, shown under Replay length.
    Buffer,
    /// Custom frame rate, shown under Frame rate.
    Fps,
}

impl Num {
    const ALL: [Self; 6] = [
        Self::Quality,
        Self::Bitrate,
        Self::BFrames,
        Self::Gop,
        Self::Buffer,
        Self::Fps,
    ];

    /// True for the fields in the Advanced drawer.
    fn advanced(self) -> bool {
        !matches!(self, Self::Buffer | Self::Fps)
    }

    /// Read the field text. Empty means "use the profile value".
    fn parse(self, text: &str) -> Result<Option<u32>, String> {
        if self != Self::Buffer {
            return parse_num(text, self.range());
        }
        let t = text.trim();
        if t.is_empty() {
            return Ok(None);
        }
        let (lo, hi) = self.range();
        match setup::parse_length(t) {
            Some(v) if (lo..=hi).contains(&v) => Ok(Some(v)),
            _ => Err(crate::i18n::t("Enter 5 s to 30 min as seconds (90) or minutes and seconds (1:30), or leave it empty.").into()),
        }
    }
    fn range(self) -> (u32, u32) {
        match self {
            Self::Quality => setup::QUALITY_RANGE,
            Self::Bitrate => setup::BITRATE_RANGE,
            Self::BFrames => (0, setup::BFRAMES_MAX),
            Self::Gop => setup::GOP_RANGE,
            Self::Buffer => setup::BUFFER_RANGE,
            Self::Fps => setup::FPS_RANGE,
        }
    }

    fn get(self, c: &Config) -> Option<u32> {
        match self {
            Self::Quality => c.encode.quality,
            Self::Bitrate => c.encode.bitrate_kbps,
            Self::BFrames => c.encode.b_frames,
            Self::Gop => c.encode.keyframe_interval_sec,
            Self::Buffer => c.buffer_seconds,
            Self::Fps => c.encode.fps,
        }
    }

    fn set(self, c: &mut Config, v: Option<u32>) {
        match self {
            Self::Quality => c.encode.quality = v,
            Self::Bitrate => c.encode.bitrate_kbps = v,
            Self::BFrames => c.encode.b_frames = v,
            Self::Gop => c.encode.keyframe_interval_sec = v,
            Self::Buffer => c.buffer_seconds = v,
            Self::Fps => c.encode.fps = v,
        }
    }
}

/// Parse a number field. Empty means "use the profile value".
fn parse_num(text: &str, (lo, hi): (u32, u32)) -> Result<Option<u32>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<u32>() {
        Ok(v) if (lo..=hi).contains(&v) => Ok(Some(v)),
        _ => Err(crate::i18n::tf(
            "Enter a whole number from {0} to {1}, or leave it empty.",
            &[&lo, &hi],
        )),
    }
}

struct NumField {
    input: Entity<InputState>,
    /// The parse error of the text. Shown after the field loses focus or
    /// on Save.
    error: Option<String>,
    shown: bool,
}

#[derive(Default)]
struct Inputs {
    /// "Add by process name" of the Pick Running App dialog.
    app: Option<Entity<InputState>>,
    /// The filter of the Pick Running App dialog.
    filter: Option<Entity<InputState>>,
    /// The `#RRGGBB` field of the accent.
    accent: Option<Entity<InputState>>,
    dir: Option<Entity<InputState>>,
    cue_volume: Option<Entity<SliderState>>,
    nums: Vec<(Num, NumField)>,
    /// The free-text `[debug]` keys of Troubleshooting, by key name.
    debug_text: Vec<(&'static str, Entity<InputState>)>,
}

/// The free-text `[debug]` keys.
const DEBUG_TEXT: [&str; 3] = ["nvenc", "opus", "prio"];

fn debug_text<'a>(d: &'a mut nyxov_core::config::DebugConfig, key: &str) -> &'a mut Option<String> {
    match key {
        "nvenc" => &mut d.nvenc,
        "opus" => &mut d.opus,
        _ => &mut d.prio,
    }
}

pub struct Setup {
    mode: Mode,
    opts: SetupOptions,
    /// The config on disk.
    saved: Config,
    draft: Config,
    look: ThemeName,
    language: Language,
    language_picker_open: bool,
    encoder_picker_open: bool,
    updates: UpdateMode,
    update: UpdateState,
    start_with_system: bool,
    close_action: Option<CloseAction>,
    mic_device: Option<String>,
    accent: String,
    tint_icons: bool,
    custom_titlebar: bool,
    shortcuts: BTreeMap<String, String>,
    notices: Notices,
    gpu: Gpu,
    /// The GPUs of this PC, for the GPU selector.
    gpus: Vec<PciGpu>,
    info: Option<DaemonInfo>,
    daemon_running: bool,
    apps: Apps,
    sources: Sources,
    mic_error: Option<String>,
    /// The open Pick Running App dialog.
    picker: Option<PickTarget>,
    running: Running,
    /// Scans `/proc` while the picker is open. Dropping it stops the scan.
    scan_task: Option<Task<()>>,
    inputs: Inputs,
    /// The user picked Custom for the replay length or the frame rate. The
    /// field stays while the value equals a preset.
    custom_buffer: bool,
    custom_fps: bool,
    /// Set when the draft changed outside the inputs (Recommended,
    /// Discard). The next render writes the draft into the inputs.
    sync_inputs: bool,
    /// Empty the app field after an Add.
    clear_app_input: bool,
    app_error: Option<&'static str>,
    recording_key: Option<KeyTarget>,
    key_error: Option<&'static str>,
    key_focus: FocusHandle,
    cue_error: Option<String>,
    diagnostics: Diagnostics,
    diagnostics_copied: bool,
    diagnostics_saved: Option<String>,
    diagnostics_busy: bool,
    diagnostics_error: Option<String>,
    diagnostics_task: Option<Task<()>>,
    confirm: Option<Confirm>,
    #[cfg_attr(windows, allow(dead_code))]
    uninstall_error: Option<String>,
    save_error: Option<String>,
    /// The Advanced Encoder drawer is open.
    advanced: bool,
    /// The Troubleshooting group is open.
    troubleshooting: bool,
    /// Counter that keys the reveal of the step or category body.
    page_seq: usize,
    /// The wizard went to an earlier step: its card slides in from the left.
    page_back: bool,
    /// First launch: the next render picks the theme from the system
    /// light or dark mode.
    detect_look: bool,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<SetupEvent> for Setup {}

impl Setup {
    pub fn new(
        mode: Mode,
        config: Config,
        look: ThemeName,
        opts: SetupOptions,
        info: Option<DaemonInfo>,
        daemon_running: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut tasks = Vec::new();
        let gpu = match &info {
            Some(i) => Gpu::Ready(Box::new(GpuReport::from(i))),
            // The wizard runs before the daemon, so it probes by itself.
            // The settings page does not: a clip may play on the GPU.
            None if opts.background && matches!(mode, Mode::Wizard(_)) => {
                tasks.push(cx.spawn(async move |this, cx| {
                    let report = cx
                        .background_executor()
                        .spawn(async move { setup::probe_gpu() })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.gpu == Gpu::Probing {
                            this.gpu = Gpu::Ready(Box::new(report));
                            cx.notify();
                        }
                    });
                }));
                Gpu::Probing
            }
            None => Gpu::Unknown,
        };
        if opts.background {
            // Reads sysfs (DXGI on Windows): no encoder opens.
            tasks.push(cx.spawn(async move |this, cx| {
                let gpus = cx
                    .background_executor()
                    .spawn(async move { nyxov_core::gpu::probe_system() })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.gpus = gpus;
                    cx.notify();
                });
            }));
            tasks.push(cx.spawn(async move |this, cx| {
                loop {
                    let Ok(split) = this.read_with(cx, |this, _| this.draft.audio_split) else {
                        return;
                    };
                    let result = cx
                        .background_executor()
                        .spawn(async move { pwapps::detect_all(split) })
                        .await;
                    let alive = this.update(cx, |this, cx| {
                        let (apps, sources) = match result {
                            Ok((a, s)) => (Apps::Ready(a), Sources::Ready(s)),
                            Err(e) => (Apps::Failed(e.clone()), Sources::Failed(e)),
                        };
                        let mut changed = false;
                        if this.apps != apps {
                            this.apps = apps;
                            changed = true;
                        }
                        if this.sources != sources {
                            this.sources = sources;
                            changed = true;
                        }
                        if changed {
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        return;
                    }
                    cx.background_executor().timer(APPS_POLL).await;
                }
            }));
        }
        let detect_look = opts.background
            && matches!(mode, Mode::Wizard(_))
            && setup::is_first_launch(&opts.config_path);
        Self {
            mode,
            saved: config.clone(),
            draft: config,
            look,
            language: opts.language,
            language_picker_open: false,
            encoder_picker_open: false,
            updates: opts.updates,
            update: opts.update.clone(),
            start_with_system: opts.start_with_system,
            close_action: opts.close_action,
            mic_device: opts.mic_device.clone(),
            accent: opts.accent.clone(),
            tint_icons: opts.tint_icons,
            custom_titlebar: opts.custom_titlebar,
            shortcuts: opts.shortcuts.clone(),
            notices: Notices::new(opts.hidden_notices.clone()),
            gpu,
            gpus: Vec::new(),
            info,
            daemon_running,
            apps: if opts.background {
                Apps::Loading
            } else {
                Apps::Ready(Vec::new())
            },
            sources: if opts.background {
                Sources::Loading
            } else {
                Sources::Ready(Vec::new())
            },
            mic_error: None,
            picker: None,
            running: Running::Loading,
            scan_task: None,
            inputs: Inputs::default(),
            custom_buffer: false,
            custom_fps: false,
            sync_inputs: false,
            clear_app_input: false,
            app_error: None,
            recording_key: None,
            key_error: None,
            key_focus: cx.focus_handle(),
            cue_error: None,
            diagnostics: Diagnostics::Idle,
            diagnostics_copied: false,
            diagnostics_saved: None,
            diagnostics_busy: false,
            diagnostics_error: None,
            diagnostics_task: None,
            confirm: None,
            uninstall_error: None,
            save_error: None,
            advanced: false,
            troubleshooting: false,
            page_seq: 0,
            page_back: false,
            detect_look,
            focus: cx.focus_handle(),
            _subs: Vec::new(),
            _tasks: tasks,
            opts,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn draft(&self) -> &Config {
        &self.draft
    }

    /// True when the draft differs from the file, or a field holds text
    /// that is not a value yet. Save then shows the error.
    pub fn is_dirty(&self) -> bool {
        self.draft != self.saved || self.inputs.nums.iter().any(|(_, f)| f.error.is_some())
    }

    /// Escape closes an open dialog (Pick Running App, a confirm) first.
    /// True when it did.
    pub fn dismiss_confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.picker.is_some() || self.confirm.is_some();
        if open {
            self.close_picker(cx);
            self.confirm = None;
            cx.notify();
        }
        open
    }

    /// The app changed `ui.toml` (a reset): show its values.
    pub fn set_prefs(&mut self, prefs: &crate::prefs::Prefs, cx: &mut Context<Self>) {
        self.look = prefs.theme;
        self.language = prefs.language;
        self.updates = prefs.updates;
        self.start_with_system = prefs.start_with_system;
        self.close_action = prefs.close_action;
        self.accent = prefs.accent.clone();
        self.tint_icons = prefs.tint_icons;
        self.custom_titlebar = prefs.custom_titlebar;
        self.shortcuts = prefs.shortcuts.clone();
        self.notices.set_hidden(prefs.hidden_notices.clone());
        self.sync_inputs = true;
        cx.notify();
    }

    pub fn is_recording_key(&self) -> bool {
        self.recording_key.is_some()
    }

    /// Facts from the daemon (`Info`). They replace the UI probe.
    pub fn set_info(&mut self, info: Option<DaemonInfo>, cx: &mut Context<Self>) {
        if let Some(i) = &info {
            self.gpu = Gpu::Ready(Box::new(GpuReport::from(i)));
        }
        self.info = info;
        cx.notify();
    }

    /// Set the GPU facts directly (tests and screenshots).
    pub fn set_gpu(&mut self, report: GpuReport, cx: &mut Context<Self>) {
        self.gpu = Gpu::Ready(Box::new(report));
        cx.notify();
    }

    /// Set the GPUs of the selector (tests and screenshots).
    pub fn set_gpus(&mut self, gpus: Vec<PciGpu>, cx: &mut Context<Self>) {
        self.gpus = gpus;
        cx.notify();
    }

    /// Set the apps that play sound (tests).
    pub fn set_apps(&mut self, apps: Vec<AudioApp>, cx: &mut Context<Self>) {
        self.apps = Apps::Ready(apps);
        cx.notify();
    }

    /// Set the microphone sources (tests).
    pub fn set_sources(&mut self, sources: Vec<AudioSource>, cx: &mut Context<Self>) {
        self.sources = Sources::Ready(sources);
        cx.notify();
    }

    fn select_mic(&mut self, source: AudioSource, cx: &mut Context<Self>) {
        self.mic_error = None;
        self.mic_device = Some(source.name.clone());
        if let Sources::Ready(list) = &mut self.sources {
            for s in list.iter_mut() {
                s.is_default = s.name == source.name;
            }
        }
        cx.emit(SetupEvent::MicDevice(Some(source.name.clone())));
        if self.opts.background {
            let target = source.clone();
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { pwapps::set_default_source(&target) })
                    .await;
                if let Err(e) = res {
                    let _ = this.update(cx, |this, cx| {
                        this.mic_error = Some(e);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// Set the running apps of the picker (tests).
    pub fn set_running(&mut self, apps: Vec<RunningApp>, cx: &mut Context<Self>) {
        self.running = Running::Ready(apps);
        cx.notify();
    }

    /// Open the Pick Running App dialog for `target`. While it is open, a
    /// task scans `/proc` at once and every `APPS_POLL`.
    pub fn open_picker(&mut self, target: PickTarget, cx: &mut Context<Self>) {
        self.picker = Some(target);
        self.app_error = None;
        self.running = Running::Loading;
        self.start_scan(cx);
        cx.notify();
    }

    pub fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.picker = None;
        self.scan_task = None;
        self.app_error = None;
        self.clear_app_input = true;
        cx.notify();
    }

    fn start_scan(&mut self, cx: &mut Context<Self>) {
        if !self.opts.background {
            return;
        }
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(audio) = this.read_with(cx, |this, _| match &this.apps {
                    Apps::Ready(list) => list.clone(),
                    _ => Vec::new(),
                }) else {
                    return;
                };
                let list = cx
                    .background_executor()
                    .spawn(async move { running::scan(&ScanRoots::system(), &audio) })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    let list = Running::Ready(list);
                    if this.running != list {
                        this.running = list;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
                cx.background_executor().timer(APPS_POLL).await;
            }
        }));
    }

    pub fn set_daemon_running(&mut self, running: bool, cx: &mut Context<Self>) {
        if self.daemon_running != running {
            self.daemon_running = running;
            cx.notify();
        }
    }

    pub fn set_look(&mut self, look: ThemeName, cx: &mut Context<Self>) {
        self.look = look;
        cx.notify();
    }

    pub fn set_language(
        &mut self,
        language: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.language = language;
        // Placeholders are set when the fields are made: set them again.
        if let Some(input) = &self.inputs.app {
            input.update(cx, |s, cx| {
                s.set_placeholder(crate::i18n::t("Process name, e.g. cs2"), window, cx)
            });
        }
        if let Some(input) = &self.inputs.filter {
            input.update(cx, |s, cx| {
                s.set_placeholder(crate::i18n::t("Filter running apps"), window, cx)
            });
        }
        cx.notify();
    }

    pub(super) fn set_language_picker_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.language_picker_open != open {
            self.language_picker_open = open;
            cx.notify();
        }
    }

    pub(super) fn set_encoder_picker_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.encoder_picker_open != open {
            self.encoder_picker_open = open;
            cx.notify();
        }
    }

    pub fn set_updates(&mut self, mode: UpdateMode, cx: &mut Context<Self>) {
        self.updates = mode;
        cx.notify();
    }

    pub fn set_update(&mut self, state: UpdateState, cx: &mut Context<Self>) {
        self.update = state;
        cx.notify();
    }

    /// Show another settings category or wizard step.
    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.page_back = matches!(
                (self.mode, mode),
                (Mode::Wizard(from), Mode::Wizard(to)) if to.index() < from.index()
            );
            self.mode = mode;
            self.page_seq += 1;
            self.recording_key = None;
            cx.notify();
        }
    }

    pub(super) fn run_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.diagnostics = Diagnostics::Running;
        self.diagnostics_copied = false;
        self.diagnostics_error = None;
        self.diagnostics_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::daemon::run_doctor(false) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.diagnostics = match result {
                    Ok(out) => Diagnostics::Ready(out),
                    Err(e) => Diagnostics::Failed(e),
                };
                this.diagnostics_task = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Run the full report in the background, then copy it (`save` false)
    /// or write it to `nyxov-report-<date>.txt` next to the clips (or in
    /// Downloads when that folder is missing).
    pub(super) fn export_report(&mut self, save: bool, cx: &mut Context<Self>) {
        if self.diagnostics_busy {
            return;
        }
        self.diagnostics_busy = true;
        self.diagnostics_copied = false;
        self.diagnostics_saved = None;
        self.diagnostics_error = None;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let text = crate::daemon::run_doctor(true)?;
                    if !save {
                        return Ok((text, None));
                    }
                    let clips = Config::load(&nyxov_core::config::config_path())
                        .unwrap_or_default()
                        .resolved_save_dir();
                    let dir = if clips.is_dir() {
                        clips
                    } else {
                        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                            .map(|h| PathBuf::from(h).join("Downloads"))
                            .unwrap_or_default()
                    };
                    let name = format!(
                        "nyxov-report-{}.txt",
                        jiff::ZonedDateTime::now().strftime("%Y-%m-%d")
                    );
                    let path = dir.join(name);
                    std::fs::write(&path, &text)
                        .map_err(|e| tf("Cannot save the report: {0}", &[&e]))?;
                    Ok((text, Some(path)))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.diagnostics_busy = false;
                match res {
                    Ok((text, None)) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        this.diagnostics_copied = true;
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs(2)).await;
                            let _ = this.update(cx, |this, cx| {
                                this.diagnostics_copied = false;
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    Ok((_, Some(path))) => {
                        this.diagnostics_saved =
                            Some(tf("Report saved to {0}", &[&path.display()]));
                    }
                    Err(e) => this.diagnostics_error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_logs_folder(&mut self, cx: &mut Context<Self>) {
        self.diagnostics_error = None;
        let dir = nyxov_core::config::state_dir();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::files::open_folder(&dir) })
                .await;
            if let Err(e) = res {
                let _ = this.update(cx, |this, cx| {
                    this.diagnostics_error = Some(e);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Remove the AppImage and what it wrote, then quit. An error stays
    /// on the page.
    #[cfg(not(target_os = "windows"))]
    pub(super) fn uninstall(&mut self, image: PathBuf, cx: &mut Context<Self>) {
        self.confirm = None;
        self.uninstall_error = None;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::autostart::uninstall(&image) })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(()) => cx.quit(),
                Err(e) => {
                    this.uninstall_error = Some(tf("Cannot remove Nyxov: {0}", &[&e]));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Config)) {
        f(&mut self.draft);
        self.save_error = None;
        cx.notify();
    }

    fn field_mut(&mut self, num: Num) -> Option<&mut NumField> {
        self.inputs
            .nums
            .iter_mut()
            .find(|(n, _)| *n == num)
            .map(|(_, f)| f)
    }

    /// Show the field of Custom, filled with `current`, and focus it.
    fn pick_custom(&mut self, num: Num, current: u32, window: &mut Window, cx: &mut Context<Self>) {
        match num {
            Num::Buffer => self.custom_buffer = true,
            Num::Fps => self.custom_fps = true,
            _ => {}
        }
        if let Some(field) = self.field_mut(num) {
            field.error = None;
            field.shown = false;
            let input = field.input.clone();
            input.update(cx, |s, cx| {
                s.set_value(current.to_string(), window, cx);
                s.select_all(window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// A preset replaces the custom field: drop its error and text.
    fn leave_custom(&mut self, num: Num) {
        match num {
            Num::Buffer => self.custom_buffer = false,
            Num::Fps => self.custom_fps = false,
            _ => {}
        }
        if let Some(field) = self.field_mut(num) {
            field.error = None;
            field.shown = false;
        }
        self.sync_inputs = true;
    }

    /// The profile that the Recommended values come from.
    fn recommended(&self) -> Option<&nyxov_core::GpuProfile> {
        match &self.gpu {
            Gpu::Ready(r) => r.recommended.as_ref(),
            _ => None,
        }
    }

    /// Reset category: the draft values of a daemon tab (the in-app
    /// shortcuts of Clips & Hotkeys apply at once), or the `ui.toml` values
    /// of App & Appearance.
    pub(super) fn reset_recommended(&mut self, category: Category, cx: &mut Context<Self>) {
        match category {
            Category::App => return cx.emit(SetupEvent::ResetApp),
            Category::Clips if !self.shortcuts.is_empty() => {
                self.shortcuts.clear();
                cx.emit(SetupEvent::Shortcuts(BTreeMap::new()));
            }
            _ => {}
        }
        setup::reset_recommended(category, &mut self.draft);
        self.reset_fields(cx);
    }

    /// Reset all settings: the draft (the clip folder stays) is saved at
    /// once, and the app resets `ui.toml`.
    pub(super) fn reset_all(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        self.draft = setup::reset_all(&self.draft);
        self.reset_fields(cx);
        cx.emit(SetupEvent::ResetAll);
        self.save(false, cx);
    }

    /// The draft changed under the fields: drop their errors and write the
    /// draft into them.
    fn reset_fields(&mut self, cx: &mut Context<Self>) {
        self.custom_buffer = false;
        self.custom_fps = false;
        for (_, f) in &mut self.inputs.nums {
            f.error = None;
            f.shown = false;
        }
        self.sync_inputs = true;
        self.save_error = None;
        cx.notify();
    }

    /// Make the text fields. They need a window, so the first render
    /// makes them.
    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inputs.app.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(crate::i18n::t("Process name, e.g. cs2"))
            });
            self._subs.push(
                cx.subscribe(&input, |this, _, ev: &InputEvent, cx| match ev {
                    InputEvent::PressEnter { .. } => this.add_app(cx),
                    InputEvent::Change if this.app_error.take().is_some() => cx.notify(),
                    _ => {}
                }),
            );
            self.inputs.app = Some(input);
        }
        if self.inputs.filter.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(crate::i18n::t("Filter running apps"))
            });
            self._subs
                .push(cx.subscribe(&input, |_, _, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        cx.notify();
                    }
                }));
            self.inputs.filter = Some(input);
        }
        if self.inputs.accent.is_none() {
            let value = self.accent.clone();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("#E53935")
                    .default_value(value)
            });
            self._subs
                .push(cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        let text = input.read(cx).value().trim().to_string();
                        // A half-typed colour waits; a valid one applies at once.
                        if let Some(rgb) = crate::tokens::parse_hex(&text) {
                            this.set_accent(format!("#{rgb:06X}"), false, cx);
                        }
                    }
                }));
            self.inputs.accent = Some(input);
        }
        if self.inputs.dir.is_none() {
            let value = self.draft.save_dir.display().to_string();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("~/Videos/Nyxov")
                    .default_value(value)
            });
            self._subs
                .push(cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        let text = input.read(cx).value().trim().to_string();
                        this.edit(cx, |c| c.save_dir = PathBuf::from(text));
                    }
                }));
            self.inputs.dir = Some(input);
        }
        if self.inputs.debug_text.is_empty() {
            for key in DEBUG_TEXT {
                let value = debug_text(&mut self.draft.debug, key)
                    .clone()
                    .unwrap_or_default();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("key=value,key=value")
                        .default_value(value)
                });
                self._subs.push(
                    cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                        if let InputEvent::Change = ev {
                            let text = input.read(cx).value().trim().to_string();
                            this.edit(cx, |c| {
                                *debug_text(&mut c.debug, key) = (!text.is_empty()).then_some(text)
                            });
                        }
                    }),
                );
                self.inputs.debug_text.push((key, input));
            }
        }
        if self.inputs.cue_volume.is_none() {
            let volume = f32::from(self.draft.cue_volume);
            let slider = cx.new(|_| {
                SliderState::new()
                    .min(0.0)
                    .max(100.0)
                    .step(1.0)
                    .default_value(volume)
            });
            self._subs
                .push(cx.subscribe(&slider, |this, _, ev: &SliderEvent, cx| {
                    let (SliderEvent::Change(v) | SliderEvent::Release(v)) = ev;
                    let volume = v.start().round() as u8;
                    this.edit(cx, |c| c.cue_volume = volume);
                }));
            self.inputs.cue_volume = Some(slider);
        }
        if self.inputs.nums.is_empty() {
            for num in Num::ALL {
                let value = num
                    .get(&self.draft)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                self._subs.push(
                    cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                        let text = input.read(cx).value().to_string();
                        let parsed = num.parse(&text);
                        let Some((_, field)) = this.inputs.nums.iter_mut().find(|(n, _)| *n == num)
                        else {
                            return;
                        };
                        match ev {
                            InputEvent::Change => match parsed {
                                Ok(v) => {
                                    field.error = None;
                                    field.shown = false;
                                    this.edit(cx, |c| num.set(c, v));
                                }
                                Err(e) => {
                                    field.error = Some(e);
                                    cx.notify();
                                }
                            },
                            InputEvent::Blur => {
                                field.shown = field.error.is_some();
                                cx.notify();
                            }
                            _ => {}
                        }
                    }),
                );
                self.inputs.nums.push((
                    num,
                    NumField {
                        input,
                        error: None,
                        shown: false,
                    },
                ));
            }
        }
        if std::mem::take(&mut self.clear_app_input)
            && let Some(app) = &self.inputs.app
        {
            app.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if std::mem::take(&mut self.sync_inputs) {
            if let Some(accent) = &self.inputs.accent {
                let value = self.accent.clone();
                accent.update(cx, |s, cx| s.set_value(value, window, cx));
            }
            if let Some(dir) = &self.inputs.dir {
                let value = self.draft.save_dir.display().to_string();
                dir.update(cx, |s, cx| s.set_value(value, window, cx));
            }
            if let Some(slider) = &self.inputs.cue_volume {
                let volume = f32::from(self.draft.cue_volume);
                slider.update(cx, |s, cx| s.set_value(volume, window, cx));
            }
            for (key, input) in &self.inputs.debug_text {
                let value = debug_text(&mut self.draft.debug, key)
                    .clone()
                    .unwrap_or_default();
                input.update(cx, |s, cx| s.set_value(value, window, cx));
            }
            for (num, field) in &self.inputs.nums {
                let value = num
                    .get(&self.draft)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                field
                    .input
                    .update(cx, |s, cx| s.set_value(value, window, cx));
            }
        }
    }

    /// The list the open dialog adds to, else the allowlist.
    fn pick_list(c: &mut Config, target: PickTarget) -> Option<&mut Vec<String>> {
        match (target, &mut c.capture) {
            (PickTarget::Exclude, _) => Some(&mut c.audio_exclude),
            (PickTarget::Capture, CaptureMode::Allowlist { apps }) => Some(apps),
            _ => None,
        }
    }

    /// Add the name of the "Add by process name" field.
    fn add_app(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.inputs.app.clone() else {
            return;
        };
        let name = input.read(cx).value().to_string();
        let target = self.picker.unwrap_or(PickTarget::Capture);
        let Some(list) = Self::pick_list(&mut self.draft, target) else {
            return;
        };
        match setup::add_app(list, &name) {
            Ok(()) => {
                self.app_error = None;
                self.clear_app_input = true;
            }
            Err(e) => self.app_error = Some(e),
        }
        self.save_error = None;
        cx.notify();
    }

    /// Add an app of the dialog list. The list shows it as added.
    fn pick_app(&mut self, target: PickTarget, name: &str, cx: &mut Context<Self>) {
        self.app_error = None;
        self.edit(cx, |c| {
            if let Some(list) = Self::pick_list(c, target) {
                let _ = setup::add_app(list, name);
            }
        });
    }

    fn remove_app(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.edit(cx, |c| {
            if let CaptureMode::Allowlist { apps } = &mut c.capture
                && ix < apps.len()
            {
                apps.remove(ix);
            }
        });
    }

    /// The one-click Exclude of a Playing now row.
    pub(super) fn pick_exclude_app(&mut self, name: &str, cx: &mut Context<Self>) {
        self.pick_app(PickTarget::Exclude, name, cx);
    }

    fn remove_exclude_app(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.edit(cx, |c| {
            if ix < c.audio_exclude.len() {
                c.audio_exclude.remove(ix);
            }
        });
    }

    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(crate::i18n::t("Use this folder").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.draft.save_dir = dir;
                    this.sync_inputs = true;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn start_key_recording(
        &mut self,
        target: KeyTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recording_key = Some(target);
        self.key_error = None;
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// Render a dismissable notice when `id` has not been dismissed or hidden.
    pub(super) fn notice_el(
        &self,
        id: &'static str,
        text: impl Into<SharedString>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.notices.shown(id) {
            return None;
        }
        Some(notice(
            id,
            text,
            look,
            cx.listener(move |this, _, _, cx| {
                this.notices.dismiss(id);
                cx.notify();
            }),
            cx.listener(move |this, _, _, cx| {
                this.notices.hide(id);
                cx.emit(SetupEvent::HiddenNotices(this.notices.hidden().to_vec()));
                cx.notify();
            }),
        ))
    }

    /// The warnings for the key of `field`: id and text. A bare key, a
    /// combo the desktop keeps, a key another app holds.
    fn key_warnings(&self, field: HotkeyField) -> Vec<(&'static str, String)> {
        let text = field.key(&self.draft.hotkey);
        let Ok(hotkey) = Hotkey::parse(text) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if self.opts.session == Session::Wayland && hotkey.is_mouse() {
            out.push((
                "wayland-mouse-hotkey",
                t("Wayland's shortcut portal does not accept mouse buttons. Pick a keyboard key, or enable Input devices (evdev).").to_string(),
            ));
        }
        if hotkey.types_text_bare() {
            out.push((
                "bare-key",
                t("Typing this key in a game or chat also saves a clip.").to_string(),
            ));
        }
        if hotkey.desktop_reserved() {
            out.push((
                "reserved-key",
                tf("Your desktop may keep {0} for itself.", &[&hotkey.label()]),
            ));
        }
        let busy = self.info.as_ref().is_some_and(|i| i.hotkey.busy);
        if busy && field == HotkeyField::Save && *text == self.saved.hotkey.save_clip {
            out.push((
                "busy-key",
                tf(
                    "Another app uses {0} (maybe NVIDIA Instant Replay).",
                    &[&hotkey.label()],
                ),
            ));
        }
        out.retain(|(id, _)| self.notices.shown(id));
        out
    }

    fn stop_key_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording_key = None;
        self.key_error = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_mouse_key(
        &mut self,
        btn: MouseButton,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(KeyTarget::Daemon(field)) = self.recording_key else {
            return;
        };
        let key = match btn {
            MouseButton::Middle => "Mouse3",
            MouseButton::Navigate(NavigationDirection::Back) => "Mouse4",
            MouseButton::Navigate(NavigationDirection::Forward) => "Mouse5",
            _ => return,
        };
        cx.stop_propagation();
        let mods = Mods {
            ctrl: ev.modifiers.control,
            alt: ev.modifiers.alt,
            shift: ev.modifiers.shift,
            logo: ev.modifiers.platform,
        };
        match setup::hotkey_text(mods, key) {
            Ok(text) => {
                *field.key_mut(&mut self.draft.hotkey) = text;
                self.notices.reset_dismissed();
                self.stop_key_recording(window, cx);
            }
            Err(e) => {
                self.key_error = Some(e);
                cx.notify();
            }
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.recording_key else {
            return;
        };
        cx.stop_propagation();
        let k = &ev.keystroke;
        if k.key == "escape" && !k.modifiers.modified() {
            self.stop_key_recording(window, cx);
            return;
        }
        let mods = Mods {
            ctrl: k.modifiers.control,
            alt: k.modifiers.alt,
            shift: k.modifiers.shift,
            logo: k.modifiers.platform,
        };
        let result = match target {
            KeyTarget::Daemon(field) => setup::hotkey_text(mods, &k.key).map(|text| {
                *field.key_mut(&mut self.draft.hotkey) = text;
            }),
            KeyTarget::App(ix) => match setup::shortcut_text(mods, &k.key) {
                // A bare modifier: wait for the key.
                None => return,
                Some(key) => self.set_shortcut(ix, Some(key), cx),
            },
        };
        match result {
            Ok(()) => {
                // A new pick gets its warnings again.
                self.notices.reset_dismissed();
                self.stop_key_recording(window, cx)
            }
            Err(e) => {
                self.key_error = Some(e);
                cx.notify();
            }
        }
    }

    /// Bind in-app shortcut `ix` to `key` (`None`: its default). Another
    /// shortcut on the same key is an error.
    pub(super) fn set_shortcut(
        &mut self,
        ix: usize,
        key: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let shortcut = &crate::ui::SHORTCUTS[ix];
        let key = key.unwrap_or_else(|| shortcut.key.to_string());
        let taken = crate::ui::SHORTCUTS
            .iter()
            .enumerate()
            .any(|(i, s)| i != ix && s.key_in(&self.shortcuts) == key);
        if taken {
            return Err(crate::i18n::t("Another shortcut uses this key."));
        }
        if key == shortcut.key {
            self.shortcuts.remove(shortcut.id);
        } else {
            self.shortcuts.insert(shortcut.id.to_string(), key);
        }
        cx.emit(SetupEvent::Shortcuts(self.shortcuts.clone()));
        cx.notify();
        Ok(())
    }

    /// Ask the daemon to play `sound` once at `volume` percent.
    fn preview_cue(&mut self, sound: CueSound, volume: u8, cx: &mut Context<Self>) {
        self.cue_error = None;
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move {
                    crate::daemon::request(
                        &ipc::socket_path(),
                        &ipc::Request::PreviewCueAt(sound, volume),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.cue_error = match reply {
                    Ok(ipc::Response::Error(e)) => Some(e),
                    Err(e) => Some(e.to_string()),
                    _ => None,
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Check every field. Returns false and shows the errors when a field
    /// is bad.
    fn validate(&mut self, cx: &mut Context<Self>) -> bool {
        let mut ok = true;
        let mut hidden = false;
        for (num, f) in &mut self.inputs.nums {
            if f.error.is_some() {
                f.shown = true;
                ok = false;
                hidden |= num.advanced();
            }
        }
        for key in DEBUG_TEXT {
            if self.debug_text_error(key).is_some() {
                ok = false;
                self.troubleshooting = true;
            }
        }
        if !ok {
            if hidden {
                self.advanced = true;
            }
            self.save_error =
                Some(crate::i18n::t("A field has a bad value. Fix it, then save again.").into());
            cx.notify();
        }
        ok
    }

    /// Write the draft to `config.toml`.
    pub fn save(&mut self, finish: bool, cx: &mut Context<Self>) {
        if !self.validate(cx) {
            return;
        }
        if let Err(e) = self.draft.save(&self.opts.config_path) {
            self.save_error = Some(crate::i18n::tf(
                "{0}. Nothing was saved. Fix the file, then save again.",
                &[&e],
            ));
            cx.notify();
            return;
        }
        self.saved = self.draft.clone();
        self.save_error = None;
        cx.emit(SetupEvent::Saved {
            config: Box::new(self.draft.clone()),
            finish,
        });
        cx.notify();
    }

    /// True when saving the draft restarts the running daemon.
    pub fn restarts_daemon(&self) -> bool {
        self.daemon_running && self.saved.restart_needed(&self.draft)
    }

    /// Drop the changes of the draft.
    pub fn discard(&mut self, cx: &mut Context<Self>) {
        self.draft = self.saved.clone();
        self.app_error = None;
        self.reset_fields(cx);
    }

    /// The inline ↺ of a Settings row: shown while `changed`, an empty slot
    /// otherwise, so the controls of a card line up. The wizard has none.
    pub(super) fn with_revert(
        &self,
        control: impl IntoElement,
        id: &'static str,
        changed: bool,
        reset: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !matches!(self.mode, Mode::Settings(_)) {
            return control.into_any_element();
        }
        let button = Button::new(SharedString::from(format!("revert-{id}")))
            .ghost()
            .small()
            .icon(Icon::new(Lucide::RotateCcw))
            .tooltip(crate::i18n::t("Back to the default"));
        h_flex()
            .gap(space::XS)
            .child(control)
            .child(if changed {
                button
                    .on_click(cx.listener(move |this, _, _, cx| reset(this, cx)))
                    .into_any_element()
            } else {
                div().invisible().child(button).into_any_element()
            })
            .into_any_element()
    }

    // Shared sections. Each returns its rows; the layouts add titles.

    pub(super) fn monitor_row(
        &self,
        monitor: &str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = cx.displays().len().max(1);
        let wayland = self.opts.session == Session::Wayland;
        let reason = wayland.then_some(crate::i18n::t(
            "On Wayland the screen share dialog picks the monitor",
        ));
        let mut segments = vec![
            Segment::new(
                crate::i18n::t("Active"),
                crate::i18n::t("The monitor with the focused window"),
            )
            .disabled_because(reason),
        ];
        for n in 1..=count {
            segments.push(
                Segment::new(n.to_string(), crate::i18n::tf("Monitor {0}", &[&n]))
                    .disabled_because(reason),
            );
        }
        let selected = if monitor == "active" {
            Some(0)
        } else {
            monitor.parse::<usize>().ok().filter(|n| *n <= count)
        };
        let entity = cx.entity();
        let picker = segmented(
            "monitor",
            segments,
            selected,
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let value = if ix == 0 {
                    "active".to_string()
                } else {
                    ix.to_string()
                };
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.capture = CaptureMode::Desktop { monitor: value })
                });
            },
        );
        let hint: Option<SharedString> = if wayland {
            None
        } else {
            Some(crate::i18n::t("Active follows the focused window.").into())
        };
        let control = self.with_revert(
            picker,
            "monitor",
            monitor != "active",
            |this, cx| this.edit(cx, |c| c.capture = CaptureMode::default()),
            cx,
        );
        let row = setting_row(crate::i18n::t("Monitor"), hint, control, look);
        if wayland
            && let Some(n) = self.notice_el(
                "wayland-screen-share",
                crate::i18n::t(
                    "You pick the monitor in the screen share dialog when recording starts.",
                ),
                look,
                cx,
            )
        {
            return v_flex().w_full().gap(space::XS).child(row).child(n);
        }
        v_flex().w_full().child(row)
    }

    /// Removable chips of app names and the button that opens the Pick
    /// Running App dialog for `target`.
    fn app_chips(
        &self,
        apps: &[String],
        target: PickTarget,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Div {
        let (chip_id, remove_id, button_id) = match target {
            PickTarget::Capture => ("app-chip", "remove-app", "pick-app"),
            PickTarget::Exclude => ("exclude-chip", "remove-exclude-app", "pick-exclude-app"),
        };
        let chips = apps.iter().enumerate().map(|(ix, app)| {
            h_flex()
                .id((chip_id, ix))
                .gap(space::XS)
                .pl(space::SM)
                .h(size::SEGMENT_H)
                .rounded(size::RADIUS)
                .bg(look.c(|p| p.hover))
                .child(
                    div()
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(app.clone()),
                )
                .child(
                    Button::new((remove_id, ix))
                        .ghost()
                        .small()
                        .icon(Icon::new(IconName::Close).text_color(look.accent()))
                        .tooltip(crate::i18n::tf("Remove {0}", &[app]))
                        .on_click(cx.listener(move |this, _, _, cx| match target {
                            PickTarget::Capture => this.remove_app(ix, cx),
                            PickTarget::Exclude => this.remove_exclude_app(ix, cx),
                        })),
                )
                .test_support()
        });
        h_flex().flex_wrap().gap(space::SM).children(chips).child(
            Button::new(button_id)
                .outline()
                .icon(IconName::Plus)
                .label(crate::i18n::t("Pick running app"))
                .tooltip(crate::i18n::t(
                    "Choose from the games and apps that run now",
                ))
                .on_click(cx.listener(move |this, _, _, cx| this.open_picker(target, cx))),
        )
    }

    pub(super) fn allowlist_row(
        &self,
        apps: &[String],
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let body = v_flex()
            .w_full()
            .gap(space::SM)
            .child(self.app_chips(apps, PickTarget::Capture, look, cx))
            .when(apps.is_empty(), |el| {
                el.child(note(
                    crate::i18n::t("No apps yet. Pick a running app, or type the process name as `ps` or the task manager shows it."),
                    look,
                ))
            });
        setting_block(
            crate::i18n::t("Apps"),
            Some(crate::i18n::t("Case does not matter; .exe is ignored.").into()),
            body,
            look,
        )
    }

    /// Excluded audio apps: chips, Pick running app and the inline ↺.
    pub(super) fn exclude_apps_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let chips = self.app_chips(&self.draft.audio_exclude, PickTarget::Exclude, look, cx);
        let body = self.with_revert(
            chips.flex_1(),
            "exclude",
            !self.draft.audio_exclude.is_empty(),
            |this, cx| this.edit(cx, |c| c.audio_exclude.clear()),
            cx,
        );
        setting_block(
            crate::i18n::t("Excluded apps"),
            Some(crate::i18n::t("Apps whose audio is never recorded.").into()),
            div().w_full().child(body),
            look,
        )
        .into_any_element()
    }

    /// The Pick Running App dialog (mockup 07): a filter, the running apps
    /// (refreshed every `APPS_POLL`), "Add by process name" and Done.
    /// `Render for Setup` draws it over the wizard and the settings page.
    fn pick_app_modal(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let target = self.picker?;
        let filter = self
            .inputs
            .filter
            .as_ref()
            .map(|f| f.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let added: Vec<String> = match (target, &self.draft.capture) {
            (PickTarget::Exclude, _) => self.draft.audio_exclude.clone(),
            (PickTarget::Capture, CaptureMode::Allowlist { apps }) => apps.clone(),
            _ => Vec::new(),
        };
        let (add_label, added_label) = match target {
            PickTarget::Capture => (crate::i18n::t("Add"), crate::i18n::t("Added")),
            PickTarget::Exclude => (crate::i18n::t("Exclude"), crate::i18n::t("Excluded")),
        };
        let list: AnyElement = match &self.running {
            Running::Loading => h_flex()
                .id("running-loading")
                .gap(space::SM)
                .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                .child(note(crate::i18n::t("Looking for running apps"), look))
                .test_support()
                .into_any_element(),
            Running::Ready(list) => {
                let shown: Vec<(usize, &RunningApp)> = list
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| {
                        filter.is_empty()
                            || a.name.to_lowercase().contains(&filter)
                            || a.title.to_lowercase().contains(&filter)
                    })
                    .collect();
                if shown.is_empty() {
                    note(
                        crate::i18n::t("No apps found. Start your game, then look again."),
                        look,
                    )
                    .id("running-empty")
                    .test_support()
                    .into_any_element()
                } else {
                    v_flex()
                        .id("running-list")
                        .max_h(size::PICKER_H)
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(look.c(|p| p.border))
                        .rounded(size::RADIUS)
                        .children(shown.into_iter().map(|(ix, app)| {
                            let is_added = added.iter().any(|a| a.eq_ignore_ascii_case(&app.name));
                            let name = app.name.clone();
                            let button = Button::new(("pick-running", ix)).small();
                            let button = if is_added {
                                button.primary().label(added_label).icon(IconName::Check)
                            } else {
                                button.outline().icon(IconName::Plus).label(add_label)
                            };
                            running_row(app, ix, is_added, look).child(
                                button.disabled(is_added).on_click(cx.listener(
                                    move |this, _, _, cx| this.pick_app(target, &name, cx),
                                )),
                            )
                        }))
                        .test_support()
                        .into_any_element()
                }
            }
        };
        let body = v_flex()
            .w_full()
            .gap(space::MD)
            .child(
                h_flex()
                    .gap(space::MD)
                    .when_some(self.inputs.filter.clone(), |el, input| {
                        el.child(
                            div()
                                .flex_1()
                                .child(Input::new(&input).id("running-filter")),
                        )
                    })
                    .child(note(crate::i18n::t("Refreshing every 2 s"), look)),
            )
            .child(list)
            .child(
                v_flex()
                    .gap(space::XS)
                    .child(note(crate::i18n::t("Add by process name"), look))
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .when_some(self.inputs.app.clone(), |el, input| {
                                el.child(div().flex_1().child(Input::new(&input).id("app-input")))
                            })
                            .child(
                                Button::new("add-app")
                                    .outline()
                                    .label(crate::i18n::t("Add"))
                                    .tooltip(crate::i18n::t("Add the app to the list (Enter)"))
                                    .on_click(cx.listener(|this, _, _, cx| this.add_app(cx))),
                            ),
                    )
                    .when_some(self.app_error, |el, e| {
                        el.child(error_line("app-error", e, look))
                    }),
            );
        let footer = h_flex().child(div().flex_1()).child(
            Button::new("pick-done")
                .primary()
                .label(crate::i18n::t("Done"))
                .on_click(cx.listener(|this, _, _, cx| this.close_picker(cx))),
        );
        Some(modal(
            "pick-app-dialog",
            Some(Icon::empty().path(crate::assets::MONITOR)),
            match target {
                PickTarget::Capture => crate::i18n::t("Pick Running App"),
                PickTarget::Exclude => crate::i18n::t("Exclude a running app"),
            },
            size::DIALOG_W,
            body,
            Some(footer),
            cx.listener(|this, _, _, cx| this.close_picker(cx)),
            look,
            cx.reduce_motion(),
        ))
    }

    /// The detected GPU: its name, the encoder and the profile in use.
    pub(super) fn gpu_summary(&self, look: &Look) -> AnyElement {
        let mono = |id: &'static str, text: String| {
            div()
                .id(id)
                .font_features(crate::fonts::tnum())
                .text_size(text::DETAIL)
                .text_color(look.c(|p| p.text_muted))
                .child(text)
                .test_support()
        };
        let details = v_flex().flex_1().min_w_0().gap(space::XXS);
        let details = match &self.gpu {
            Gpu::Unknown => details
                .child(
                    self.gpu_title(
                        nyxov_core::gpu::auto_gpu(&self.gpus, nyxov_core::gpu::display_gpu())
                            .map_or_else(|| t("GPU").into(), |g| setup::gpu_label(g).into()),
                        look,
                    ),
                )
                .child(note(
                    crate::i18n::t("Start the daemon to see the encoder and the profile in use."),
                    look,
                )),
            Gpu::Probing => details.child(
                h_flex()
                    .gap(space::SM)
                    .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                    .child(note(
                        crate::i18n::t("Checking your graphics card (GPU)"),
                        look,
                    )),
            ),
            Gpu::Ready(report) => {
                let title = match (&report.recommended, report.vendor) {
                    (Some(p), Some(v)) => format!(
                        "{} {}",
                        vendor_label(v),
                        generation_label(&p.architecture.generation)
                    ),
                    (Some(p), None) => generation_label(&p.architecture.generation),
                    (None, Some(v)) => crate::i18n::tf("{0} GPU", &[&vendor_label(v)]),
                    (None, None) => crate::i18n::t("No GPU found").into(),
                };
                // The daemon reports the profile with the config applied.
                let active = self
                    .info
                    .as_ref()
                    .and_then(|i| i.active.as_ref())
                    .or(report.recommended.as_ref());
                let encoder = setup::encoder_label(report.vendor, self.draft.encode.software);
                let line = [encoder, report.gpu.as_deref().unwrap_or_default()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                details
                    .child(self.gpu_title(title.into(), look))
                    .child(mono("gpu-encoder", line))
                    .children(active.map(|p| mono("gpu-summary", setup::profile_summary(p))))
                    .when_some(report.error.clone(), |el, e| {
                        el.child(error_line("gpu-error", e, look))
                    })
            }
        };
        let details = details.when(self.gpus.len() > 1, |el| {
            let list: Vec<String> = self.gpus.iter().map(setup::gpu_label).collect();
            el.child(note(
                crate::i18n::tf("Detected: {0}", &[&list.join(", ")]),
                look,
            ))
        });
        h_flex()
            .id("gpu-panel")
            .w_full()
            .items_start()
            .gap(space::MD)
            .child(
                div()
                    .flex_shrink_0()
                    .size(size::TARGET)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(size::RADIUS)
                    .bg(look.c(|p| p.hover))
                    .child(
                        gpui_kit::component::Icon::new(IconName::Cpu)
                            .small()
                            .text_color(look.c(|p| p.text)),
                    ),
            )
            .child(details)
            .test_support()
            .into_any_element()
    }

    fn gpu_title(&self, title: SharedString, look: &Look) -> impl IntoElement {
        div()
            .id("gpu-name")
            .text_size(text::BODY)
            .font_weight(FontWeight::MEDIUM)
            .text_color(look.c(|p| p.text))
            .child(title)
            .test_support()
    }

    pub(super) fn folder_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let control = h_flex()
            .gap(space::SM)
            .when_some(self.inputs.dir.clone(), |el, input| {
                el.child(
                    div()
                        .w(size::FIELD_W)
                        .child(Input::new(&input).id("folder-input")),
                )
            })
            .child(
                Button::new("browse-folder")
                    .outline()
                    .icon(IconName::FolderOpen)
                    .label(crate::i18n::t("Browse"))
                    .tooltip(crate::i18n::t("Choose the folder for your clips"))
                    .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
            );
        let control = self.with_revert(
            control,
            "folder",
            self.draft.save_dir != Config::default().save_dir,
            |this, cx| {
                this.draft.save_dir = Config::default().save_dir;
                this.reset_fields(cx);
            },
            cx,
        );
        setting_row(
            crate::i18n::t("Clip folder"),
            Some(
                crate::i18n::t("~ means your home folder. Nyxov makes the folder when it saves.")
                    .into(),
            ),
            control,
            look,
        )
        .into_any_element()
    }

    pub(super) fn key_row(
        &self,
        field: HotkeyField,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = field.key(&self.draft.hotkey);
        let save = field == HotkeyField::Save;
        let bound = self.info.as_ref().map(|i| &i.hotkey);
        let portal = bound.is_some_and(|b| b.backend == HotkeyBackend::Portal);
        // On Wayland the desktop owns the save key. Once the portal binds
        // the other keys it owns them too: a recorded key only applies
        // to a key the portal does not know yet.
        let wayland =
            self.opts.session == Session::Wayland && (save || (portal && !key.is_empty()));
        let trigger = bound.and_then(|b| match field {
            HotkeyField::Save => b.trigger.as_ref(),
            HotkeyField::ToggleBuffer => b.buffer_trigger.as_ref(),
            HotkeyField::ToggleRecording => b.recording_trigger.as_ref(),
        });
        let shown = trigger.filter(|_| wayland).unwrap_or(key);
        let caps = h_flex().gap(space::XS).children(
            setup::parse_hotkey(shown)
                .unwrap_or_else(|_| vec![shown.clone()])
                .into_iter()
                .filter(|part| !part.is_empty())
                .map(|part| keycap(part, look)),
        );
        let control: AnyElement = if wayland {
            let status: SharedString = match (bound.map(|b| b.backend), trigger) {
                (Some(HotkeyBackend::Portal), Some(t)) => {
                    crate::i18n::tf("Your desktop binds it as {0}.", &[t]).into()
                }
                (Some(HotkeyBackend::Evdev), Some(t)) if save => {
                    crate::i18n::tf("Nyxov reads it from the input devices as {0}.", &[t]).into()
                }
                (Some(_), _) if !save => {
                    crate::i18n::t("Your desktop has no key for it yet.").into()
                }
                (Some(_), _) => crate::i18n::t(
                    "No backend bound the key. Bind `nyxov clip` in your compositor.",
                )
                .into(),
                (None, _) => {
                    crate::i18n::t("The daemon asks your desktop for this key when it starts.")
                        .into()
                }
            };
            let caps_row = h_flex()
                .gap(space::SM)
                .items_center()
                .child(caps)
                .when(portal, |el| {
                    el.child(
                        Button::new(("hotkey-configure", field as usize))
                            .outline()
                            .label(crate::i18n::t("Change shortcut"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(SetupEvent::ConfigureShortcuts);
                            })),
                    )
                });
            let portal_note = save.then(|| {
                let text = if portal {
                    crate::i18n::t(
                        "Click Change shortcut to pick a new key in your desktop's shortcut dialog.",
                    )
                } else {
                    crate::i18n::t(
                        "On Wayland your desktop owns global keys, so Nyxov cannot record one. Change it in the shortcut settings of your desktop (Nyxov, Save a Nyxov clip), or bind `nyxov clip` in Sway, Hyprland or COSMIC.",
                    )
                };
                self.notice_el("wayland-portal-shortcuts", text, look, cx)
            }).flatten();
            v_flex()
                .id(("hotkey-wayland", field as usize))
                .gap(space::SM)
                .child(caps_row)
                .child(note(status, look))
                .when_some(portal_note, |el, n| el.child(n))
                .test_support()
                .into_any_element()
        } else if self.recording_key == Some(KeyTarget::Daemon(field)) {
            v_flex()
                .gap(space::SM)
                .child(
                    h_flex()
                        .id("key-recorder")
                        .track_focus(&self.key_focus)
                        .key_context("KeyRecorder")
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            this.on_key(ev, window, cx)
                        }))
                        .on_mouse_down(
                            MouseButton::Middle,
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                this.on_mouse_key(MouseButton::Middle, ev, window, cx)
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Navigate(NavigationDirection::Back),
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                this.on_mouse_key(
                                    MouseButton::Navigate(NavigationDirection::Back),
                                    ev,
                                    window,
                                    cx,
                                )
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Navigate(NavigationDirection::Forward),
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                this.on_mouse_key(
                                    MouseButton::Navigate(NavigationDirection::Forward),
                                    ev,
                                    window,
                                    cx,
                                )
                            }),
                        )
                        .w(size::FIELD_W)
                        .h(size::TARGET)
                        .px(space::MD)
                        .gap(space::SM)
                        .border_2()
                        .border_color(look.c(|p| p.focus))
                        .rounded(size::RADIUS)
                        .bg(look.c(|p| p.canvas))
                        .child(
                            div()
                                .flex_1()
                                .text_size(text::BODY)
                                .text_color(look.c(|p| p.text))
                                .child(crate::i18n::t("Press the new key")),
                        )
                        .child(note(crate::i18n::t("Esc cancels"), look))
                        .test_support(),
                )
                .when_some(self.key_error, |el, e| {
                    el.child(error_line("key-error", e, look))
                })
                .into_any_element()
        } else {
            h_flex()
                .gap(space::MD)
                .child(caps)
                .child(
                    Button::new(field.change_id())
                        .outline()
                        .label(t("Change"))
                        .tooltip(if save {
                            crate::i18n::t("Record a new save key")
                        } else {
                            crate::i18n::t("Record a new key")
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_key_recording(KeyTarget::Daemon(field), window, cx)
                        })),
                )
                .map(|el| {
                    let clear = Button::new(("clear-key", field as usize))
                        .ghost()
                        .label(t("Clear"));
                    if !save && !key.is_empty() {
                        el.child(clear.tooltip(crate::i18n::t("Remove this key")).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.edit(cx, |c| field.key_mut(&mut c.hotkey).clear())
                            }),
                        ))
                    } else if matches!(self.mode, Mode::Settings(_)) {
                        // An empty slot keeps the Change buttons of the
                        // Hotkeys card in one column.
                        el.child(div().invisible().child(clear))
                    } else {
                        el
                    }
                })
                .into_any_element()
        };
        let (title, desc) = match field {
            HotkeyField::Save => (
                t("Save key"),
                t("Press it in a game to save the last moments."),
            ),
            HotkeyField::ToggleBuffer => (
                t("Pause key"),
                t("Pauses or resumes the replay buffer. Empty: no key."),
            ),
            HotkeyField::ToggleRecording => (
                t("Recording key"),
                t("Starts or stops a full recording. Empty: no key."),
            ),
        };
        let warnings = self.key_warnings(field);
        let control = if warnings.is_empty() {
            control
        } else {
            v_flex()
                .gap(space::SM)
                .child(control)
                .children(
                    warnings
                        .into_iter()
                        .filter_map(|(id, text)| self.notice_el(id, text, look, cx)),
                )
                .into_any_element()
        };
        let default = field
            .key(&nyxov_core::config::HotkeyConfig::default())
            .clone();
        let control = self.with_revert(
            control,
            field.change_id(),
            *key != default,
            move |this, cx| this.edit(cx, |c| *field.key_mut(&mut c.hotkey) = default.clone()),
            cx,
        );
        if wayland {
            setting_block(title, Some(desc.into()), control, look).into_any_element()
        } else {
            setting_row(title, Some(desc.into()), control, look).into_any_element()
        }
    }

    /// The save sound. The Sounds card of Settings holds it.
    pub(super) fn sound_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        // `save_cue = false` (an old config) is the same as Off.
        let sound = if self.draft.save_cue {
            self.draft.cue_sound
        } else {
            CueSound::Off
        };
        let names = [
            t("Chime"),
            t("Soft pop"),
            t("Click"),
            t("Broadcast"),
            t("Retro"),
            t("Off"),
        ];
        let picker = segmented(
            "cue-sound",
            names
                .into_iter()
                .map(|name| Segment::new(name, tf("Use the {0} sound", &[&name])))
                .collect(),
            CueSound::ALL.iter().position(|s| *s == sound),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| {
                        c.save_cue = true;
                        c.cue_sound = CueSound::ALL[ix];
                    })
                });
            },
        );
        let volume = self.draft.cue_volume;
        let control = v_flex()
            .max_w_full()
            .items_end()
            .gap(space::SM)
            .child(
                h_flex().max_w_full().gap(space::MD).child(picker).child(
                    Button::new("play-cue")
                        .ghost()
                        .icon(gpui_kit::component::Icon::empty().path(crate::assets::VOLUME_ON))
                        .label(t("Preview"))
                        .tooltip(crate::i18n::t("Play the save sound now"))
                        .disabled(!self.daemon_running || sound == CueSound::Off)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.preview_cue(sound, volume, cx)),
                        ),
                ),
            )
            .when_some(self.inputs.cue_volume.as_ref(), |el, slider| {
                el.child(
                    h_flex()
                        .id("cue-volume")
                        .gap(space::MD)
                        .child(note(t("Volume"), look))
                        .child(
                            div().w(crate::tokens::player::VOLUME_W).child(
                                Slider::new(slider)
                                    .horizontal()
                                    .disabled(sound == CueSound::Off)
                                    .accessibility_label(t("Volume")),
                            ),
                        )
                        .child(note(format!("{volume}%"), look))
                        .test_support(),
                )
            })
            .when_some(self.cue_error.clone(), |el, e| {
                el.child(error_line("cue-error", e, look))
            });
        let d = Config::default();
        let changed = (
            self.draft.save_cue,
            self.draft.cue_sound,
            self.draft.cue_volume,
        ) != (d.save_cue, d.cue_sound, d.cue_volume);
        let control = self.with_revert(
            control,
            "cue",
            changed,
            |this, cx| {
                let d = Config::default();
                this.draft.save_cue = d.save_cue;
                this.draft.cue_sound = d.cue_sound;
                this.draft.cue_volume = d.cue_volume;
                this.reset_fields(cx);
            },
            cx,
        );
        setting_row(
            t("Save sound"),
            Some(
                crate::i18n::t("No overlay in games: the sound tells you the clip is saved.")
                    .into(),
            ),
            control,
            look,
        )
        .into_any_element()
    }

    /// Read the save key from `/dev/input`. Linux only.
    pub(super) fn evdev_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let evdev = self.draft.hotkey.evdev;
        let row = setting_row(
            t("Input devices"),
            Some(t("For desktops without shortcut support. Not for anti-cheat games.").into()),
            self.with_revert(
                Switch::new("evdev")
                    .checked(evdev)
                    .label(if evdev { t("On") } else { t("Off") })
                    .tooltip(t("Read the save key from the input devices"))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.hotkey.evdev = on);
                    })),
                "evdev",
                evdev != Config::default().hotkey.evdev,
                |this, cx| this.edit(cx, |c| c.hotkey.evdev = Config::default().hotkey.evdev),
                cx,
            ),
            look,
        );
        if evdev
            && let Some(n) = self.notice_el(
                "evdev-anticheat",
                t("Reading input devices may conflict with some anti-cheat software."),
                look,
                cx,
            )
        {
            return v_flex()
                .w_full()
                .gap(space::XS)
                .child(row)
                .child(n)
                .into_any_element();
        }
        row.into_any_element()
    }

    pub(super) fn container_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let selected = match self.draft.container {
            ContainerKind::Mkv => 0,
            ContainerKind::Mp4 => 1,
        };
        let control = segmented(
            "container",
            vec![
                Segment::new(
                    "MKV",
                    crate::i18n::t("Save clips as MKV: safe if the PC crashes"),
                ),
                Segment::new("MP4", crate::i18n::t("Save clips as MP4: plays everywhere")),
            ],
            Some(selected),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let kind = if ix == 0 {
                    ContainerKind::Mkv
                } else {
                    ContainerKind::Mp4
                };
                entity.update(cx, |this, cx| this.edit(cx, |c| c.container = kind));
            },
        );
        let control = self.with_revert(
            control,
            "container",
            self.draft.container != Config::default().container,
            |this, cx| this.edit(cx, |c| c.container = Config::default().container),
            cx,
        );
        setting_row(
            crate::i18n::t("File type (MP4 or MKV)"),
            Some(crate::i18n::t("MP4 plays almost everywhere. MKV survives a crash.").into()),
            h_flex()
                .gap(space::SM)
                .child(self.more_link("format-more", crate::ui::FAQ_FORMAT, cx))
                .child(control),
            look,
        )
        .into_any_element()
    }
}

impl Render for Setup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_inputs(window, cx);
        if std::mem::take(&mut self.detect_look) {
            let theme = match window.appearance() {
                WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeName::Light,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeName::default(),
            };
            if theme != self.look {
                cx.emit(SetupEvent::Look(theme));
            }
        }
        let look = *Look::global(cx);
        let page = match self.mode {
            Mode::Wizard(step) => self
                .render_wizard(step, &look, window, cx)
                .into_any_element(),
            Mode::Settings(category) => {
                self.render_settings(category, &look, cx).into_any_element()
            }
        };
        // The page holds the focus, so the window keys (Escape, Ctrl+S)
        // reach the app while no field has the focus.
        div()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .child(page)
            .children(self.pick_app_modal(&look, cx))
    }
}

impl gpui_kit::Focusable for Setup {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Letter badge shown when an app has no icon or while the icon loads.
fn letter_icon(title: &str, look: &Look) -> AnyElement {
    div()
        .size(size::TARGET)
        .flex()
        .items_center()
        .justify_center()
        .rounded(size::RADIUS)
        .bg(look.c(|p| p.hover))
        .text_size(text::BODY)
        .text_color(look.c(|p| p.text_muted))
        .child(
            title
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default(),
        )
        .into_any_element()
}

/// One row of the Pick Running App list without its button: letter badge, title and process
/// name, and a Game tag.
fn running_row(app: &RunningApp, ix: usize, added: bool, look: &Look) -> Stateful<Div> {
    let icon = letter_icon(&app.title, look);
    h_flex()
        .id(("running-row", ix))
        .py(space::XS)
        .px(space::SM)
        .gap(space::SM)
        .when(ix > 0, |el| {
            el.border_t_1().border_color(look.c(|p| p.border))
        })
        .child(div().flex_shrink_0().child(icon))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(app.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .font_features(crate::fonts::tnum())
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.text_muted))
                        .child(app.name.clone()),
                ),
        )
        .when(app.game, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .px(space::XS)
                    .border_1()
                    .border_color(look.c(|p| p.border))
                    .rounded(size::RADIUS)
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(crate::i18n::t("Game")),
            )
        })
        .when(added, |el| el.bg(look.c(|p| p.selected)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_fields_parse_in_range() {
        assert_eq!(parse_num("", (1, 51)), Ok(None));
        assert_eq!(parse_num(" 22 ", (1, 51)), Ok(Some(22)));
        assert!(parse_num("0", (1, 51)).is_err());
        assert!(parse_num("abc", (1, 51)).is_err());
        assert!(parse_num("60", (1, 51)).is_err());
    }

    #[test]
    fn length_field_takes_seconds_or_minutes() {
        assert_eq!(Num::Buffer.parse("1:30"), Ok(Some(90)));
        assert_eq!(Num::Buffer.parse(" 45 "), Ok(Some(45)));
        assert_eq!(Num::Buffer.parse(""), Ok(None));
        assert!(Num::Buffer.parse("2").is_err());
        assert!(Num::Buffer.parse("31:00").is_err());
        assert_eq!(Num::Buffer.parse("30:00"), Ok(Some(1800)));
        assert!(Num::Fps.parse("0").is_err());
        assert!(Num::Fps.parse("241").is_err());
        assert_eq!(Num::Fps.parse("144"), Ok(Some(144)));
    }
}
