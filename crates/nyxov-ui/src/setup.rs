//! Rules of the first-launch wizard and the settings (pure). The views in
//! `ui/wizard.rs` and `ui/settings.rs` call these functions, so unit tests
//! cover the rules without a window.

use std::path::Path;

use nyxov_core::gpu::{GpuChoice, PciGpu};
use nyxov_core::ipc::DaemonInfo;
use nyxov_core::profile::{GpuProfile, Vendor};
use nyxov_core::{CaptureMode, Config, ContainerKind, HotkeyConfig};

/// The cards of the first-launch wizard. The language and the theme
/// follow the system, so no card asks for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// What to record, and the detected GPU.
    Welcome,
    Audio,
    /// Clip folder, format, save key and sound.
    Keys,
    Updates,
}

impl Step {
    pub const ALL: [Self; 4] = [Self::Welcome, Self::Audio, Self::Keys, Self::Updates];

    pub fn title(self) -> &'static str {
        use crate::i18n::t;
        match self {
            Self::Welcome => t("What to record"),
            Self::Audio => t("Audio tracks"),
            Self::Keys => t("Saving clips"),
            Self::Updates => t("Startup and updates"),
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn next(self) -> Option<Self> {
        Self::ALL.get(self.index() + 1).copied()
    }

    pub fn prev(self) -> Option<Self> {
        self.index().checked_sub(1).map(|i| Self::ALL[i])
    }

    pub fn is_last(self) -> bool {
        self.next().is_none()
    }
}

/// Why the wizard cannot leave `step`, if it cannot. The text goes into the
/// tooltip of the disabled Next button.
pub fn step_block(step: Step, config: &Config) -> Option<&'static str> {
    match step {
        Step::Welcome => match &config.capture {
            CaptureMode::Allowlist { apps } if apps.is_empty() => {
                Some(crate::i18n::t("Add at least one app, or choose Desktop."))
            }
            _ => None,
        },
        Step::Keys if config.save_dir.as_os_str().is_empty() => {
            Some(crate::i18n::t("Choose a folder for your clips."))
        }
        Step::Keys if parse_hotkey(&config.hotkey.save_clip).is_err() => {
            Some(crate::i18n::t("Set a save key first."))
        }
        _ => None,
    }
}

/// The wizard shows on first launch only: when `config.toml` does not
/// exist yet. A config that does not parse is not a first launch.
pub fn is_first_launch(config_path: &Path) -> bool {
    !config_path.exists()
}

/// Add an app to the allowlist. Returns the reason if the name is not
/// usable.
pub fn add_app(apps: &mut Vec<String>, name: &str) -> Result<(), &'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Err(crate::i18n::t(
            "Type the process name of the app, for example cs2.",
        ));
    }
    if name.contains('/') {
        return Err(crate::i18n::t("Type the process name, not a path."));
    }
    if apps.iter().any(|a| a.eq_ignore_ascii_case(name)) {
        return Err(crate::i18n::t("This app is already in the list."));
    }
    apps.push(name.to_string());
    Ok(())
}

/// Settings tabs. The sidebar of the settings page lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Capture,
    Audio,
    Clips,
    Hotkeys,
    Notify,
    App,
    Troubleshooting,
    System,
}

impl Category {
    pub const ALL: [Self; 8] = [
        Self::Capture,
        Self::Audio,
        Self::Clips,
        Self::Hotkeys,
        Self::Notify,
        Self::App,
        Self::Troubleshooting,
        Self::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Capture => crate::i18n::t("Capture & Video"),
            Self::Audio => crate::i18n::t("Audio"),
            Self::Clips => crate::i18n::t("Clips & Storage"),
            Self::Hotkeys => crate::i18n::t("Hotkeys"),
            Self::Notify => crate::i18n::t("Notifications"),
            Self::App => crate::i18n::t("App & Appearance"),
            Self::Troubleshooting => crate::i18n::t("Troubleshooting"),
            Self::System => crate::i18n::t("System & About"),
        }
    }

    /// True when the tab edits the `config.toml` draft (and so shows the
    /// save bar). App & Appearance lives in `ui.toml`; System holds actions.
    pub fn in_config(self) -> bool {
        !matches!(self, Self::App | Self::System)
    }
}

