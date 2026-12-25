//! The first-launch wizard and the settings page. Both edit one draft of
//! `config.toml`, so one entity holds the draft, the inputs, the shared
//! rows (monitor, apps, GPU, keys, sound) and the Pick Running App dialog.
//! `wizard.rs` and `settings.rs` lay the rows out.
//! The rules are pure functions in `crate::setup`.

mod apps;
mod direct;
mod fields;
mod keys;
mod reports;
mod rows;
mod settings;
mod wizard;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use crate::ui::button::Button;
use gpui_kit::TestSupportExt;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    NavigationDirection, ParentElement, PathPromptOptions, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, WindowAppearance, div,
};
use nyxov_core::cleanup::Clip;
use nyxov_core::gpu::PciGpu;
use nyxov_core::hotkey::Hotkey;
use nyxov_core::ipc::{self, DaemonInfo, DirectCapture, HotkeyBackend};
use nyxov_core::{CaptureMode, Config, ContainerKind, CueSound};

use direct::DirectSetup;

use super::widgets::{
    Notices, Segment, dialog_first, error_line, keycap, modal, note, segmented, setting_block,
    setting_row, setting_row_open, shade_out, switch,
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
    /// Short fades only, no movement. `ui.toml` keeps it.
    ReduceMotion(bool),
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
    /// The link hosts for the share menus. `ui.toml` keeps them.
    Links(crate::ui::Links),
    /// The Streamable account that is connected now. `ui.toml` keeps its name.
    Streamable(Option<String>),
    /// The user turned "Review new clips" on or off. `ui.toml` keeps it.
    ReviewClips(bool),
    /// The user selected a microphone device. `ui.toml` keeps it.
    MicDevice(Option<String>),
    /// The confirm of "Delete old clips" opened: write `ui.toml`, then call
    /// `look_for_old_clips`.
    AutoDeleteAsked,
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
    pub reduce_motion: bool,
    pub custom_titlebar: bool,
    pub shortcuts: BTreeMap<String, String>,
    /// Ids of the notices the user hid for good.
    pub hidden_notices: Vec<String>,
    pub review_clips: bool,
    /// The user name of the connected Streamable account.
    pub streamable: Option<String>,
    /// The link hosts of the share menus.
    pub links: crate::ui::Links,
}

/// The hotkey a row edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HotkeyField {
    Save,
    ToggleBuffer,
    ToggleRecording,
    SaveLast,
    Marker,
}

impl HotkeyField {
    fn key_mut(self, h: &mut nyxov_core::config::HotkeyConfig) -> &mut String {
        match self {
            Self::Save => &mut h.save_clip,
            Self::ToggleBuffer => &mut h.toggle_buffer,
            Self::ToggleRecording => &mut h.toggle_recording,
            Self::SaveLast => &mut h.save_last,
            Self::Marker => &mut h.marker,
        }
    }

    fn key(self, h: &nyxov_core::config::HotkeyConfig) -> &String {
        match self {
            Self::Save => &h.save_clip,
            Self::ToggleBuffer => &h.toggle_buffer,
            Self::ToggleRecording => &h.toggle_recording,
            Self::SaveLast => &h.save_last,
            Self::Marker => &h.marker,
        }
    }

    fn change_id(self) -> &'static str {
        match self {
            Self::Save => "change-key",
            Self::ToggleBuffer => "change-key-buffer",
            Self::ToggleRecording => "change-key-record",
            Self::SaveLast => "change-key-last",
            Self::Marker => "change-key-marker",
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
    /// Turn on "Delete old clips", after a look at what it deletes.
    AutoDelete,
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

/// Output of `nyxov doctor` in Settings › Troubleshooting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Diagnostics {
    Idle,
    Running,
    Ready(String),
    Failed(String),
}

/// The number fields of Settings.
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
    /// The clip length of the short save key.
    SaveLast,
    /// The limits of "Delete old clips".
    DeleteDays,
    DeleteGb,
}

