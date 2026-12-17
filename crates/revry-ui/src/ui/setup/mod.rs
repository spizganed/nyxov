//! The first-launch wizard and the settings page. Both edit one draft of
//! `config.toml`, so one entity holds the draft, the inputs and the shared
//! sections (capture, audio, GPU, keys). `wizard.rs` and `settings.rs` lay
//! the sections out.
//! The rules are pure functions in `crate::setup`.

mod settings;
mod wizard;

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, AppContext, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ObjectFit, ParentElement,
    PathPromptOptions, Render, SharedString, Stateful, StatefulInteractiveElement, Styled,
    StyledImage, Subscription, Task, Window, WindowAppearance, div, img,
};
use revry_core::gpu::PciGpu;
use revry_core::ipc::{self, DaemonInfo, HotkeyBackend};
use revry_core::{CaptureMode, Config, ContainerKind, CueSound};

use super::widgets::{
    Segment, error_line, keycap, note, recommended_button, segmented, setting_block, setting_row,
};
use crate::i18n::{Language, t, tf};
use crate::prefs::CloseAction;
use crate::pwapps::{self, AudioApp, AudioSource};
use crate::running::{self, RunningApp, ScanRoots};
use crate::setup::{
    self, Category, GpuReport, Mods, Session, Step, generation_label, vendor_label,
};
use crate::tokens::{Look, SNACK_HIDE, ThemeName, TypePreset, UiScale, size, space, text};
use crate::update::{InstallKind, UpdateMode, UpdateState};

/// How often the list of apps that play sound refreshes.
const APPS_POLL: Duration = Duration::from_secs(2);

/// Which layout the entity shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Wizard(Step),
    Settings(Category),
}

/// Events for `RevryApp`.
#[derive(Debug, Clone, PartialEq)]
pub enum SetupEvent {
    /// `config.toml` was written. `finish` is true when the wizard ended.
    Saved { config: Box<Config>, finish: bool },
    /// Leave the settings page.
    Close,
    /// Change the look (Appearance). `ui.toml` keeps it.
    Look(Option<ThemeName>, Option<TypePreset>),
    /// Change the interface size (Appearance). `ui.toml` keeps it.
    Scale(UiScale),
    /// Change the display language (Appearance). `ui.toml` keeps it.
    Language(Language),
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
    /// `revry-daemon`, for the save sound preview (`--play-cue`).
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
}

/// The hotkey a row edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HotkeyField {
    Save,
    ToggleBuffer,
    ToggleRecording,
}

impl HotkeyField {
    fn key_mut(self, h: &mut revry_core::config::HotkeyConfig) -> &mut String {
        match self {
            Self::Save => &mut h.save_clip,
            Self::ToggleBuffer => &mut h.toggle_buffer,
            Self::ToggleRecording => &mut h.toggle_recording,
        }
    }