/// Load the default values of one tab into `config`: every daemon value
/// its page shows. Capture goes back to the values of the GPU profile.
/// Clips keeps the clip folder.
pub fn reset_recommended(category: Category, config: &mut Config) {
    let d = Config::default();
    match category {
        Category::Capture => {
            config.capture = d.capture;
            config.profile = None;
            config.gpu = None;
            config.buffer_seconds = None;
            config.buffer_storage = None;
            config.pause_when_locked = d.pause_when_locked;
            config.direct_capture = d.direct_capture;
            config.encode = Default::default();
        }
        Category::Audio => {
            config.audio_preset = d.audio_preset;
            config.audio_split = d.audio_split;
            config.record_mic = d.record_mic;
            config.mic_noise_suppression = d.mic_noise_suppression;
            config.audio_exclude = d.audio_exclude;
        }
        Category::Clips => {
            config.container = d.container;
            config.organize_by_game = d.organize_by_game;
            config.auto_delete = d.auto_delete;
            config.auto_delete_days = d.auto_delete_days;
            config.auto_delete_gb = d.auto_delete_gb;
        }
        Category::Hotkeys => config.hotkey = HotkeyConfig::default(),
        Category::Notify => {
            config.save_cue = d.save_cue;
            config.cue_sound = d.cue_sound;
            config.cue_volume = d.cue_volume;
            config.key_cue = d.key_cue;
            config.notify = d.notify;
            config.notify_warnings = d.notify_warnings;
            config.overlay = d.overlay;
        }
        Category::Troubleshooting => config.debug = Default::default(),
        Category::App | Category::System => {}
    }
}

/// True when `config` already has the default values of `category`.
pub fn is_recommended(category: Category, config: &Config) -> bool {
    let mut reset = config.clone();
    reset_recommended(category, &mut reset);
    reset == *config
}

/// Reset all settings: the defaults, but the clip folder stays so the
/// library keeps its clips.
pub fn reset_all(config: &Config) -> Config {
    Config {
        save_dir: config.save_dir.clone(),
        ..Config::default()
    }
}

/// Buffer lengths of the simple control, in seconds.
pub const BUFFER_CHOICES: [u32; 5] = [15, 30, 60, 120, 300];
/// Frame rates of the simple control.
pub const FPS_CHOICES: [u32; 3] = [30, 60, 120];

/// The quality steps of the simple control. The value is a CQP or VBR
/// target quality: lower is better and bigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Smallest,
    Small,
    Balanced,
    High,
    Best,
}

impl Quality {
    pub const ALL: [Self; 5] = [
        Self::Smallest,
        Self::Small,
        Self::Balanced,
        Self::High,
        Self::Best,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Smallest => crate::i18n::t("Tiny"),
            Self::Small => crate::i18n::t("Small"),
            Self::Balanced => crate::i18n::t("Balanced"),
            Self::High => crate::i18n::t("High"),
            Self::Best => crate::i18n::t("Best"),
        }
    }

    /// The config value for this step. Balanced is the profile value, so
    /// it writes no override.
    pub fn value(self, base: u32) -> Option<u32> {
        match self {
            Self::Smallest => Some(base + QUALITY_SMALLEST),
            Self::Small => Some(base + QUALITY_SMALL),
            Self::Balanced => None,
            Self::High => Some(base.saturating_sub(QUALITY_HIGH)),
            Self::Best => Some(base.saturating_sub(QUALITY_BEST)),
        }
    }

    /// The step that a config value shows. `None` for a custom value.
    pub fn of(value: Option<u32>, base: u32) -> Option<Self> {
        match value {
            None => Some(Self::Balanced),
            Some(v) => Self::ALL
                .into_iter()
                .find(|q| q.value(base).unwrap_or(base) == v),
        }
    }
}

/// High and Best are this much below the profile value.
const QUALITY_HIGH: u32 = 4;
const QUALITY_BEST: u32 = 8;
/// Small and Smallest are this much above the profile value.
const QUALITY_SMALL: u32 = 6;
const QUALITY_SMALLEST: u32 = 10;
/// The quality value when no profile is known (the encoder default QP).
pub const DEFAULT_QUALITY: u32 = 22;

/// The quality value of a profile: its CQP value, else its VBR target.
pub fn base_quality(profile: Option<&GpuProfile>) -> u32 {
    profile
        .and_then(|p| p.recommended.cqp_value.or(p.recommended.target_quality))
        .unwrap_or(DEFAULT_QUALITY)
}