impl Num {
    const ALL: [Self; 9] = [
        Self::Quality,
        Self::Bitrate,
        Self::BFrames,
        Self::Gop,
        Self::Buffer,
        Self::Fps,
        Self::SaveLast,
        Self::DeleteDays,
        Self::DeleteGb,
    ];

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
            _ => Err(crate::i18n::t("Enter 5 s to 60 min as seconds (90) or minutes and seconds (1:30), or leave it empty.").into()),
        }
    }

    /// What one press of the minus or plus button changes.
    fn step(self) -> u32 {
        match self {
            Self::Bitrate => 1000,
            Self::DeleteGb | Self::Fps => 10,
            Self::Buffer | Self::SaveLast => 5,
            _ => 1,
        }
    }

    /// The next value from `v`, on a multiple of the step.
    fn stepped(self, v: u32, up: bool) -> u32 {
        let (step, (lo, hi)) = (self.step(), self.range());
        let next = if up {
            (v / step + 1) * step
        } else {
            (v.div_ceil(step).saturating_sub(1)) * step
        };
        next.clamp(lo, hi)
    }

    fn range(self) -> (u32, u32) {
        match self {
            Self::Quality => setup::QUALITY_RANGE,
            Self::Bitrate => setup::BITRATE_RANGE,
            Self::BFrames => (0, setup::BFRAMES_MAX),
            Self::Gop => setup::GOP_RANGE,
            Self::Buffer => setup::BUFFER_RANGE,
            Self::Fps => setup::FPS_RANGE,
            Self::SaveLast => {
                let r = nyxov_core::config::BUFFER_SECONDS;
                (*r.start(), *r.end())
            }
            Self::DeleteDays => (1, 3650),
            Self::DeleteGb => (1, 100_000),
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
            Self::SaveLast => Some(c.hotkey.save_last_seconds),
            Self::DeleteDays => c.auto_delete_days,
            Self::DeleteGb => c.auto_delete_gb,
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
            Self::SaveLast => {
                c.hotkey.save_last_seconds =
                    v.unwrap_or(nyxov_core::HotkeyConfig::default().save_last_seconds);
            }
            Self::DeleteDays => c.auto_delete_days = v,
            Self::DeleteGb => c.auto_delete_gb = v,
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
    /// The value in the placeholder: what an empty field stands for.
    placeholder: Option<u32>,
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
    /// The phrase of "Save by voice".
    phrase: Option<Entity<InputState>>,
    /// User name and password of Streamable.
    streamable: Option<[Entity<InputState>; 2]>,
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
    reduce_motion: bool,
    custom_titlebar: bool,
    shortcuts: BTreeMap<String, String>,
    review_clips: bool,
    /// The connected account, a running check, and why it failed.
    streamable: Option<String>,
    links: crate::ui::Links,
    streamable_busy: bool,
    streamable_error: Option<String>,
    /// The download for "Save by voice" runs, and why it failed.
    voice_busy: bool,
    voice_error: Option<String>,
    notices: Notices,
    gpu: Gpu,
    /// The GPUs of this PC, for the GPU selector.
    gpus: Vec<PciGpu>,
    info: Option<DaemonInfo>,
    daemon_running: bool,
    /// See [`crate::daemon::DaemonState::capped_seconds`].
    capped_seconds: Option<u32>,
    /// What the daemon says about `direct_capture`.
    direct_capture: DirectCapture,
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
    key_blur: Option<gpui_kit::Subscription>,
    /// The warning sign whose question is open.
    open_notice: Option<&'static str>,
    cue_error: Option<String>,
    diagnostics: Diagnostics,
    /// The self-check of the Troubleshooting page.
    selfcheck: Diagnostics,
    selfcheck_task: Option<gpui_kit::Task<()>>,
    diagnostics_copied: bool,
    diagnostics_saved: Option<String>,
    diagnostics_busy: bool,
    diagnostics_error: Option<String>,
    diagnostics_task: Option<Task<()>>,
    confirm: Option<Confirm>,
    /// What "Delete old clips" would delete now, for its confirm. `None`
    /// while the task looks.
    cleanup: Option<Result<Vec<Clip>, String>>,
    cleanup_task: Option<Task<()>>,
    #[cfg_attr(windows, allow(dead_code))]
    uninstall_error: Option<String>,
    save_error: Option<String>,
    /// The helper of direct capture, while the user sets it up here.
    direct_setup: DirectSetup,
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
    /// Asks for the apps and the sound sources every `APPS_POLL` while the
    /// page is on screen.
    apps_task: Option<Task<()>>,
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
        }
        let detect_look = opts.background
            && matches!(mode, Mode::Wizard(_))
            && setup::is_first_launch(&opts.config_path);
        let mut this = Self {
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
            reduce_motion: opts.reduce_motion,
            custom_titlebar: opts.custom_titlebar,
            shortcuts: opts.shortcuts.clone(),
            review_clips: opts.review_clips,
            streamable: opts.streamable.clone(),
            links: opts.links,
            streamable_busy: false,
            streamable_error: None,
            voice_busy: false,
            voice_error: None,
            notices: Notices::new(opts.hidden_notices.clone()),
            gpu,
            gpus: Vec::new(),
            info,
            daemon_running,
            capped_seconds: None,
            direct_capture: DirectCapture::Off,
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
            key_blur: None,
            open_notice: None,
            cue_error: None,
            diagnostics: Diagnostics::Idle,
            selfcheck: Diagnostics::Idle,
            selfcheck_task: None,
            diagnostics_copied: false,
            diagnostics_saved: None,
            diagnostics_busy: false,
            diagnostics_error: None,
            diagnostics_task: None,
            confirm: None,
            cleanup: None,
            cleanup_task: None,
            uninstall_error: None,
            save_error: None,
            direct_setup: DirectSetup::default(),
            page_seq: 0,
            page_back: false,
            detect_look,
            focus: cx.focus_handle(),
            _subs: Vec::new(),
            _tasks: tasks,
            apps_task: None,
            opts,
        };
        this.set_shown(true, cx);
        this
    }

    /// The page came on screen or left it. A hidden page asks for nothing.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if !shown {
            self.close_picker(cx);
            self.apps_task = None;
        } else if self.opts.background && self.apps_task.is_none() {
            self.apps_task = Some(cx.spawn(async move |this, cx| {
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
                        if this.apps != apps || this.sources != sources {
                            (this.apps, this.sources) = (apps, sources);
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
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn draft(&self) -> &Config {
        &self.draft
    }

    /// Set the answer of the confirm of "Delete old clips" (tests).
    pub fn set_cleanup_preview(&mut self, clips: Vec<Clip>, cx: &mut Context<Self>) {
        self.cleanup = Some(Ok(clips));
        cx.notify();
    }

    /// What "Delete old clips" found for its confirm.
    pub fn cleanup_preview(&self) -> Option<&Result<Vec<Clip>, String>> {
        self.cleanup.as_ref()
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

    /// The open dialog, by its element id.
    pub fn dialog(&self) -> Option<&'static str> {
        if self.picker.is_some() {
            Some("pick-app-dialog")
        } else {
            self.confirm.as_ref().map(|_| "confirm-dialog")
        }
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
        self.reduce_motion = prefs.reduce_motion;
        self.custom_titlebar = prefs.custom_titlebar;
        self.shortcuts = prefs.shortcuts.clone();
        self.review_clips = prefs.reviewed.is_some();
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

    pub fn set_daemon_running(&mut self, running: bool, cx: &mut Context<Self>) {
        if self.daemon_running != running {
            self.daemon_running = running;
            cx.notify();
        }
    }

    pub fn set_capped_seconds(&mut self, seconds: Option<u32>, cx: &mut Context<Self>) {
        if self.capped_seconds != seconds {
            self.capped_seconds = seconds;
            cx.notify();
        }
    }

    pub fn set_direct_capture(&mut self, state: DirectCapture, cx: &mut Context<Self>) {
        if self.direct_capture != state {
            self.direct_capture = state;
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
            self.page_back = match (self.mode, mode) {
                (Mode::Wizard(from), Mode::Wizard(to)) => to.index() < from.index(),
                (Mode::Settings(from), Mode::Settings(to)) => (to as usize) < from as usize,
                _ => false,
            };
            self.mode = mode;
            self.page_seq += 1;
            self.recording_key = None;
            cx.notify();
        }
    }

    fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Config)) {
        let scope = |c: &Config| (c.save_dir.clone(), c.organize_by_game, c.cleanup_limits());
        let before = scope(&self.draft);
        f(&mut self.draft);
        // The user saw the list of other clips: ask again.
        if scope(&self.draft) != before {
            self.draft.auto_delete = false;
        }
        self.save_error = None;
        cx.notify();
    }

    /// The profile that the Recommended values come from.
    fn recommended(&self) -> Option<&nyxov_core::GpuProfile> {
        match &self.gpu {
            Gpu::Ready(r) => r.recommended.as_ref(),
            _ => None,
        }
    }

    /// Reset category: the draft values of a daemon tab (the in-app
    /// shortcuts and the review of new clips apply at once), or the `ui.toml` values
    /// of App & Appearance.
    pub(super) fn reset_recommended(&mut self, category: Category, cx: &mut Context<Self>) {
        match category {
            Category::App => return cx.emit(SetupEvent::ResetApp),
            Category::Hotkeys if !self.shortcuts.is_empty() => {
                self.shortcuts.clear();
                cx.emit(SetupEvent::Shortcuts(BTreeMap::new()));
            }
            Category::Clips if self.review_clips => self.set_review_clips(false, cx),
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

    /// Check every field. Returns false and shows the errors when a field
    /// is bad.
    fn validate(&mut self, cx: &mut Context<Self>) -> bool {
        let mut ok = true;
        for (_, f) in &mut self.inputs.nums {
            if f.error.is_some() {
                f.shown = true;
                ok = false;
            }
        }
        for key in DEBUG_TEXT {
            if self.debug_text_error(key).is_some() {
                ok = false;
            }
        }
        if !ok {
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
                "{0}. Nothing was saved. Fix config.toml, then save again.",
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

    // Shared sections. Each returns its rows; the layouts add titles.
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
            Mode::Settings(category) => self
                .render_settings(category, &look, window, cx)
                .into_any_element(),
        };
        // The page holds the focus, so the window keys (Escape, Ctrl+S)
        // reach the app while no field has the focus.
        div()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .child(page)
            .child(shade_out("setup-shade", self.dialog().is_some()))
            .children(self.pick_app_modal(&look, cx))
    }
}

impl gpui_kit::Focusable for Setup {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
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
        assert!(Num::Buffer.parse("61:00").is_err());
        assert_eq!(Num::Buffer.parse("60:00"), Ok(Some(3600)));
        assert!(Num::Fps.parse("0").is_err());
        assert!(Num::Fps.parse("241").is_err());
        assert_eq!(Num::Fps.parse("144"), Ok(Some(144)));
    }

    #[test]
    fn an_empty_short_clip_length_is_the_default() {
        let mut c = Config::default();
        assert_eq!(Num::SaveLast.stepped(30, true), 35);
        assert_eq!(Num::SaveLast.stepped(33, true), 35);
        assert_eq!(Num::SaveLast.stepped(33, false), 30);
        assert_eq!(
            Num::SaveLast.stepped(1, false),
            5.min(Num::SaveLast.range().0)
        );
        assert_eq!(Num::DeleteDays.stepped(1, false), 1);
        assert_eq!(Num::Fps.stepped(240, true), Num::Fps.range().1);
        assert!(Num::SaveLast.parse("0").is_err());
        Num::SaveLast.set(&mut c, Num::SaveLast.parse("12").unwrap());
        assert_eq!(c.hotkey.save_last_seconds, 12);
        Num::SaveLast.set(&mut c, Num::SaveLast.parse("").unwrap());
        assert_eq!(c.hotkey.save_last_seconds, 30);
    }
}