    fn key(self, h: &revry_core::config::HotkeyConfig) -> &String {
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

/// The apps in the "Pick a running app" list.
#[derive(Debug, Clone, PartialEq)]
enum Running {
    Loading,
    Ready(Vec<RunningApp>),
}

/// Output of `revry doctor` in Settings → About.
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
    app: Option<Entity<InputState>>,
    exclude_app: Option<Entity<InputState>>,
    dir: Option<Entity<InputState>>,
    cue_volume: Option<Entity<SliderState>>,
    nums: Vec<(Num, NumField)>,
}

pub struct Setup {
    mode: Mode,
    opts: SetupOptions,
    /// The config on disk.
    saved: Config,
    draft: Config,
    look: (ThemeName, TypePreset),
    language: Language,
    language_picker_open: bool,
    updates: UpdateMode,
    update: UpdateState,
    start_with_system: bool,
    close_action: Option<CloseAction>,
    mic_device: Option<String>,
    gpu: Gpu,
    /// The GPUs of this PC, for the GPU selector.
    gpus: Vec<PciGpu>,
    info: Option<DaemonInfo>,
    daemon_running: bool,
    apps: Apps,
    sources: Sources,
    mic_error: Option<String>,
    /// The picker of running apps (Specific apps mode).
    picker_open: bool,
    /// The picker of running apps for audio exclusion.
    exclude_picker_open: bool,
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
    /// Empty the exclude app field after an Add.
    clear_exclude_input: bool,
    exclude_error: Option<&'static str>,
    recording_key: Option<HotkeyField>,
    key_error: Option<&'static str>,
    key_focus: FocusHandle,
    cue_error: Option<String>,
    diagnostics: Diagnostics,
    diagnostics_copied: bool,
    diagnostics_error: Option<String>,
    diagnostics_task: Option<Task<()>>,
    /// Asking "Remove Revry from this PC?" (AppImage only).
    #[cfg_attr(windows, allow(dead_code))]
    uninstall_confirm: bool,
    #[cfg_attr(windows, allow(dead_code))]
    uninstall_error: Option<String>,
    /// Asking "Run first-time setup again?".
    run_setup_confirm: bool,
    save_error: Option<String>,
    /// The "Saved" note and its id, so a late timer does not hide a newer
    /// note.
    saved_note: Option<(u64, SharedString)>,
    note_seq: u64,
    advanced: [bool; Category::ALL.len()],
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
        look: (ThemeName, TypePreset),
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
                    .spawn(async move { revry_core::gpu::probe_system() })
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
            updates: opts.updates,
            update: opts.update.clone(),
            start_with_system: opts.start_with_system,
            close_action: opts.close_action,
            mic_device: opts.mic_device.clone(),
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
            picker_open: false,
            exclude_picker_open: false,
            running: Running::Loading,
            scan_task: None,
            inputs: Inputs::default(),
            custom_buffer: false,
            custom_fps: false,
            sync_inputs: false,
            clear_app_input: false,
            app_error: None,
            clear_exclude_input: false,
            exclude_error: None,
            recording_key: None,
            key_error: None,
            key_focus: cx.focus_handle(),
            cue_error: None,
            diagnostics: Diagnostics::Idle,
            diagnostics_copied: false,
            diagnostics_error: None,
            diagnostics_task: None,
            uninstall_confirm: false,
            uninstall_error: None,
            run_setup_confirm: false,
            save_error: None,
            saved_note: None,
            note_seq: 0,
            advanced: [false; Category::ALL.len()],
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

    /// Escape closes the confirmation of the Setup page first. True when it
    /// did.
    pub fn dismiss_confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let open = std::mem::take(&mut self.run_setup_confirm);
        if open {
            cx.notify();
        }
        open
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

    pub fn is_picker_open(&self) -> bool {
        self.picker_open
    }

    /// Open or close the picker. While it is open, a task scans `/proc`
    /// at once and every `APPS_POLL`.
    fn set_picker_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.picker_open == open {
            return;
        }
        self.picker_open = open;
        if open {
            self.exclude_picker_open = false;
            self.running = Running::Loading;
            self.start_scan(cx);
        } else if !self.exclude_picker_open {
            self.scan_task = None;
        }
        cx.notify();
    }

    fn set_exclude_picker_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.exclude_picker_open == open {
            return;
        }
        self.exclude_picker_open = open;
        if open {
            self.picker_open = false;
            self.running = Running::Loading;
            self.start_scan(cx);
        } else if !self.picker_open {
            self.scan_task = None;
        }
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