/// Choices of the advanced encoder controls: (config value, label).
pub const CODECS: [(&str, &str); 3] = [("h264", "H.264"), ("hevc", "HEVC"), ("av1", "AV1")];
pub const RATE_CONTROLS: [(&str, &str); 3] = [("cqp", "CQP"), ("vbr", "VBR"), ("cbr", "CBR")];
pub const NVENC_PRESETS: [&str; 7] = ["p1", "p2", "p3", "p4", "p5", "p6", "p7"];
/// Limits of the advanced number fields.
pub const QUALITY_RANGE: (u32, u32) = (1, 51);
pub const BITRATE_RANGE: (u32, u32) = (1_000, 200_000);
pub const BFRAMES_MAX: u32 = 4;
pub const GOP_RANGE: (u32, u32) = (1, 10);
/// Replay length in seconds: 5 s to 1 hour.
pub const BUFFER_RANGE: (u32, u32) = (5, 3600);
/// Frame rate in frames per second.
pub const FPS_RANGE: (u32, u32) = (1, 240);

/// Read a replay length: seconds (`90`) or minutes and seconds (`1:30`).
pub fn parse_length(text: &str) -> Option<u32> {
    let t = text.trim();
    let whole = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    match t.split_once(':') {
        Some((m, s)) => {
            let (m, s) = (whole(m)?, whole(s)?);
            (s < 60).then(|| m.checked_mul(60)?.checked_add(s))?
        }
        None => whole(t),
    }
}

/// The video bitrate of the encode in kbit/s, or `None` when it is not
/// fixed: CQP has no bitrate. Without a GPU profile only the overrides
/// count.
pub fn video_bitrate_kbps(
    profile: Option<&GpuProfile>,
    over: &nyxov_core::config::EncodeOverrides,
) -> Option<u32> {
    let (rate_control, kbps) = match profile {
        Some(p) => {
            let mut rec = p.recommended.clone();
            over.apply(&mut rec);
            (rec.rate_control, rec.average_bitrate)
        }
        None => (over.rate_control.clone()?, over.bitrate_kbps),
    };
    if rate_control.eq_ignore_ascii_case("cqp") {
        return None;
    }
    kbps.filter(|b| *b > 0)
}

/// RAM that the video of the buffer needs, as text: `About 90 MB at 12 Mbit/s`.
pub fn buffer_ram_text(kbps: u32, seconds: u32) -> String {
    let mb = f64::from(kbps) * f64::from(seconds) / 8000.0;
    let size = if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else {
        format!("{mb:.0} MB")
    };
    let rate = f64::from(kbps) / 1000.0;
    crate::i18n::tf(
        "About {0} of video at {1} Mbit/s.",
        &[&size, &format!("{rate:.1}")],
    )
}

/// What the UI knows about the GPU: from the daemon (`Info`), else from
/// its own probe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuReport {
    /// PCI id `vendor:device`.
    pub gpu: Option<String>,
    pub vendor: Option<Vendor>,
    pub recommended: Option<GpuProfile>,
    pub error: Option<String>,
}

impl From<&DaemonInfo> for GpuReport {
    fn from(info: &DaemonInfo) -> Self {
        Self {
            gpu: info.gpu.clone(),
            vendor: info.vendor,
            recommended: info.recommended.clone(),
            error: info.profile_error.clone(),
        }
    }
}

/// Probe the GPU in the UI process, for the wizard when no daemon runs.
/// The same steps as the daemon: PCI ids, the live encoder probe (it opens
/// and closes a small encoder), the profile pick and the B-frame limit.
pub fn probe_gpu() -> GpuReport {
    let gpus = nyxov_core::gpu::probe_system();
    let (picked, caps) = nyxov_encode::select_gpu(
        &gpus,
        nyxov_core::gpu::auto_gpu(&gpus, nyxov_core::gpu::display_gpu()),
        false,
    );
    let vendor = picked.and_then(|g| g.vendor());
    let set = nyxov_core::ProfileSet::builtin();
    let recommended =
        nyxov_core::gpu::resolve_profile(&set, picked.as_slice(), None, caps.as_ref()).map(|p| {
            let mut p = p.clone();
            if let Some(c) = &caps {
                c.limit(&mut p.recommended);
            }
            p
        });
    let error = recommended.is_none().then(|| {
        crate::i18n::t("No GPU encoder found. Recording on the CPU (libx264), which can lower game FPS. Run nyxov doctor.").to_string()
    });
    GpuReport {
        gpu: picked.map(|g| g.pci_id()),
        vendor,
        recommended,
        error,
    }
}