    pub fn set_look(&mut self, look: (ThemeName, TypePreset), cx: &mut Context<Self>) {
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
        if let Some(input) = &self.inputs.exclude_app {
            input.update(cx, |s, cx| {
                s.set_placeholder(
                    crate::i18n::t("App or process name, e.g. spotify"),
                    window,
                    cx,
                )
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
            if mode == Mode::Settings(Category::Help)
                && self.opts.background
                && self.diagnostics == Diagnostics::Idle
            {
                self.run_diagnostics(cx);
            }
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
                .spawn(async move { crate::daemon::run_doctor() })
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

    pub(super) fn copy_diagnostics(&mut self, cx: &mut Context<Self>) {
        let text = match &self.diagnostics {
            Diagnostics::Ready(out) | Diagnostics::Failed(out) => out.clone(),
            Diagnostics::Idle | Diagnostics::Running => return,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.diagnostics_copied = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| {
                if this.diagnostics_copied {
                    this.diagnostics_copied = false;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_logs_folder(&mut self, cx: &mut Context<Self>) {
        self.diagnostics_error = None;
        let dir = revry_core::config::state_dir();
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
        self.uninstall_confirm = false;
        self.uninstall_error = None;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::autostart::uninstall(&image) })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(()) => cx.quit(),
                Err(e) => {
                    this.uninstall_error = Some(tf("Cannot remove Revry: {0}", &[&e]));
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
    fn recommended(&self) -> Option<&revry_core::GpuProfile> {
        match &self.gpu {
            Gpu::Ready(r) => r.recommended.as_ref(),
            _ => None,
        }
    }

    fn reset_recommended(&mut self, category: Category, cx: &mut Context<Self>) {
        if category == Category::Appearance {
            cx.emit(SetupEvent::Look(
                Some(ThemeName::default()),
                Some(TypePreset::default()),
            ));
            cx.emit(SetupEvent::Scale(UiScale::default()));
            return;
        }
        setup::reset_recommended(category, &mut self.draft);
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
        if self.inputs.exclude_app.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(crate::i18n::t("App or process name, e.g. spotify"))
            });
            self._subs.push(
                cx.subscribe(&input, |this, _, ev: &InputEvent, cx| match ev {
                    InputEvent::PressEnter { .. } => this.add_exclude_app(cx),
                    InputEvent::Change if this.exclude_error.take().is_some() => cx.notify(),
                    _ => {}
                }),
            );
            self.inputs.exclude_app = Some(input);
        }
        if self.inputs.dir.is_none() {
            let value = self.draft.save_dir.display().to_string();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("~/Videos/Revry")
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
        if std::mem::take(&mut self.clear_exclude_input)
            && let Some(app) = &self.inputs.exclude_app
        {
            app.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if std::mem::take(&mut self.sync_inputs) {
            if let Some(dir) = &self.inputs.dir {
                let value = self.draft.save_dir.display().to_string();
                dir.update(cx, |s, cx| s.set_value(value, window, cx));
            }
            if let Some(slider) = &self.inputs.cue_volume {
                let volume = f32::from(self.draft.cue_volume);
                slider.update(cx, |s, cx| s.set_value(volume, window, cx));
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

    fn add_app(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.inputs.app.clone() else {
            return;
        };
        let name = input.read(cx).value().to_string();
        let CaptureMode::Allowlist { apps } = &mut self.draft.capture else {
            return;
        };
        match setup::add_app(apps, &name) {
            Ok(()) => {
                self.app_error = None;
                self.clear_app_input = true;
            }
            Err(e) => self.app_error = Some(e),
        }
        self.save_error = None;
        cx.notify();
    }

    /// Add an app of the picker. The list shows it as added.
    fn pick_app(&mut self, name: &str, cx: &mut Context<Self>) {
        self.app_error = None;
        self.edit(cx, |c| {
            if let CaptureMode::Allowlist { apps } = &mut c.capture {
                let _ = setup::add_app(apps, name);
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

    fn add_exclude_app(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.inputs.exclude_app.clone() else {
            return;
        };
        let name = input.read(cx).value().to_string();
        match setup::add_app(&mut self.draft.audio_exclude, &name) {
            Ok(()) => {
                self.exclude_error = None;
                self.clear_exclude_input = true;
            }
            Err(e) => self.exclude_error = Some(e),
        }
        self.save_error = None;
        cx.notify();
    }

    fn pick_exclude_app(&mut self, name: &str, cx: &mut Context<Self>) {
        self.exclude_error = None;
        self.edit(cx, |c| {
            let _ = setup::add_app(&mut c.audio_exclude, name);
        });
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

    fn start_key_recording(
        &mut self,
        field: HotkeyField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recording_key = Some(field);
        self.key_error = None;
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    fn stop_key_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording_key = None;
        self.key_error = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.recording_key else {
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
        match setup::hotkey_text(mods, &k.key) {
            Ok(text) => {
                *field.key_mut(&mut self.draft.hotkey) = text;
                self.stop_key_recording(window, cx);
            }
            Err(e) => {
                self.key_error = Some(e);
                cx.notify();
            }
        }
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
        if !ok {
            if hidden {
                self.advanced[Category::Recording as usize] = true;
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
        if !finish {
            let text = if self.daemon_running {
                crate::i18n::t("Saved. The daemon restarts with the new settings.")
            } else {
                crate::i18n::t("Saved. The daemon uses them when it starts.")
            };
            self.show_note(text, cx);
        }
        cx.emit(SetupEvent::Saved {
            config: Box::new(self.draft.clone()),
            finish,
        });
        cx.notify();
    }

    /// Drop the changes of the draft.
    pub fn discard(&mut self, cx: &mut Context<Self>) {
        self.draft = self.saved.clone();
        self.custom_buffer = false;
        self.custom_fps = false;
        for (_, f) in &mut self.inputs.nums {
            f.error = None;
            f.shown = false;
        }
        self.app_error = None;
        self.save_error = None;
        self.sync_inputs = true;
        cx.notify();
    }

    fn show_note(&mut self, text: &'static str, cx: &mut Context<Self>) {
        self.note_seq += 1;
        let id = self.note_seq;
        self.saved_note = Some((id, text.into()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SNACK_HIDE).await;
            let _ = this.update(cx, |this, cx| {
                if this.saved_note.as_ref().is_some_and(|(n, _)| *n == id) {
                    this.saved_note = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // Shared sections. Each returns its rows; the layouts add titles.

    pub(super) fn capture_rows(
        &self,
        wizard: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mode_ix = match &self.draft.capture {
            CaptureMode::Desktop { .. } => 0,
            CaptureMode::Allowlist { .. } => 1,
            CaptureMode::Manual => 2,
        };
        let mut segments = vec![
            Segment::new(
                crate::i18n::t("Desktop"),
                crate::i18n::t("Buffer the desktop all the time"),
            ),
            Segment::new(
                crate::i18n::t("Specific apps"),
                crate::i18n::t("Buffer only while an app from the list runs"),
            ),
        ];
        if !wizard {
            segments.push(Segment::new(
                crate::i18n::t("Manual"),
                crate::i18n::t("Buffer only after you press Start recording"),
            ));
        }
        let entity = cx.entity();
        let mode = segmented(
            "capture-mode",
            segments,
            Some(mode_ix),
            size::PROVIDER_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| {
                        c.capture = match (ix, &c.capture) {
                            (0, CaptureMode::Desktop { .. })
                            | (1, CaptureMode::Allowlist { .. }) => c.capture.clone(),
                            (0, _) => CaptureMode::default(),
                            (1, _) => CaptureMode::Allowlist { apps: Vec::new() },
                            _ => CaptureMode::Manual,
                        };
                    });
                });
            },
        );
        let hint = match mode_ix {
            0 => crate::i18n::t("Clip Discord jokes and browser moments too, no game needed."),
            1 => crate::i18n::t("The encoder runs only while one of these apps runs."),
            _ => crate::i18n::t(
                "Nothing records until you resume from the tray, the status bar or `revry resume`.",
            ),
        };
        let mut rows = vec![
            setting_row(crate::i18n::t("Mode"), Some(hint.into()), mode, look).into_any_element(),
        ];
        match &self.draft.capture {
            CaptureMode::Desktop { monitor } => {
                rows.push(self.monitor_row(monitor, look, cx).into_any_element())
            }
            CaptureMode::Allowlist { apps } => {
                rows.push(self.allowlist_row(apps, look, cx).into_any_element())
            }
            CaptureMode::Manual => {}
        }
        rows
    }

    fn monitor_row(&self, monitor: &str, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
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
        let hint: SharedString = if wayland {
            crate::i18n::t("You pick the monitor in the screen share dialog when recording starts.")
                .into()
        } else {
            crate::i18n::t("Active follows the focused window.").into()
        };
        setting_row(crate::i18n::t("Monitor"), Some(hint), picker, look)
    }

    fn allowlist_row(
        &self,
        apps: &[String],
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let picker = self.picker(look, cx);
        let chips = apps.iter().enumerate().map(|(ix, app)| {
            h_flex()
                .id(("app-chip", ix))
                .gap(space::XS)
                .pl(space::SM)
                .h(size::SEGMENT_H)
                .border_1()
                .border_color(look.c(|p| p.border))
                .rounded(size::RADIUS)
                .bg(look.c(|p| p.canvas))
                .child(
                    div()
                        .font_family(look.mono_font())
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.text))
                        .child(app.clone()),
                )
                .child(
                    Button::new(("remove-app", ix))
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .tooltip(crate::i18n::tf("Remove {0}", &[app]))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_app(ix, cx))),
                )
                .test_support()
        });
        let editor = v_flex()
            .items_start()
            .gap(space::SM)
            .child(picker)
            .child(
                h_flex()
                    .gap(space::SM)
                    .when_some(self.inputs.app.clone(), |el, input| {
                        el.child(
                            div()
                                .w(size::FIELD_W)
                                .child(Input::new(&input).id("app-input")),
                        )
                    })
                    .child(
                        Button::new("add-app")
                            .outline()
                            .icon(IconName::Plus)
                            .label(crate::i18n::t("Add"))
                            .tooltip(crate::i18n::t("Add the app to the list (Enter)"))
                            .on_click(cx.listener(|this, _, _, cx| this.add_app(cx))),
                    ),
            )
            .when_some(self.app_error, |el, e| {
                el.child(error_line("app-error", e, look))
            })
            .map(|el| {
                if apps.is_empty() {
                    el.child(note(
                        crate::i18n::t("No apps yet. Pick a running app, or type the process name as `ps` or the task manager shows it."),
                        look,
                    ))
                } else {
                    el.child(
                        h_flex()
                            .id("app-chips")
                            .flex_wrap()
                            .gap(space::SM)
                            .children(chips),
                    )
                }
            });
        setting_block(
            crate::i18n::t("Apps"),
            Some(crate::i18n::t("Case does not matter; .exe is ignored.").into()),
            editor,
            look,
        )
    }

    /// The "Pick a running app" button and its popover.
    fn picker(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let setup = cx.entity();
        let entity = setup.clone();
        let look = *look;
        Popover::new("running-popover")
            .anchor(Anchor::TopLeft)
            .trigger(
                Button::new("pick-app")
                    .outline()
                    .label(crate::i18n::t("Pick a running app"))
                    .dropdown_caret(true)
                    .tooltip(crate::i18n::t(
                        "Choose from the games and apps that run now",
                    ))
                    .selected(self.picker_open),
            )
            .open(self.picker_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| this.set_picker_open(*open, cx));
            })
            .content(move |_, _, cx| {
                let this = setup.read(cx);
                let added: Vec<String> = match &this.draft.capture {
                    CaptureMode::Allowlist { apps } => {
                        apps.iter().map(|a| a.to_lowercase()).collect()
                    }
                    _ => Vec::new(),
                };
                let body: AnyElement = match &this.running {
                    Running::Loading => h_flex()
                        .id("running-loading")
                        .gap(space::SM)
                        .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                        .child(note(crate::i18n::t("Looking for running apps"), &look))
                        .test_support()
                        .into_any_element(),
                    Running::Ready(list) if list.is_empty() => v_flex()
                        .id("running-empty")
                        .items_start()
                        .gap(space::SM)
                        .child(note(
                            crate::i18n::t("No apps found. Start your game, then look again."),
                            &look,
                        ))
                        .child(
                            Button::new("running-refresh")
                                .outline()
                                .label(crate::i18n::t("Refresh"))
                                .on_click({
                                    let setup = setup.clone();
                                    move |_, _, cx| {
                                        setup.update(cx, |this, cx| {
                                            this.running = Running::Loading;
                                            this.start_scan(cx);
                                            cx.notify();
                                        })
                                    }
                                }),
                        )
                        .test_support()
                        .into_any_element(),
                    Running::Ready(list) => v_flex()
                        .id("running-list")
                        .max_h(size::PICKER_H)
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(look.c(|p| p.border))
                        .rounded(size::RADIUS)
                        .children(list.iter().enumerate().map(|(ix, app)| {
                            let is_added = added.contains(&app.name.to_lowercase());
                            let setup = setup.clone();
                            let name = app.name.clone();
                            running_row(app, ix, is_added, &look).child(
                                Button::new(("pick-running", ix))
                                    .small()
                                    .outline()
                                    .label(if is_added {
                                        crate::i18n::t("Added")
                                    } else {
                                        crate::i18n::t("Add")
                                    })
                                    .disabled(is_added)
                                    .tooltip(crate::i18n::tf("Add {0} to the list", &[&name]))
                                    .on_click(move |_, _, cx| {
                                        setup.update(cx, |this, cx| this.pick_app(&name, cx))
                                    }),
                            )
                        }))
                        .test_support()
                        .into_any_element(),
                };
                v_flex()
                    .id("running-content")
                    .w(size::POPOVER_W)
                    .gap(space::SM)
                    .child(
                        div()
                            .text_size(text::BODY)
                            .text_color(look.c(|p| p.text))
                            .child(crate::i18n::t("Running apps")),
                    )
                    .child(body)
            })
    }

    pub(super) fn audio_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let split = self.draft.audio_split;
        let switch = Switch::new("audio-split")
            .checked(split)
            .label(if split {
                crate::i18n::t("On")
            } else {
                crate::i18n::t("Off")
            })
            .tooltip(crate::i18n::t("Split app audio into separate tracks"))
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                let on = *checked;
                this.edit(cx, |c| c.audio_split = on);
            }));
        let split_row = setting_row(
            crate::i18n::t("Split tracks"),
            Some(
                crate::i18n::t(
                    "Each app that plays sound gets its own track, plus All and Mic, so you can mute one later.",
                )
                .into(),
            ),
            switch,
            look,
        );
        let list: AnyElement = match &self.apps {
            Apps::Loading => h_flex()
                .id("apps-loading")
                .gap(space::SM)
                .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                .child(note(
                    crate::i18n::t("Looking for apps that play sound"),
                    look,
                ))
                .into_any_element(),
            Apps::Failed(e) => {
                error_line("apps-error", crate::i18n::tf("{0}.", &[e]), look).into_any_element()
            }
            Apps::Ready(apps) if apps.is_empty() => note(
                crate::i18n::t(
                    "No app plays sound now. Start a game, a call or a video and it shows here.",
                ),
                look,
            )
            .id("apps-empty")
            .into_any_element(),
            Apps::Ready(apps) => v_flex()
                .id("apps-list")
                .w_full()
                .border_1()
                .border_color(look.c(|p| p.border))
                .rounded(size::RADIUS)
                .children(apps.iter().enumerate().map(|(ix, app)| {
                    let route: String = if split {
                        app.route.label().to_string()
                    } else {
                        crate::i18n::t("Desktop").to_string()
                    };
                    h_flex()
                        .id(("audio-app", ix))
                        .h(size::LANE)
                        .px(space::MD)
                        .gap(space::MD)
                        .when(ix > 0, |el| {
                            el.border_t_1().border_color(look.c(|p| p.border))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(text::BODY)
                                .text_color(look.c(|p| p.text))
                                .child(app.name.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text_muted))
                                .child(route),
                        )
                }))
                .test_support()
                .into_any_element(),
        };
        let playing = setting_block(
            crate::i18n::t("Playing now"),
            Some(if split {
                crate::i18n::t("The track each app goes to in the next clip.").into()
            } else {
                crate::i18n::t("Split tracks is off: every app goes to one Desktop track.").into()
            }),
            list,
            look,
        );
        vec![split_row.into_any_element(), playing.into_any_element()]
    }

    /// The detected GPU: its name, the encoder and the profile in use. The
    /// wizard shows only this summary; Settings adds `reset` at the right.
    pub(super) fn gpu_summary(&self, reset: Option<AnyElement>, look: &Look) -> AnyElement {
        let mono = |id: &'static str, text: String| {
            div()
                .id(id)
                .font_family(look.mono_font())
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
                        revry_core::gpu::pick_gpu(&self.gpus)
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
                    .child(note(crate::i18n::t("Checking the GPU encoder"), look)),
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
            .children(reset)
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

    /// The rows of the GPU card of Settings: the summary with the
    /// Recommended reset, the GPU selector and software encoding.
    pub(super) fn gpu_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let already = setup::is_recommended(Category::Recording, &self.draft);
        let reset = recommended_button(
            "recommended",
            t("Reset to recommended"),
            t("Load the defaults of this GPU profile"),
            already,
            look,
            cx,
        )
        .on_click(cx.listener(|this, _, _, cx| this.reset_recommended(Category::Recording, cx)))
        .into_any_element();
        let current = self.draft.gpu.clone();
        let choices = setup::gpu_choices(&self.gpus, current.as_deref());
        let selected = setup::gpu_choice_index(&choices, current.as_deref());
        let values: Vec<Option<String>> = choices.iter().map(|(v, _)| v.clone()).collect();
        let entity = cx.entity();
        let selector = segmented(
            "gpu-choice",
            choices
                .into_iter()
                .map(|(value, label)| {
                    let tip = match value.as_deref() {
                        None => t("Revry picks the GPU: a discrete GPU with an encoder first"),
                        Some("igpu") => {
                            t("Encode on the integrated GPU and keep the other GPU free")
                        }
                        Some(_) => "",
                    };
                    let tip: SharedString = match value {
                        Some(pci) if tip.is_empty() => {
                            crate::i18n::tf("Encode on the GPU {0}", &[&pci]).into()
                        }
                        _ => tip.into(),
                    };
                    Segment::new(label, tip)
                })
                .collect(),
            selected,
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let value = values[ix].clone();
                entity.update(cx, |this, cx| this.edit(cx, |c| c.gpu = value));
            },
        );
        let software = self.draft.encode.software;
        vec![
            self.gpu_summary(Some(reset), look),
            setting_row(
                t("Encoding GPU"),
                Some(t("Auto uses the discrete GPU. Pick one to keep another free.").into()),
                selector,
                look,
            )
            .into_any_element(),
            setting_row(
                t("Software encoding"),
                Some(
                    t("For GPUs without a hardware encoder. Records on the CPU with libx264.")
                        .into(),
                ),
                Switch::new("encode-software")
                    .checked(software)
                    .label(if software { t("On") } else { t("Off") })
                    .tooltip(t("Encode on the CPU instead of the GPU"))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.encode.software = on);
                    })),
                look,
            )
            .into_any_element(),
        ]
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
        setting_row(
            crate::i18n::t("Clip folder"),
            Some(
                crate::i18n::t("~ means your home folder. Revry makes the folder when it saves.")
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
                    crate::i18n::tf("Revry reads it from the input devices as {0}.", &[t]).into()
                }
                (Some(_), _) if !save => {
                    crate::i18n::t("Your desktop has no key for it yet.").into()
                }
                (Some(_), _) => crate::i18n::t(
                    "No backend bound the key. Bind `revry clip` in your compositor.",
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
            v_flex()
                .id(("hotkey-wayland", field as usize))
                .gap(space::SM)
                .child(caps_row)
                .child(note(status, look))
                .when(save, |el| {
                    el.child(note(
                        if portal {
                            crate::i18n::t("Click Change shortcut to pick a new key in your desktop's shortcut dialog.")
                        } else {
                            crate::i18n::t("On Wayland your desktop owns global keys, so Revry cannot record one. Change it in the shortcut settings of your desktop (Revry, Save a Revry clip), or bind `revry clip` in Sway, Hyprland or COSMIC.")
                        },
                        look,
                    ))
                })
                .test_support()
                .into_any_element()
        } else if self.recording_key == Some(field) {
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
                            this.start_key_recording(field, window, cx)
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
                        .child(note(format!("{volume} %"), look))
                        .test_support(),
                )
            })
            .when_some(self.cue_error.clone(), |el, e| {
                el.child(error_line("cue-error", e, look))
            });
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
        setting_row(
            t("Input devices"),
            Some(
                t("Read the key from /dev/input when your desktop has no shortcut portal (requires input group). Leave off for anti-cheat games.")
                    .into(),
            ),
            Switch::new("evdev")
                .checked(evdev)
                .label(if evdev { t("On") } else { t("Off") })
                .tooltip(t("Read the save key from the input devices"))
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    let on = *on;
                    this.edit(cx, |c| c.hotkey.evdev = on);
                })),
            look,
        )
        .into_any_element()
    }

    /// The three choices of the update mode. The wizard and About share
    /// them. Auto is off when this install cannot replace itself.
    pub(super) fn update_mode_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let can = self.opts.install.can_self_update();
        let blocked = self.opts.install.how_to_update();
        let details = [
            crate::i18n::t("Download and install new releases. A restart uses them."),
            crate::i18n::t("Check once a day and show a note when a release is out."),
            crate::i18n::t("Make no request to GitHub. You can still use Check for updates."),
        ];
        let choices = v_flex()
            .id("update-mode")
            .gap(space::XS)
            .children(
                UpdateMode::ALL
                    .into_iter()
                    .zip(details)
                    .map(|(mode, detail)| {
                        let selected = self.updates == mode;
                        let off = mode == UpdateMode::Auto && !can;
                        let tip = if off {
                            blocked
                                .unwrap_or(crate::i18n::t("This install cannot update itself."))
                                .to_string()
                        } else {
                            detail.to_string()
                        };
                        let detail = if off { tip.clone() } else { detail.to_string() };
                        Button::new(("update-mode", mode as usize))
                            .ghost()
                            .w_full()
                            .h_auto()
                            .py(space::XS)
                            .selected(selected)
                            .disabled(off)
                            .when(selected, |b| b.bg(look.c(|p| p.selected)))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_start()
                                    .gap(space::SM)
                                    .child(div().size(size::ICON).flex_shrink_0().when(
                                        selected,
                                        |el| {
                                            el.child(
                                                gpui_kit::component::Icon::new(IconName::Check)
                                                    .small()
                                                    .text_color(look.c(|p| p.text)),
                                            )
                                        },
                                    ))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_start()
                                            .child(
                                                div()
                                                    .w_full()
                                                    .whitespace_normal()
                                                    .text_left()
                                                    .text_size(text::BODY)
                                                    .text_color(look.c(|p| p.text))
                                                    .child(mode.label()),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .whitespace_normal()
                                                    .text_left()
                                                    .text_size(text::DETAIL)
                                                    .text_color(look.c(|p| p.text_muted))
                                                    .child(detail),
                                            ),
                                    ),
                            )
                            .tooltip(tip)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.updates = mode;
                                cx.emit(SetupEvent::Updates(mode));
                                cx.notify();
                            }))
                    }),
            )
            .test_support();
        vec![
            setting_block(
                t("Update mode"),
                Some(t("How Revry gets new releases.").into()),
                choices.w_full(),
                look,
            )
            .into_any_element(),
        ]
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
        setting_row(
            crate::i18n::t("Format"),
            Some(crate::i18n::t("MKV keeps every audio track and survives a crash.").into()),
            control,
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
                WindowAppearance::Light | WindowAppearance::VibrantLight => {
                    ThemeName::DaylightPaper
                }
                WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeName::default(),
            };
            if theme != self.look.0 {
                cx.emit(SetupEvent::Look(Some(theme), None));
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
        div().size_full().track_focus(&self.focus).child(page)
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

/// One row of the picker without its button: icon, title and process
/// name, and a Game tag.
fn running_row(app: &RunningApp, ix: usize, added: bool, look: &Look) -> Stateful<Div> {
    let icon: AnyElement = match &app.icon {
        Some(path) => {
            let title = app.title.clone();
            let look = *look;
            img(path.clone())
                .size(size::TARGET)
                .rounded(size::RADIUS)
                .object_fit(ObjectFit::Contain)
                .with_fallback(move || letter_icon(&title, &look))
                .into_any_element()
        }
        None => letter_icon(&app.title, look),
    };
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
                        .font_family(look.mono_font())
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
        .when(added, |el| el.opacity(0.6))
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