pub fn vendor_label(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Nvidia => "NVIDIA",
        Vendor::Amd => "AMD",
        Vendor::Intel => "Intel",
    }
}

/// The encoder that records: `NVENC`, `VA-API`, or the CPU encoder.
pub fn encoder_label(vendor: Option<Vendor>, software: bool) -> &'static str {
    match vendor {
        _ if software => "libx264 (CPU)",
        Some(Vendor::Nvidia) => "NVENC",
        Some(Vendor::Amd) if cfg!(windows) => "AMF",
        Some(Vendor::Intel) if cfg!(windows) => "Quick Sync",
        Some(_) => "VA-API",
        None => "",
    }
}

/// A detected GPU in one line: `NVIDIA 10de:2684`, with a mark for an
/// integrated GPU.
pub fn gpu_label(gpu: &PciGpu) -> String {
    let vendor = gpu.vendor().map_or("GPU", vendor_label);
    if gpu.is_discrete() {
        format!("{vendor} {}", gpu.pci_id())
    } else {
        crate::i18n::tf("{0} {1} (integrated)", &[&vendor, &gpu.pci_id()])
    }
}

/// A GPU for the Encoder control: vendor and product name, for example
/// `NVIDIA GeForce RTX 2060 Rev. A`. The PCI id stands in for an unknown
/// name.
pub fn gpu_title(gpu: &PciGpu) -> String {
    let vendor = gpu.vendor().map_or("GPU", vendor_label);
    let name = nyxov_core::gpu::gpu_name(gpu).unwrap_or_else(|| gpu.pci_id());
    if gpu.is_discrete() {
        format!("{vendor} {name}")
    } else {
        crate::i18n::tf("{0} {1} (integrated)", &[&vendor, &name])
    }
}

/// One value of the Encoder control: the config `gpu` value and whether
/// the CPU encodes (`encode.software`).
pub type EncoderValue = (Option<String>, bool);

/// The choices of the Encoder control: Auto, each GPU, then the CPU. An
/// `igpu` value or a PCI id in the config that no GPU has stays a choice,
/// so it shows.
pub fn encoder_choices(gpus: &[PciGpu], current: Option<&str>) -> Vec<(EncoderValue, String)> {
    let mut out = vec![((None, false), crate::i18n::t("Auto").to_string())];
    let choice = GpuChoice::parse(current);
    if choice == GpuChoice::Igpu {
        out.push(((Some("igpu".into()), false), "iGPU".into()));
    }
    for g in gpus.iter().filter(|g| g.vendor().is_some()) {
        out.push(((Some(g.pci_id()), false), gpu_title(g)));
    }
    if let (GpuChoice::Pci(..), Some(v)) = (choice, current)
        && encoder_index(&out, current, false).is_none()
    {
        let v = v.trim().to_ascii_lowercase();
        out.push(((Some(v.clone()), false), v));
    }
    out.push(((None, true), "CPU (libx264)".into()));
    out
}

/// Apply a choice of `encoder_choices` to the config. The CPU leaves the
/// GPU value alone.
pub fn set_encoder(config: &mut Config, gpu: Option<String>, cpu: bool) {
    config.encode.software = cpu;
    if !cpu {
        config.gpu = gpu;
    }
}

/// The choice of `encoder_choices` that the config selects. The CPU wins
/// over the GPU value.
pub fn encoder_index(
    choices: &[(EncoderValue, String)],
    gpu: Option<&str>,
    software: bool,
) -> Option<usize> {
    if software {
        return choices.iter().position(|((_, cpu), _)| *cpu);
    }
    let want = GpuChoice::parse(gpu);
    choices
        .iter()
        .position(|((v, cpu), _)| !cpu && GpuChoice::parse(v.as_deref()) == want)
}

/// A readable name of a profile generation.
pub fn generation_label(generation: &str) -> String {
    match generation {
        "volta_tu117" => "GTX 1650 class (TU117)".into(),
        "turing" => "Turing (RTX 20, GTX 16)".into(),
        "ampere" => "Ampere (RTX 30)".into(),
        "ada" => "Ada (RTX 40 or newer)".into(),
        "rdna1" => "RDNA 1 (RX 5000)".into(),
        "rdna2" => "RDNA 2 (RX 6000)".into(),
        "rdna3" => "RDNA 3 (RX 7000)".into(),
        "rdna4" => "RDNA 4 (RX 9000)".into(),
        "qsv" => "Quick Sync".into(),
        "apu" => "Ryzen APU (integrated)".into(),
        "igpu" => "Intel integrated".into(),
        other => other.to_string(),
    }
}

/// Label of a codec value.
pub fn codec_label(codec: &str) -> &str {
    CODECS
        .iter()
        .find(|(v, _)| v.eq_ignore_ascii_case(codec))
        .map_or(codec, |(_, l)| l)
}

/// One line with the recording values of a profile.
pub fn profile_summary(p: &GpuProfile) -> String {
    let r = &p.recommended;
    let rc = r.rate_control.to_ascii_uppercase();
    let quality = r
        .cqp_value
        .or(r.target_quality)
        .map_or(String::new(), |q| format!(" {q}"));
    let codec = codec_label(&r.codec);
    crate::i18n::tf(
        "{0} · {1}{2} · {3} fps · {4} s buffer",
        &[&codec, &rc, &quality, &r.fps, &r.buffer_seconds],
    )
}

/// Capture mode labels for the summary of the wizard.
pub fn capture_summary(mode: &CaptureMode) -> String {
    match mode {
        CaptureMode::Desktop { monitor } if monitor == "active" => {
            crate::i18n::t("Desktop, the active monitor").into()
        }
        CaptureMode::Desktop { monitor } => crate::i18n::tf("Desktop, monitor {0}", &[monitor]),
        CaptureMode::Allowlist { apps } => crate::i18n::tf("While {0} runs", &[&apps.join(", ")]),
        CaptureMode::Manual => crate::i18n::t("Manual").into(),
    }
}

pub fn container_label(c: ContainerKind) -> &'static str {
    match c {
        ContainerKind::Mkv => "MKV",
        ContainerKind::Mp4 => "MP4",
    }
}

/// The key name of the daemon format for a key name of GPUI.
fn daemon_key(key: &str) -> Option<String> {
    let alias = if key.eq_ignore_ascii_case("printscreen") {
        "print"
    } else {
        key
    };
    nyxov_core::hotkey::normalize_key(alias)
}

/// Modifier state of a recorded key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

/// The hotkey text (for example `Alt+F10`) of a recorded key. Returns the
/// reason when the daemon cannot bind it.
pub fn hotkey_text(mods: Mods, key: &str) -> Result<String, &'static str> {
    let key = daemon_key(key).ok_or(crate::i18n::t(
        "Nyxov cannot bind this key. Try a letter, digit, F key or arrow.",
    ))?;
    let mut parts: Vec<&str> = Vec::new();
    for (on, name) in [
        (mods.ctrl, "Ctrl"),
        (mods.alt, "Alt"),
        (mods.shift, "Shift"),
        (mods.logo, "Super"),
    ] {
        if on {
            parts.push(name);
        }
    }
    parts.push(&key);
    Ok(parts.join("+"))
}

/// Parse a hotkey text like the daemon does. Returns the parts for the key
/// caps.
pub fn parse_hotkey(text: &str) -> Result<Vec<String>, &'static str> {
    let parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let Some((key, mods)) = parts.split_last() else {
        return Err(crate::i18n::t("No key is set."));
    };
    let mut out = Vec::new();
    for m in mods {
        let name = match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl",
            "alt" => "Alt",
            "shift" => "Shift",
            "super" | "logo" | "meta" | "win" => "Super",
            _ => return Err(crate::i18n::t("The key has an unknown modifier.")),
        };
        out.push(name.to_string());
    }
    out.push(daemon_key(key).ok_or(crate::i18n::t("The key is not one that Nyxov can bind."))?);
    Ok(out)
}

/// An in-app shortcut in the GPUI form (`ctrl-shift-z`) for a recorded
/// key. `None` for a bare modifier.
pub fn shortcut_text(mods: Mods, key: &str) -> Option<String> {
    if key.is_empty() || matches!(key, "control" | "alt" | "shift" | "platform" | "fn") {
        return None;
    }
    let mut out = String::new();
    for (on, name) in [
        (mods.ctrl, "ctrl-"),
        (mods.alt, "alt-"),
        (mods.shift, "shift-"),
        (mods.logo, "cmd-"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(key);
    Some(out)
}

/// A GPUI shortcut as the key caps read it: `ctrl-shift-z` is `Ctrl+Shift+Z`.
pub fn shortcut_label(keys: &str) -> String {
    let (mods, key) = match keys.rsplit_once('-') {
        // `ctrl--` binds the minus key.
        Some((m, "")) => (m.strip_suffix('-').unwrap_or(m), "-"),
        Some((m, k)) => (m, k),
        None => ("", keys),
    };
    let key = match key {
        "space" => "Space".to_string(),
        "escape" => "Esc".to_string(),
        "left" => "\u{2190}".to_string(),
        "right" => "\u{2192}".to_string(),
        "up" => "\u{2191}".to_string(),
        "down" => "\u{2193}".to_string(),
        k => {
            let mut c = k.chars();
            c.next()
                .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
        }
    };
    mods.split('-')
        .filter(|m| !m.is_empty())
        .map(|m| match m {
            "ctrl" => "Ctrl",
            "alt" => "Alt",
            "shift" => "Shift",
            _ => "Super",
        })
        .chain([key.as_str()])
        .collect::<Vec<_>>()
        .join("+")
}

/// The desktop session of the UI. The GlobalShortcuts portal owns the key
/// on Wayland, so the key recorder works only on X11.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    Wayland,
    X11,
}

impl Session {
    pub fn detect() -> Self {
        let set = |n: &str| std::env::var_os(n).is_some_and(|v| !v.is_empty());
        if set("WAYLAND_DISPLAY") {
            Self::Wayland
        } else {
            Self::X11
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn steps_walk_in_order() {
        assert_eq!(Step::ALL.len(), 4);
        assert_eq!(Step::Welcome.prev(), None);
        assert_eq!(Step::Welcome.next(), Some(Step::Audio));
        assert_eq!(Step::Audio.next(), Some(Step::Keys));
        assert_eq!(Step::Keys.next(), Some(Step::Updates));
        assert_eq!(Step::Updates.next(), None);
        assert!(Step::Updates.is_last());
        assert_eq!(Step::Updates.prev(), Some(Step::Keys));
        let walked: Vec<Step> = std::iter::successors(Some(Step::Welcome), |s| s.next()).collect();
        assert_eq!(walked, Step::ALL);
    }

    #[test]
    fn step_rules_block_until_fixed() {
        let mut c = Config::default();
        assert_eq!(step_block(Step::Welcome, &c), None);
        c.capture = CaptureMode::Allowlist { apps: Vec::new() };
        assert!(step_block(Step::Welcome, &c).is_some());
        if let CaptureMode::Allowlist { apps } = &mut c.capture {
            add_app(apps, "cs2").unwrap();
        }
        assert_eq!(step_block(Step::Welcome, &c), None);
        assert_eq!(step_block(Step::Keys, &c), None);
        c.save_dir = PathBuf::new();
        assert!(step_block(Step::Keys, &c).is_some());
        c.save_dir = PathBuf::from("/tmp/clips");
        c.hotkey.save_clip = "Alt+".into();
        assert!(step_block(Step::Keys, &c).is_some());
        assert_eq!(step_block(Step::Audio, &c), None);
    }

    #[test]
    fn first_launch_is_a_missing_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nyxov/config.toml");
        assert!(is_first_launch(&path));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not toml [").unwrap();
        assert!(!is_first_launch(&path));
    }

    #[test]
    fn allowlist_names_are_checked() {
        let mut apps = Vec::new();
        assert!(add_app(&mut apps, "  ").is_err());
        assert!(add_app(&mut apps, "/usr/bin/cs2").is_err());
        add_app(&mut apps, " cs2 ").unwrap();
        assert!(add_app(&mut apps, "CS2").is_err());
        add_app(&mut apps, "dota2").unwrap();
        assert_eq!(apps, ["cs2", "dota2"]);
    }

    #[test]
    fn recommended_resets_one_category() {
        let mut c = Config {
            buffer_seconds: Some(30),
            buffer_storage: Some(nyxov_core::BufferStorage::Disk),
            profile: Some("ada".into()),
            gpu: Some("igpu".into()),
            capture: CaptureMode::Manual,
            audio_split: false,
            save_cue: false,
            ..Config::default()
        };
        c.encode.fps = Some(30);
        assert!(!is_recommended(Category::Capture, &c));
        reset_recommended(Category::Capture, &mut c);
        assert!(is_recommended(Category::Capture, &c));
        assert_eq!(c.encode, Default::default());
        assert_eq!(c.gpu, None);
        assert_eq!(c.buffer_storage, None);
        assert_eq!(c.capture, CaptureMode::default());
        // Other categories keep their values.
        assert!(!c.audio_split && !c.save_cue);
        reset_recommended(Category::Audio, &mut c);
        assert!(c.audio_split && !c.save_cue);
        assert!(is_recommended(Category::App, &c));
        // Clips covers the whole page but the folder.
        c.save_dir = "/clips".into();
        c.organize_by_game = true;
        c.cue_sound = nyxov_core::config::CueSound::Retro;
        c.cue_volume = 20;
        c.key_cue = false;
        c.notify_warnings = false;
        c.overlay.enabled = true;
        assert!(!is_recommended(Category::Clips, &c));
        reset_recommended(Category::Clips, &mut c);
        assert!(is_recommended(Category::Clips, &c));
        assert!(!c.organize_by_game && !c.save_cue);
        assert!(!is_recommended(Category::Notify, &c));
        reset_recommended(Category::Notify, &mut c);
        assert!(is_recommended(Category::Notify, &c) && c.save_cue);
        assert_eq!(c.save_dir, std::path::Path::new("/clips"));
        // Reset all keeps only the folder.
        c.audio_split = false;
        let all = reset_all(&c);
        assert_eq!(all.save_dir, std::path::Path::new("/clips"));
        assert!(all.audio_split);
        assert_eq!(Category::ALL.iter().filter(|c| c.in_config()).count(), 6);
    }

    #[test]
    fn shortcuts_record_and_read_well() {
        let ctrl_shift = Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        };
        assert_eq!(
            shortcut_text(ctrl_shift, "z").as_deref(),
            Some("ctrl-shift-z")
        );
        assert_eq!(
            shortcut_text(Mods::default(), "space").as_deref(),
            Some("space")
        );
        assert_eq!(shortcut_text(ctrl_shift, "shift"), None);
        assert_eq!(shortcut_label("ctrl-shift-z"), "Ctrl+Shift+Z");
        assert_eq!(shortcut_label("space"), "Space");
        assert_eq!(shortcut_label("escape"), "Esc");
        assert_eq!(shortcut_label("?"), "?");
        assert_eq!(shortcut_label("ctrl--"), "Ctrl+-");
        assert_eq!(shortcut_label("left"), "\u{2190}");
    }

    #[test]
    fn lengths_parse_as_seconds_or_minutes() {
        assert_eq!(parse_length("90"), Some(90));
        assert_eq!(parse_length(" 1:30 "), Some(90));
        assert_eq!(parse_length("0:05"), Some(5));
        assert_eq!(parse_length("30:00"), Some(1800));
        assert_eq!(parse_length("1:75"), None);
        assert_eq!(parse_length("1:"), None);
        assert_eq!(parse_length(":30"), None);
        assert_eq!(parse_length("-5"), None);
        assert_eq!(parse_length("1:2:3"), None);
        assert_eq!(parse_length("abc"), None);
        assert_eq!(parse_length(""), None);
    }

    #[test]
    fn buffer_estimate_needs_a_bitrate() {
        assert_eq!(
            buffer_ram_text(12_000, 60),
            "About 90 MB of video at 12.0 Mbit/s."
        );
        assert_eq!(
            buffer_ram_text(50_000, 1800),
            "About 11.2 GB of video at 50.0 Mbit/s."
        );
        let set = nyxov_core::ProfileSet::builtin();
        let p = set.profiles().first();
        let mut over = nyxov_core::config::EncodeOverrides {
            rate_control: Some("cqp".into()),
            bitrate_kbps: Some(10_000),
            ..Default::default()
        };
        assert_eq!(video_bitrate_kbps(p, &over), None);
        over.rate_control = Some("vbr".into());
        assert_eq!(video_bitrate_kbps(p, &over), Some(10_000));
        assert_eq!(video_bitrate_kbps(None, &over), Some(10_000));
        over.rate_control = None;
        assert_eq!(video_bitrate_kbps(None, &over), None);
    }

    #[test]
    fn quality_steps_map_to_values() {
        assert_eq!(Quality::Balanced.value(22), None);
        assert_eq!(Quality::High.value(22), Some(18));
        assert_eq!(Quality::Small.value(22), Some(28));
        assert_eq!(Quality::Best.value(22), Some(14));
        for q in Quality::ALL {
            assert_eq!(Quality::of(q.value(22), 22), Some(q));
        }
        assert_eq!(Quality::of(None, 22), Some(Quality::Balanced));
        assert_eq!(Quality::of(Some(22), 22), Some(Quality::Balanced));
        assert_eq!(Quality::of(Some(18), 22), Some(Quality::High));
        assert_eq!(Quality::of(Some(25), 22), None);
        assert_eq!(base_quality(None), DEFAULT_QUALITY);
    }

    #[test]
    fn hotkeys_match_the_daemon_format() {
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        assert_eq!(hotkey_text(alt, "f10").unwrap(), "Alt+F10");
        let all = Mods {
            ctrl: true,
            alt: true,
            shift: true,
            logo: true,
        };
        assert_eq!(hotkey_text(all, "s").unwrap(), "Ctrl+Alt+Shift+Super+S");
        assert_eq!(hotkey_text(Mods::default(), "f9").unwrap(), "F9");
        assert_eq!(hotkey_text(Mods::default(), "home").unwrap(), "Home");
        assert_eq!(hotkey_text(Mods::default(), "pageup").unwrap(), "PageUp");
        assert_eq!(hotkey_text(alt, "delete").unwrap(), "Alt+Delete");
        assert_eq!(hotkey_text(Mods::default(), "left").unwrap(), "Left");
        assert!(hotkey_text(alt, "tab").is_err());
        assert_eq!(hotkey_text(alt, "printscreen").unwrap(), "Alt+Print");
        assert_eq!(hotkey_text(Mods::default(), "mouse3").unwrap(), "Mouse3");
        assert_eq!(hotkey_text(Mods::default(), "mouse4").unwrap(), "Mouse4");
        assert_eq!(hotkey_text(alt, "back").unwrap(), "Alt+Mouse4");
        assert_eq!(hotkey_text(Mods::default(), "forward").unwrap(), "Mouse5");
        assert_eq!(parse_hotkey("Alt+F10").unwrap(), ["Alt", "F10"]);
        assert_eq!(
            parse_hotkey("ctrl+shift+s").unwrap(),
            ["Ctrl", "Shift", "S"]
        );
        assert!(parse_hotkey("Hyper+F1").is_err());
        assert!(parse_hotkey("Alt+").is_err());
    }

    #[test]
    fn encoder_choices_list_auto_each_gpu_and_cpu() {
        let uhd = PciGpu {
            vendor_id: 0x8086,
            device_id: 0x9bc5,
            vram_bytes: None,
        };
        let rtx = PciGpu {
            vendor_id: 0x10de,
            device_id: 0x2684,
            vram_bytes: None,
        };
        let c = encoder_choices(&[uhd, rtx], None);
        let values: Vec<(Option<&str>, bool)> =
            c.iter().map(|((v, cpu), _)| (v.as_deref(), *cpu)).collect();
        assert_eq!(
            values,
            [
                (None, false),
                (Some("8086:9bc5"), false),
                (Some("10de:2684"), false),
                (None, true)
            ]
        );
        assert!(c[2].1.starts_with("NVIDIA "));
        assert_eq!(c[3].1, "CPU (libx264)");
        assert_eq!(encoder_index(&c, None, false), Some(0));
        assert_eq!(encoder_index(&c, Some("10DE:2684"), false), Some(2));
        // The CPU wins over a GPU value.
        assert_eq!(encoder_index(&c, Some("10DE:2684"), true), Some(3));
        // `igpu` and a GPU that is gone stay choices.
        let c = encoder_choices(&[rtx], Some("igpu"));
        assert_eq!(encoder_index(&c, Some("igpu"), false), Some(1));
        let c = encoder_choices(&[rtx], Some("1002:73bf"));
        assert_eq!(encoder_index(&c, Some("1002:73bf"), false), Some(2));
        assert_eq!(c.len(), 4);
        assert_eq!(gpu_label(&uhd), "Intel 8086:9bc5 (integrated)");
        assert_eq!(encoder_label(Some(Vendor::Nvidia), false), "NVENC");
        assert_eq!(encoder_label(Some(Vendor::Nvidia), true), "libx264 (CPU)");
    }

    #[test]
    fn labels_read_well() {
        assert_eq!(generation_label("turing"), "Turing (RTX 20, GTX 16)");
        assert_eq!(generation_label("x"), "x");
        let set = nyxov_core::ProfileSet::builtin();
        let p = set
            .profiles()
            .iter()
            .find(|p| p.architecture.generation == "turing")
            .unwrap();
        assert_eq!(profile_summary(p), "HEVC · CQP 20 · 60 fps · 60 s buffer");
    }
}
