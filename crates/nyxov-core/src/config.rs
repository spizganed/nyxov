//! User config: `$XDG_CONFIG_HOME/nyxov/config.toml`.
//!
//! A missing file gives the defaults. A missing key gives its default.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Table};

use crate::cleanup::{Cleanup, Limits};
use crate::profile::Recommended;

/// What the daemon captures, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum CaptureMode {
    /// Buffer one monitor all the time.
    Desktop {
        /// X11 monitor: `active` (focused window's monitor) or a monitor
        /// number from 1. On Wayland the portal dialog chooses the monitor.
        #[serde(default = "default_monitor")]
        monitor: String,
    },
    /// Buffer only while an app from `apps` runs. Names are process names
    /// (`/proc/<pid>/comm` or the base name of the executable).
    Allowlist {
        #[serde(default)]
        apps: Vec<String>,
    },
    /// Buffer only after `nyxov resume` (or the tray or hotkey).
    Manual,
}

fn default_monitor() -> String {
    "active".into()
}

impl Default for CaptureMode {
    fn default() -> Self {
        Self::Desktop {
            monitor: default_monitor(),
        }
    }
}

/// Where the replay buffer stores encoded GOP payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BufferStorage {
    /// Keep all encoded packets in memory (recommended; avoids drive wear).
    #[default]
    Ram,
    /// Spill completed GOP payloads to temporary files under the cache dir.
    Disk,
}

/// Clip container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContainerKind {
    /// Matroska. Recordings always use it (a cut-off file still plays).
    Mkv,
    /// Fragmented MP4, the default for clips: they get shared, and MP4
    /// plays almost everywhere.
    #[default]
    Mp4,
}

impl ContainerKind {
    /// File extension without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
        }
    }
}

/// Audio track preset for routing and mixer setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioPreset {
    /// Separate track per app + Mic + All.
    #[default]
    Separate,
    /// Game + Discord/voice chat + Mic (excludes browsers & music/media).
    GameDiscordMic,
    /// Game + Mic only (excludes voice chat, browsers & music/media).
    GameMic,
    /// Game audio only (no Mic, excludes voice chat, browsers & music/media).
    GameOnly,
    /// One single combined audio track (Desktop + Mic mixed into one `All` track).
    SingleTrack,
}

impl AudioPreset {
    pub const ALL: [Self; 5] = [
        Self::Separate,
        Self::GameDiscordMic,
        Self::GameMic,
        Self::GameOnly,
        Self::SingleTrack,
    ];
}

/// The built-in save sound. All are synthesized; `Off` plays nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CueSound {
    /// Two rising bell tones (the sound before presets existed).
    #[default]
    Chime,
    SoftPop,
    Click,
    Broadcast,
    Retro,
    Off,
}

impl CueSound {
    pub const ALL: [Self; 6] = [
        Self::Chime,
        Self::SoftPop,
        Self::Click,
        Self::Broadcast,
        Self::Retro,
        Self::Off,
    ];

    /// The config value, for example `soft_pop`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Chime => "chime",
            Self::SoftPop => "soft_pop",
            Self::Click => "click",
            Self::Broadcast => "broadcast",
            Self::Retro => "retro",
            Self::Off => "off",
        }
    }

    /// The sound with the config value `name`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// The screen corner of the on-screen note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Self; 4] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];
}

/// What the on-screen note tells about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverlayEvent {
    Clip,
    Recording,
    Buffer,
    Marker,
    Warnings,
}

/// The `[overlay]` table: a small note on the screen, off by default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub enabled: bool,
    pub corner: Corner,
    /// How long a note stays. `seconds` in the file, clamped to 0.5-5.
    #[serde(rename = "seconds", with = "overlay_seconds")]
    pub millis: u32,
    pub events: Vec<OverlayEvent>,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            corner: Corner::default(),
            millis: 1800,
            events: vec![
                OverlayEvent::Clip,
                OverlayEvent::Recording,
                OverlayEvent::Buffer,
                OverlayEvent::Marker,
                OverlayEvent::Warnings,
            ],
        }
    }
}

impl OverlayConfig {
    /// True when no value is set.
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Milliseconds, written as seconds.
mod overlay_seconds {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(millis: &u32, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(f64::from(*millis) / 1000.0)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
        // The cast saturates, and NaN gives 0.
        Ok(((f64::deserialize(d)? * 1000.0).round() as u32).clamp(500, 5000))
    }
}

/// Global hotkey settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    /// Save-clip key, for example `Alt+F10`. The default is Alt+F9 on
    /// GNOME (see `gnome::default_save_key`), else Alt+F10.
    pub save_clip: String,
    /// Pause or resume the replay buffer. Empty: no key. The default is
    /// Alt+F11 on GNOME (it uses Alt+F8 to resize), else Alt+F8.
    pub toggle_buffer: String,
    /// Start or stop a full recording. Empty: no key. The default is
    /// Alt+F12 on GNOME (it uses Alt+F7 to move), else Alt+F7.
    pub toggle_recording: String,
    /// Save only the last `save_last_seconds`. Empty (the default): no key.
    pub save_last: String,
    /// The clip length of `save_last`.
    pub save_last_seconds: u32,
    /// Mark this moment in the full recording. Empty (the default): no key.
    pub marker: String,
    /// Read keys from `/dev/input/event*`. The user must be in the
    /// `input` group. Off by default.
    pub evdev: bool,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        Self {
            save_clip: crate::gnome::default_save_key(&desktop).into(),
            toggle_buffer: crate::gnome::default_toggle_buffer_key(&desktop).into(),
            toggle_recording: crate::gnome::default_toggle_recording_key(&desktop).into(),
            save_last: String::new(),
            save_last_seconds: 30,
            marker: String::new(),
            evdev: false,
        }
    }
}

/// Encoder settings that replace the GPU profile `[recommended]` values.
/// A key that is not set keeps the profile value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EncodeOverrides {
    /// `h264`, `hevc` or `av1`.
    pub codec: Option<String>,
    /// `cqp`, `vbr` or `cbr`.
    pub rate_control: Option<String>,
    /// CQP value (rate control `cqp`) or VBR target quality. Lower is better.
    pub quality: Option<u32>,
    /// Average bitrate in kbit/s for VBR and CBR.
    pub bitrate_kbps: Option<u32>,
    /// NVENC preset `p1` to `p7`. VA-API ignores it.
    pub preset: Option<String>,
    pub b_frames: Option<u32>,
    pub keyframe_interval_sec: Option<u32>,
    pub fps: Option<u32>,
    /// Record with libx264 instead of the GPU encoder, for GPUs without
    /// one (RX 6400, RX 6500 XT). Costs CPU time.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub software: bool,
    /// Linux, NVIDIA driver: install an app profile that keeps the GPU in
    /// P0 while the daemon's CUDA context lives.
    #[serde(skip_serializing_if = "is_true")]
    pub nvidia_keep_p0: bool,
}

fn is_true(b: &bool) -> bool {
    *b
}

impl Default for EncodeOverrides {
    fn default() -> Self {
        Self {
            codec: None,
            rate_control: None,
            quality: None,
            bitrate_kbps: None,
            preset: None,
            b_frames: None,
            keyframe_interval_sec: None,
            fps: None,
            software: false,
            nvidia_keep_p0: true,
        }
    }
}

impl EncodeOverrides {
    /// True when no value is set.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Write the set values into `rec`. `quality` goes to `cqp_value` when
    /// the resulting rate control is `cqp`, else to `target_quality`.
    pub fn apply(&self, rec: &mut Recommended) {
        if let Some(v) = &self.codec {
            rec.codec.clone_from(v);
        }
        if let Some(v) = &self.rate_control {
            rec.rate_control.clone_from(v);
        }
        if let Some(q) = self.quality {
            if rec.rate_control == "cqp" {
                rec.cqp_value = Some(q);
            } else {
                rec.target_quality = Some(q);
            }
        }
        if let Some(v) = self.bitrate_kbps {
            rec.average_bitrate = Some(v);
        }
        if let Some(v) = &self.preset {
            rec.nvenc_preset = Some(v.clone());
        }
        if let Some(v) = self.b_frames {
            rec.b_frames = v;
        }
        if let Some(v) = self.keyframe_interval_sec {
            rec.keyframe_interval_sec = v;
        }
        if let Some(v) = self.fps {
            rec.fps = v;
        }
        if self.preset.is_none() {
            rec.nvenc_preset = rec.preset_at(rec.fps);
        }
    }
}

/// The valid range of `buffer_seconds` and `hotkey.save_last_seconds`
/// (1 s to 1 h).
pub const BUFFER_SECONDS: std::ops::RangeInclusive<u32> = 1..=3600;
/// The valid range of `encode.fps`.
pub const FPS: std::ops::RangeInclusive<u32> = 1..=240;
/// The valid range of `encode.keyframe_interval_sec`.
pub const KEYFRAME_INTERVAL_SEC: std::ops::RangeInclusive<u32> = 1..=60;

/// The user config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Clip folder. A leading `~/` means the home folder.
    pub save_dir: PathBuf,
    /// Save each clip and recording into `<save_dir>/<Game>/` (the
    /// focused game at save time; `Desktop` when none is known).
    pub organize_by_game: bool,
    pub capture: CaptureMode,
    pub container: ContainerKind,
    /// Audio track preset (default: separate tracks per app).
    pub audio_preset: AudioPreset,
    /// Split app audio into one track per active application (plus All and Mic).
    pub audio_split: bool,
    /// Record the default microphone as the Mic track.
    pub record_mic: bool,
    /// Suppress background noise on the microphone (RNNoise).
    pub mic_noise_suppression: bool,
    /// App names/binaries excluded from audio capture ("Never record").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub audio_exclude: Vec<String>,
    pub hotkey: HotkeyConfig,
    /// Play a short sound when a clip is saved.
    pub save_cue: bool,
    /// Which sound `save_cue` plays. `off` is the same as `save_cue = false`.
    pub cue_sound: CueSound,
    /// Loudness of the save sound in percent. 50 is the normal sound and 100
    /// is twice that; a value out of 0-100 is clamped. Up to 0.3.2 the key was
    /// `cue_volume` and 100 was the normal sound.
    #[serde(rename = "cue_level", deserialize_with = "clamp_percent")]
    pub cue_volume: u8,
    /// Play a short sound when a key pauses or resumes the buffer, or starts
    /// or stops a recording. `cue_volume` sets its loudness too.
    pub key_cue: bool,
    /// Show a desktop notification when a clip is saved.
    pub notify: bool,
    /// Show a desktop notification when something goes wrong: the capture or
    /// a recording stopped, a clip failed, the disk is almost full.
    pub notify_warnings: bool,
    #[serde(skip_serializing_if = "OverlayConfig::is_default")]
    pub overlay: OverlayConfig,
    /// Pause the replay buffer while the session is locked. A full
    /// recording keeps it running.
    pub pause_when_locked: bool,
    /// Linux, Wayland: take the picture from the screen without the desktop.
    /// Needs `nyxov setup-direct-capture` once. Off by default: programs of
    /// the user can then read the screen too.
    pub direct_capture: bool,
    /// Move old clips to the Trash after a save, by the limits below. Linux
    /// only. See [`crate::cleanup`].
    pub auto_delete: bool,
    /// Clips older than this many days go. Empty or 0: no age limit.
    pub auto_delete_days: Option<u32>,
    /// The oldest clips go while all clips are over this many GB. Empty or
    /// 0: no size limit.
    pub auto_delete_gb: Option<u32>,
    /// Profile generation to use (for example `turing`). Empty: probe.
    pub profile: Option<String>,
    /// The GPU that encodes: `auto` (the default), `igpu`, or a PCI ID
    /// `vendor:device` such as `8086:9a49`. See `gpu::GpuChoice`.
    pub gpu: Option<String>,
    /// Replay length in seconds. Empty: the profile value.
    pub buffer_seconds: Option<u32>,
    /// Replay buffer storage (`ram` or `disk`). Empty: the profile value.
    pub buffer_storage: Option<BufferStorage>,
    /// Encoder values that replace the profile values.
    #[serde(skip_serializing_if = "EncodeOverrides::is_empty")]
    pub encode: EncodeOverrides,
    /// Debug switches. Each one is the config form of a `NYXOV_*`
    /// variable; the variable wins when both are set. See [`crate::debug`].
    #[serde(skip_serializing_if = "DebugConfig::is_empty")]
    pub debug: DebugConfig,
}

/// The settings that apply without a daemon restart, sent by
/// `Request::SetLive`. A plain struct: `Config` has `skip_serializing_if`
/// fields, which `postcard` cannot read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSettings {
    /// The clip folder, resolved (`~/` expanded).
    pub save_dir: PathBuf,
    pub organize_by_game: bool,
    pub container: ContainerKind,
    pub save_cue: bool,
    pub cue_sound: CueSound,
    pub cue_volume: u8,
    pub key_cue: bool,
    pub notify: bool,
    pub notify_warnings: bool,
    pub overlay: OverlayConfig,
    pub pause_when_locked: bool,
    /// `auto_delete`, `None` while it is off.
    pub cleanup: Option<Cleanup>,
}

/// The `[debug]` table. A key that is not set changes nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DebugConfig {
    /// Windows capture backend: `wgc` or `dxgi` (`NYXOV_CAPTURE`).
    pub capture: Option<String>,
    /// `false` copies frames through the CPU (`NYXOV_GPU_FRAMES=0`).
    pub gpu_frames: Option<bool>,
    /// `false` gives NVENC RGB frames on Linux (`NYXOV_NV12=0`).
    pub nv12: Option<bool>,
    /// `key=value,...` encoder options (`NYXOV_NVENC`).
    pub nvenc: Option<String>,
    /// `key=value,...` Opus options (`NYXOV_OPUS`).
    pub opus: Option<String>,
    /// `capture=N,encode=N` thread priorities (`NYXOV_PRIO`).
    pub prio: Option<String>,
    /// Log level (`NYXOV_LOG`).
    pub log_level: Option<String>,
}

impl DebugConfig {
    /// True when no value is set.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            save_dir: default_save_dir(),
            organize_by_game: false,
            capture: CaptureMode::default(),
            container: ContainerKind::default(),
            audio_preset: AudioPreset::default(),
            audio_split: true,
            record_mic: true,
            mic_noise_suppression: false,
            audio_exclude: Vec::new(),
            hotkey: HotkeyConfig::default(),
            save_cue: true,
            cue_sound: CueSound::Chime,
            cue_volume: 50,
            key_cue: true,
            notify: false,
            notify_warnings: true,
            overlay: OverlayConfig::default(),
            pause_when_locked: true,
            direct_capture: false,
            auto_delete: false,
            auto_delete_days: None,
            auto_delete_gb: None,
            profile: None,
            gpu: None,
            buffer_seconds: None,
            buffer_storage: None,
            encode: EncodeOverrides::default(),
            debug: DebugConfig::default(),
        }
    }
}

/// Config load error.
#[derive(Debug)]
pub enum ConfigError {
    Io(PathBuf, std::io::Error),
    Parse(PathBuf, Box<toml::de::Error>),
    /// `save` found a file that is not valid TOML. It is not overwritten.
    Edit(PathBuf, Box<toml_edit::TomlError>),
    Write(PathBuf, std::io::Error),
    /// The file parses, but a value is out of its range.
    Invalid(PathBuf, String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(p, e) => write!(f, "cannot read {}: {e}", p.display()),
            Self::Parse(p, e) => write!(f, "cannot parse {}: {e}", p.display()),
            Self::Edit(p, e) => write!(
                f,
                "cannot parse {} (not changed, fix it first): {e}",
                p.display()
            ),
            Self::Write(p, e) => write!(f, "cannot write {}: {e}", p.display()),
            Self::Invalid(p, e) => write!(f, "bad value in {}: {e}", p.display()),
        }
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    /// True when `new` changes a setting that only a restart of the daemon
    /// applies. The save folder, `organize_by_game`, the container, the
    /// sounds, the notifications, `[overlay]`, `pause_when_locked` and
    /// `auto_delete` apply live (`Request::SetLive`).
    pub fn restart_needed(&self, new: &Config) -> bool {
        let live = Config {
            save_dir: self.save_dir.clone(),
            organize_by_game: self.organize_by_game,
            container: self.container,
            save_cue: self.save_cue,
            cue_sound: self.cue_sound,
            cue_volume: self.cue_volume,
            key_cue: self.key_cue,
            notify: self.notify,
            notify_warnings: self.notify_warnings,
            overlay: self.overlay.clone(),
            pause_when_locked: self.pause_when_locked,
            auto_delete: self.auto_delete,
            auto_delete_days: self.auto_delete_days,
            auto_delete_gb: self.auto_delete_gb,
            ..new.clone()
        };
        live != *self
    }

    /// The settings that apply live.
    pub fn live(&self) -> LiveSettings {
        LiveSettings {
            save_dir: self.resolved_save_dir(),
            organize_by_game: self.organize_by_game,
            container: self.container,
            save_cue: self.save_cue,
            cue_sound: self.cue_sound,
            cue_volume: self.cue_volume,
            key_cue: self.key_cue,
            notify: self.notify,
            notify_warnings: self.notify_warnings,
            overlay: self.overlay.clone(),
            pause_when_locked: self.pause_when_locked,
            // The UI puts its own `ui.toml` in.
            cleanup: self.auto_delete.then(|| Cleanup {
                limits: self.cleanup_limits(),
                ui_toml: ui_path(),
            }),
        }
    }

    /// The limits of `auto_delete`, also while it is off.
    pub fn cleanup_limits(&self) -> Limits {
        Limits {
            days: self.auto_delete_days,
            gb: self.auto_delete_gb,
        }
    }

    /// Parse TOML text.
    pub fn from_toml(text: &str) -> Result<Self, toml::de::Error> {
        /// The key of 0.3.2 and older, where 100 was the normal loudness.
        #[derive(Deserialize)]
        struct Old {
            cue_level: Option<toml::Value>,
            #[serde(default, deserialize_with = "clamp_some_percent")]
            cue_volume: Option<u8>,
        }
        let mut config: Self = toml::from_str(text)?;
        let old: Old = toml::from_str(text)?;
        if let (None, Some(volume)) = (old.cue_level, old.cue_volume) {
            config.cue_volume = volume.div_ceil(2);
        }
        Ok(config)
    }

    /// Load `path`. A missing file gives the defaults. A value out of its
    /// range (see [`Config::validate`]) is an error.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let config = match std::fs::read_to_string(path) {
            Ok(text) => {
                Self::from_toml(&text).map_err(|e| ConfigError::Parse(path.into(), Box::new(e)))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(ConfigError::Io(path.into(), e)),
        };
        config
            .validate()
            .map_err(|e| ConfigError::Invalid(path.into(), e))?;
        Ok(config)
    }

    /// Check the values that the encoder cannot use. An encoder that
    /// cannot open fails each pipeline start, and each start opens a new
    /// portal session.
    pub fn validate(&self) -> Result<(), String> {
        let range = |key: &str, v: Option<u32>, r: std::ops::RangeInclusive<u32>| match v {
            Some(v) if !r.contains(&v) => {
                Err(format!("{key} = {v} is not in {}..={}", r.start(), r.end()))
            }
            _ => Ok(()),
        };
        let one_of = |key: &str, v: &Option<String>, allowed: &[&str]| match v {
            Some(v) if !allowed.contains(&v.as_str()) => {
                Err(format!("{key} = {v:?} is not one of {allowed:?}"))
            }
            _ => Ok(()),
        };
        let e = &self.encode;
        range("buffer_seconds", self.buffer_seconds, BUFFER_SECONDS)?;
        range(
            "hotkey.save_last_seconds",
            Some(self.hotkey.save_last_seconds),
            BUFFER_SECONDS,
        )?;
        range("encode.fps", e.fps, FPS)?;
        range(
            "encode.keyframe_interval_sec",
            e.keyframe_interval_sec,
            KEYFRAME_INTERVAL_SEC,
        )?;
        one_of("encode.codec", &e.codec, &["h264", "hevc", "av1"])?;
        one_of(
            "encode.rate_control",
            &e.rate_control,
            &["cqp", "vbr", "cbr"],
        )?;
        one_of("debug.capture", &self.debug.capture, &["wgc", "dxgi"])?;
        one_of(
            "debug.log_level",
            &self.debug.log_level,
            &["error", "warn", "info", "debug", "trace"],
        )
    }

    /// Write the config to `path` and keep what the user wrote there:
    /// comments, key order and keys that Nyxov does not know. A key that
    /// Nyxov knows and that this config does not set is removed. A file
    /// that does not parse is not changed. A symlink stays: the write
    /// goes to its target.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let target = path
            .is_symlink()
            .then(|| std::fs::canonicalize(path).ok())
            .flatten();
        let path = target.as_deref().unwrap_or(path);
        let write_err = |e| ConfigError::Write(path.into(), e);
        let old = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(ConfigError::Io(path.into(), e)),
        };
        let mut doc: DocumentMut = old
            .parse()
            .map_err(|e| ConfigError::Edit(path.into(), Box::new(e)))?;
        let new_text = toml::to_string(self).map_err(|e| write_err(io::Error::other(e)))?;
        let new: DocumentMut = new_text
            .parse()
            .map_err(|e: toml_edit::TomlError| write_err(io::Error::other(e)))?;
        merge(doc.as_table_mut(), new.as_table(), "");

        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir).map_err(write_err)?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".config.toml.")
            .tempfile_in(dir)
            .map_err(write_err)?;
        io::Write::write_all(&mut tmp, doc.to_string().as_bytes()).map_err(write_err)?;
        // A crash after the rename must not leave an empty config.
        tmp.as_file().sync_all().map_err(write_err)?;
        #[cfg(windows)]
        {
            let mut attempt = 0;
            loop {
                match tmp.persist(path) {
                    Ok(_) => break,
                    Err(e) if attempt < 9 && e.error.kind() == io::ErrorKind::PermissionDenied => {
                        attempt += 1;
                        tmp = e.file;
                        std::thread::sleep(std::time::Duration::from_millis(8));
                    }
                    Err(e) => return Err(write_err(e.error)),
                }
            }
        }
        #[cfg(not(windows))]
        tmp.persist(path).map_err(|e| write_err(e.error))?;
        Ok(())
    }

    /// `save_dir` with `~` expanded to `home`.
    pub fn save_dir_in(&self, home: Option<&Path>) -> PathBuf {
        expand_home(&self.save_dir, home)
    }

    /// `save_dir` with `~` expanded to `$HOME`.
    pub fn resolved_save_dir(&self) -> PathBuf {
        self.save_dir_in(home_dir().as_deref())
    }
}

fn clamp_percent<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    Ok(i64::deserialize(d)?.clamp(0, 100) as u8)
}

fn clamp_some_percent<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    clamp_percent(d).map(Some)
}

/// The keys of each table that Nyxov writes. `save` removes these when the
/// config does not set them. `table` is the dotted name; "" is the root.
fn known_keys(table: &str) -> &'static [&'static str] {
    match table {
        "" => &[
            "save_dir",
            "organize_by_game",
            "capture",
            "container",
            "audio_preset",
            "audio_split",
            "record_mic",
            "mic_noise_suppression",
            "audio_exclude",
            "hotkey",
            "save_cue",
            "cue_sound",
            "cue_level",
            "cue_volume",
            "key_cue",
            "notify",
            "notify_warnings",
            "overlay",
            "pause_when_locked",
            "direct_capture",
            "auto_delete",
            "auto_delete_days",
            "auto_delete_gb",
            "profile",
            "gpu",
            "buffer_seconds",
            "buffer_storage",
            "encode",
            "debug",
        ],
        "capture" => &["mode", "monitor", "apps"],
        "hotkey" => &[
            "save_clip",
            "toggle_buffer",
            "toggle_recording",
            "save_last",
            "save_last_seconds",
            "marker",
            "evdev",
        ],
        "overlay" => &["enabled", "corner", "seconds", "events"],
        "encode" => &[
            "codec",
            "rate_control",
            "quality",
            "bitrate_kbps",
            "preset",
            "b_frames",
            "keyframe_interval_sec",
            "fps",
            "software",
            "nvidia_keep_p0",
        ],
        "debug" => &[
            "capture",
            "gpu_frames",
            "nv12",
            "nvenc",
            "opus",
            "prio",
            "log_level",
        ],
        _ => &[],
    }
}

/// Copy the keys of `new` into `old`. An equal value stays as the user
/// wrote it. A changed value keeps its comments. Known keys that `new` lacks
/// are removed; a table that this empties is removed too.
fn merge(old: &mut Table, new: &Table, name: &str) {
    let child = |key: &str| {
        if name.is_empty() {
            key.to_string()
        } else {
            format!("{name}.{key}")
        }
    };
    for (key, item) in new {
        match (old.get_mut(key), item) {
            (Some(Item::Table(o)), Item::Table(n)) => merge(o, n, &child(key)),
            // An inline table the user wrote: merge as a table, keep its extra keys.
            (Some(slot @ Item::Value(toml_edit::Value::InlineTable(_))), Item::Table(n)) => {
                if let Ok(mut o) = std::mem::take(slot).into_table() {
                    merge(&mut o, n, &child(key));
                    *slot = Item::Table(o);
                }
            }
            (Some(Item::Value(o)), Item::Value(n)) => {
                if o.to_string().trim() != n.to_string().trim() {
                    let mut value = n.clone();
                    *value.decor_mut() = o.decor().clone();
                    *o = value;
                }
            }
            _ => {
                old.insert(key, item.clone());
            }
        }
    }
    for key in known_keys(name) {
        if new.contains_key(key) {
            continue;
        }
        if let Some(Item::Table(o)) = old.get_mut(key) {
            merge(o, &Table::new(), &child(key));
            if !o.is_empty() {
                continue;
            }
        }
        old.remove(key);
    }
}

/// Create `dir` and its parents. On Unix a folder this makes, and `dir`
/// itself, is closed to other users: it holds logs and crash reports.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)
}

/// File options that make a new file readable by its owner only (Unix).
pub fn private_options() -> std::fs::OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.mode(0o600);
        options
    }
    #[cfg(not(unix))]
    std::fs::OpenOptions::new()
}

/// Folder for Nyxov cache files: `%LOCALAPPDATA%\nyxov` on Windows,
/// `$XDG_CACHE_HOME/nyxov` (else `$HOME/.cache/nyxov`) on Unix.
pub fn cache_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("nyxov")
}

/// Folder for Nyxov state and the daemon log: `%LOCALAPPDATA%\nyxov` on
/// Windows, `$XDG_STATE_HOME/nyxov` (else `$HOME/.local/state/nyxov`) on
/// Unix. `NYXOV_STATE_DIR` overrides it (tests use it to keep off the real
/// state).
pub fn state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("NYXOV_STATE_DIR").filter(|d| !d.is_empty()) {
        return dir.into();
    }
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".local").join("state")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("nyxov")
}

/// The default clip folder: `Nyxov` in the Videos folder. On Windows that
/// is the Videos known folder, which OneDrive may move.
fn default_save_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(videos) = videos_dir() {
        return videos.join("Nyxov");
    }
    PathBuf::from("~/Videos/Nyxov")
}

#[cfg(windows)]
fn videos_dir() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    // SAFETY: on success the call gives a NUL-terminated wide string, which
    // is copied and then freed once.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok()?;
        let dir = PathBuf::from(std::ffi::OsString::from_wide(p.as_wide()));
        CoTaskMemFree(Some(p.0 as *const _));
        Some(dir).filter(|d| d.is_absolute())
    }
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
    }
}

fn expand_home(path: &Path, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~"), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path.to_path_buf(),
    }
}

/// Config path: `$XDG_CONFIG_HOME/nyxov/config.toml`, else
/// `$HOME/.config/nyxov/config.toml` (on Windows: `%APPDATA%\nyxov\config.toml`).
pub fn config_path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join("AppData").join("Roaming")))
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("nyxov").join("config.toml")
}

/// UI preferences path: `ui.toml` next to `config.toml`.
pub fn ui_path() -> PathBuf {
    config_path().with_file_name("ui.toml")
}

/// Clip file name for a local time: `Nyxov_YYYY-MM-DD_HH-MM-SS.<ext>`.
pub fn clip_file_name(time: &jiff::civil::DateTime, container: ContainerKind) -> String {
    format!(
        "Nyxov_{}.{}",
        time.strftime("%Y-%m-%d_%H-%M-%S"),
        container.extension()
    )
}

/// True for a name that [`reserve_clip_path`] gives. A renamed, shrunk or
/// exported clip has another name.
pub fn is_clip_name(name: &str) -> bool {
    [ContainerKind::Mkv, ContainerKind::Mp4].iter().any(|c| {
        let ext = format!(".{}", c.extension());
        let Some(stem) = name.strip_suffix(&ext) else {
            return false;
        };
        // `Nyxov_YYYY-MM-DD_HH-MM-SS`, then `_2`, `_3`, ... or nothing.
        let Some((base, n)) = stem.split_at_checked(25) else {
            return false;
        };
        let numbered = n
            .strip_prefix('_')
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|v| v >= 2 && n == format!("_{v}"));
        (n.is_empty() || numbered)
            && jiff::civil::DateTime::strptime("Nyxov_%Y-%m-%d_%H-%M-%S", base)
                .is_ok_and(|t| clip_file_name(&t, *c) == format!("{base}{ext}"))
    })
}

/// `name` as a folder name that is valid on Windows and Linux: characters
/// that Windows forbids become spaces, leading dots and trailing dots and
/// spaces go, a reserved device name (`CON`, `COM1`, ...) gets a `_`, and
/// the length is capped. An empty result is `Desktop`.
pub fn folder_name(name: &str) -> String {
    const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let joined: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(64)
        .collect();
    let mut out = joined
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .trim()
        .to_string();
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = |p: &str| {
        stem.strip_prefix(p)
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    if RESERVED.contains(&stem.as_str()) || device("COM") || device("LPT") {
        out.insert(stem.len(), '_');
    }
    if out.is_empty() {
        "Desktop".into()
    } else {
        out
    }
}

/// The bytes that this user can still write in the folder `dir`. `None` when
/// the system does not tell. Can be slow on a network drive.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: all-zero is a valid `statvfs`.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` ends with NUL and `st` is writable.
        if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)] // The field types differ per target.
        Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    }
    #[cfg(windows)]
    {
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut free = 0u64;
        let path = windows::core::HSTRING::from(dir);
        // SAFETY: `path` ends with NUL and `free` is writable.
        unsafe { GetDiskFreeSpaceExW(&path, Some(&mut free), None, None) }.ok()?;
        Some(free)
    }
}

/// Reserve a free clip path in `dir` for the current local time: create
/// the empty file with `create_new`, so two callers never get one path.
/// If the name is taken (two clips in one second), a `_2`, `_3`, ...
/// suffix is added. The caller writes the clip over the empty file and
/// removes it on failure.
pub fn reserve_clip_path(dir: &Path, container: ContainerKind) -> io::Result<PathBuf> {
    let now = jiff::ZonedDateTime::now().datetime();
    let name = clip_file_name(&now, container);
    let ext = container.extension();
    let stem = name.trim_end_matches(&format!(".{ext}"));
    for n in 1u32.. {
        let file = if n == 1 {
            name.clone()
        } else {
            format!("{stem}_{n}.{ext}")
        };
        let path = dir.join(file);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("the suffix loop only ends with a return")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn free_space_of_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(free_space(tmp.path()).is_some_and(|b| b > 0));
        assert_eq!(free_space(&tmp.path().join("missing")), None);
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_and_file_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("a/b");
        create_private_dir(&dir).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        let file = dir.join("x.log");
        private_options()
            .create(true)
            .append(true)
            .open(&file)
            .unwrap();
        assert_eq!(mode(&file), 0o600);
    }

    #[test]
    fn debug_table_loads_validates_and_keeps_unknown_keys() {
        let c = Config::from_toml(
            "[debug]\ncapture = \"dxgi\"\nnv12 = true\nlog_level = \"debug\"\nfuture = 1\n",
        )
        .unwrap();
        assert_eq!(c.debug.capture.as_deref(), Some("dxgi"));
        assert_eq!(c.debug.nv12, Some(true));
        assert!(c.validate().is_ok());
        assert!(Config::default().debug.is_empty());
        for bad in ["capture = \"x\"", "log_level = \"loud\""] {
            let c = Config::from_toml(&format!("[debug]\n{bad}\n")).unwrap();
            assert!(c.validate().unwrap_err().contains("debug."), "{bad}");
        }
    }

    #[test]
    fn only_pipeline_settings_need_a_restart() {
        let old = Config::default();
        assert!(!old.restart_needed(&old.clone()));
        let live = Config {
            save_dir: "/elsewhere".into(),
            organize_by_game: !old.organize_by_game,
            container: ContainerKind::Mp4,
            save_cue: !old.save_cue,
            cue_sound: CueSound::Click,
            cue_volume: 5,
            key_cue: !old.key_cue,
            notify: !old.notify,
            notify_warnings: !old.notify_warnings,
            overlay: OverlayConfig {
                enabled: true,
                ..Default::default()
            },
            pause_when_locked: !old.pause_when_locked,
            auto_delete: !old.auto_delete,
            auto_delete_days: Some(30),
            auto_delete_gb: Some(100),
            ..old.clone()
        };
        assert!(!old.restart_needed(&live));
        let buffer = Config {
            buffer_seconds: Some(12),
            ..old.clone()
        };
        assert!(old.restart_needed(&buffer));
        let direct = Config {
            direct_capture: true,
            ..old.clone()
        };
        assert!(old.restart_needed(&direct));
        // The encoder choice is a pipeline setting.
        let mut gpu = old.clone();
        gpu.gpu = Some("10de:1f08".into());
        assert!(old.restart_needed(&gpu));
        let mut cpu = old.clone();
        cpu.encode.software = true;
        assert!(old.restart_needed(&cpu));
        let mut hotkey = old.clone();
        hotkey.hotkey.toggle_buffer = "Alt+F9".into();
        assert!(old.restart_needed(&hotkey));
    }

    #[test]
    fn empty_file_gives_defaults() {
        let c = Config::from_toml("").unwrap();
        assert_eq!(c, Config::default());
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        assert_eq!(c.hotkey.save_clip, crate::gnome::default_save_key(&desktop));
        let want = crate::gnome::default_toggle_buffer_key(&desktop);
        assert_eq!(c.hotkey.toggle_buffer, want);
        let parsed = crate::hotkey::Hotkey::parse(&c.hotkey.toggle_buffer).unwrap();
        assert!(parsed.mods.alt && parsed.key == want.strip_prefix("Alt+").unwrap());
        let want = crate::gnome::default_toggle_recording_key(&desktop);
        assert_eq!(c.hotkey.toggle_recording, want);
        let parsed = crate::hotkey::Hotkey::parse(&c.hotkey.toggle_recording).unwrap();
        assert!(parsed.mods.alt && parsed.key == want.strip_prefix("Alt+").unwrap());
        assert_eq!(
            (c.hotkey.save_last.as_str(), c.hotkey.save_last_seconds),
            ("", 30)
        );
        assert_eq!(c.hotkey.marker, "");
        assert!(c.save_cue && c.audio_split && !c.notify && !c.hotkey.evdev);
        assert!(!c.mic_noise_suppression && c.pause_when_locked);
        assert!(!c.direct_capture, "only the user may turn it on");
        // An old config with only `save_cue` keeps the old sound.
        assert_eq!(c.cue_sound, CueSound::Chime);
        assert_eq!(c.container, ContainerKind::Mp4);
        assert_eq!(c.buffer_storage, None);
        assert_eq!(c.audio_preset, AudioPreset::Separate);
        assert_eq!(
            c.capture,
            CaptureMode::Desktop {
                monitor: "active".into()
            }
        );
    }

    #[test]
    fn parses_all_modes() {
        let c = Config::from_toml("[capture]\nmode = \"allowlist\"\napps = [\"cs2\", \"dota2\"]\n")
            .unwrap();
        assert_eq!(
            c.capture,
            CaptureMode::Allowlist {
                apps: vec!["cs2".into(), "dota2".into()]
            }
        );
        let c = Config::from_toml("[capture]\nmode = \"manual\"\n").unwrap();
        assert_eq!(c.capture, CaptureMode::Manual);
        let c = Config::from_toml("[capture]\nmode = \"desktop\"\nmonitor = \"2\"\n").unwrap();
        assert_eq!(
            c.capture,
            CaptureMode::Desktop {
                monitor: "2".into()
            }
        );
    }

    #[test]
    fn parses_other_keys() {
        let c = Config::from_toml(
            r#"
            save_dir = "/data/clips"
            organize_by_game = true
            container = "mp4"
            audio_preset = "game-discord-mic"
            audio_split = false
            record_mic = false
            mic_noise_suppression = true
            save_cue = false
            cue_sound = "soft_pop"
            notify = true
            pause_when_locked = false
            direct_capture = true
            profile = "turing"
            gpu = "1002:743F"
            buffer_seconds = 30
            buffer_storage = "disk"
            [hotkey]
            save_clip = "Ctrl+Shift+S"
            toggle_buffer = "Ctrl+F8"
            toggle_recording = ""
            save_last = "Alt+F6"
            save_last_seconds = 15
            marker = "Alt+F5"
            evdev = true
            [encode]
            software = true
            "#,
        )
        .unwrap();
        assert_eq!(c.save_dir, PathBuf::from("/data/clips"));
        assert!(c.organize_by_game && !Config::default().organize_by_game);
        assert_eq!(c.container, ContainerKind::Mp4);
        assert_eq!(c.audio_preset, AudioPreset::GameDiscordMic);
        assert!(!c.audio_split && !c.record_mic && !c.save_cue && c.notify && c.hotkey.evdev);
        assert!(Config::default().record_mic);
        assert!(c.mic_noise_suppression && !Config::default().mic_noise_suppression);
        assert!(!c.pause_when_locked && !c.live().pause_when_locked);
        assert!(c.direct_capture);
        assert_eq!(c.profile.as_deref(), Some("turing"));
        assert_eq!(c.buffer_seconds, Some(30));
        assert_eq!(c.buffer_storage, Some(BufferStorage::Disk));
        assert_eq!(c.hotkey.save_clip, "Ctrl+Shift+S");
        assert_eq!(c.hotkey.toggle_buffer, "Ctrl+F8");
        assert_eq!(c.cue_sound, CueSound::SoftPop);
        assert_eq!(c.hotkey.toggle_recording, "");
        assert_eq!(c.hotkey.save_last, "Alt+F6");
        assert_eq!(c.hotkey.save_last_seconds, 15);
        assert_eq!(c.hotkey.marker, "Alt+F5");
        assert_eq!(c.gpu.as_deref(), Some("1002:743F"));
        assert!(c.encode.software);
        // Defaults: auto GPU, hardware encoder.
        let d = Config::default();
        assert_eq!((d.gpu, d.encode.software), (None, false));
        // An unknown gpu value still loads; the pick falls back to auto.
        let c = Config::from_toml("gpu = \"fastest\"\n").unwrap();
        assert_eq!(c.validate(), Ok(()));
    }

    #[test]
    fn cue_volume_defaults_and_clamps() {
        assert_eq!(Config::from_toml("").unwrap().cue_volume, 50);
        let volume =
            |v: &str| Config::from_toml(&format!("cue_level = {v}\n")).map(|c| c.cue_volume);
        assert_eq!(volume("35").unwrap(), 35);
        assert_eq!(volume("0").unwrap(), 0);
        assert_eq!(volume("250").unwrap(), 100);
        assert_eq!(volume("-5").unwrap(), 0);
        assert!(volume("\"loud\"").is_err());
        // An old config sounds as loud as before.
        for (old, now) in [("100", 50), ("35", 18), ("1", 1), ("0", 0), ("250", 50)] {
            let c = Config::from_toml(&format!("cue_volume = {old}\n")).unwrap();
            assert_eq!(c.cue_volume, now, "{old}");
        }
        let both = Config::from_toml("cue_volume = 100\ncue_level = 80\n").unwrap();
        assert_eq!(both.cue_volume, 80);
        // Saving writes the new key only.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "cue_volume = 100\n").unwrap();
        Config::load(&path).unwrap().save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("cue_volume"), "{text}");
        assert_eq!(Config::load(&path).unwrap().cue_volume, 50);
    }

    #[test]
    fn key_cue_is_on_until_turned_off() {
        assert!(Config::from_toml("").unwrap().key_cue);
        let c = Config::from_toml("key_cue = false\n").unwrap();
        assert!(!c.key_cue && !c.live().key_cue);
    }

    #[test]
    fn warnings_are_on_until_turned_off() {
        assert!(Config::from_toml("").unwrap().notify_warnings);
        // The switch for saved clips does not touch them.
        assert!(
            Config::from_toml("notify = false\n")
                .unwrap()
                .notify_warnings
        );
        let c = Config::from_toml("notify_warnings = false\n").unwrap();
        assert!(!c.notify_warnings && !c.live().notify_warnings);
    }

    #[test]
    fn overlay_is_off_until_turned_on_and_its_time_is_clamped() {
        let parse = |body: &str| Config::from_toml(&format!("[overlay]\n{body}\n"));
        let d = Config::from_toml("").unwrap().overlay;
        assert!(!d.enabled && d.corner == Corner::TopRight && d.millis == 1800);
        assert_eq!(d.events.len(), 5);
        let c = parse(
            "enabled = true\ncorner = \"bottom-left\"\nseconds = 3\nevents = [\"clip\", \"warnings\"]",
        )
        .unwrap();
        assert!(c.live().overlay.enabled);
        assert_eq!(c.overlay.corner, Corner::BottomLeft);
        assert_eq!(c.overlay.millis, 3000);
        assert_eq!(
            c.overlay.events,
            [OverlayEvent::Clip, OverlayEvent::Warnings]
        );
        for (text, millis) in [
            ("1.8", 1800),
            ("0", 500),
            ("-1", 500),
            ("nan", 500),
            ("60", 5000),
            ("inf", 5000),
        ] {
            let c = parse(&format!("seconds = {text}")).unwrap();
            assert_eq!(c.overlay.millis, millis, "{text}");
        }
        assert!(parse("corner = \"middle\"").is_err());
        assert!(parse("events = [\"kill\"]").is_err());
        // The defaults are not written.
        let text = toml::to_string(&Config::default()).unwrap();
        assert!(!text.contains("overlay"), "{text}");
    }

    #[test]
    fn parses_each_cue_sound() {
        for sound in CueSound::ALL {
            let c = Config::from_toml(&format!("cue_sound = \"{}\"\n", sound.name())).unwrap();
            assert_eq!(c.cue_sound, sound);
            assert_eq!(CueSound::from_name(sound.name()), Some(sound));
        }
        assert!(Config::from_toml("cue_sound = \"airhorn\"\n").is_err());
        assert_eq!(CueSound::from_name("airhorn"), None);
    }

    #[test]
    fn rejects_bad_mode() {
        assert!(Config::from_toml("[capture]\nmode = \"game\"\n").is_err());
    }

    #[test]
    fn load_rejects_values_out_of_range() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        for (text, key) in [
            ("[encode]\nfps = 0\n", "encode.fps"),
            ("[encode]\nfps = 100000\n", "encode.fps"),
            (
                "[encode]\nkeyframe_interval_sec = 0\n",
                "keyframe_interval_sec",
            ),
            (
                "[encode]\nkeyframe_interval_sec = 4294967295\n",
                "keyframe_interval_sec",
            ),
            ("buffer_seconds = 0\n", "buffer_seconds"),
            ("[hotkey]\nsave_last_seconds = 0\n", "save_last_seconds"),
            ("[hotkey]\nsave_last_seconds = 3601\n", "save_last_seconds"),
            ("[encode]\ncodec = \"vp9\"\n", "encode.codec"),
            ("[encode]\nrate_control = \"abr\"\n", "encode.rate_control"),
        ] {
            std::fs::write(&path, text).unwrap();
            match Config::load(&path) {
                Err(ConfigError::Invalid(_, e)) => assert!(e.contains(key), "{text}: {e}"),
                other => panic!("{text}: {other:?}"),
            }
        }
        std::fs::write(
            &path,
            "buffer_seconds = 60\n[encode]\nfps = 240\nkeyframe_interval_sec = 1\ncodec = \"av1\"\n",
        )
        .unwrap();
        assert!(Config::load(&path).is_ok());
        assert_eq!(Config::default().validate(), Ok(()));
    }

    #[test]
    fn missing_file_gives_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let c = Config::load(&tmp.path().join("none.toml")).unwrap();
        assert_eq!(c, Config::default());
    }

    #[test]
    fn home_expands() {
        let c = Config {
            save_dir: PathBuf::from("~/Videos/Nyxov"),
            ..Config::default()
        };
        assert_eq!(
            c.save_dir_in(Some(Path::new("/home/u"))),
            PathBuf::from("/home/u/Videos/Nyxov")
        );
        assert_eq!(c.save_dir_in(None), PathBuf::from("~/Videos/Nyxov"));
    }

    fn full_config() -> Config {
        Config {
            save_dir: PathBuf::from("/data/clips"),
            organize_by_game: true,
            capture: CaptureMode::Allowlist {
                apps: vec!["cs2".into()],
            },
            container: ContainerKind::Mp4,
            audio_preset: AudioPreset::SingleTrack,
            audio_split: false,
            record_mic: false,
            mic_noise_suppression: true,
            audio_exclude: vec!["spotify".into()],
            hotkey: HotkeyConfig {
                save_clip: "Ctrl+Shift+S".into(),
                toggle_buffer: String::new(),
                toggle_recording: "Ctrl+F7".into(),
                save_last: "Ctrl+F6".into(),
                save_last_seconds: 12,
                marker: "Ctrl+F5".into(),
                evdev: true,
            },
            save_cue: false,
            cue_sound: CueSound::Retro,
            cue_volume: 40,
            key_cue: false,
            notify: true,
            notify_warnings: false,
            overlay: OverlayConfig {
                enabled: true,
                corner: Corner::BottomLeft,
                millis: 2500,
                events: vec![OverlayEvent::Clip],
            },
            pause_when_locked: true,
            direct_capture: true,
            auto_delete: true,
            auto_delete_days: Some(30),
            auto_delete_gb: Some(100),
            profile: Some("turing".into()),
            gpu: Some("igpu".into()),
            buffer_seconds: Some(45),
            buffer_storage: Some(BufferStorage::Disk),
            encode: EncodeOverrides {
                codec: Some("hevc".into()),
                rate_control: Some("vbr".into()),
                quality: Some(23),
                bitrate_kbps: Some(30_000),
                preset: Some("p4".into()),
                b_frames: Some(1),
                keyframe_interval_sec: Some(1),
                fps: Some(30),
                software: true,
                nvidia_keep_p0: false,
            },
            debug: DebugConfig {
                capture: Some("dxgi".into()),
                gpu_frames: Some(false),
                nv12: Some(true),
                nvenc: Some("preset=p4".into()),
                opus: Some("application=audio".into()),
                prio: Some("capture=-5".into()),
                log_level: Some("debug".into()),
            },
        }
    }

    #[test]
    fn save_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("new").join("config.toml");
        for c in [Config::default(), full_config()] {
            c.save(&path).unwrap();
            assert_eq!(Config::load(&path).unwrap(), c);
        }
        // The same file saved again with other values.
        let c = Config::default();
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
    }

    #[test]
    fn empty_encode_table_is_not_written() {
        let text = toml::to_string(&Config::default()).unwrap();
        assert!(!text.contains("encode"), "{text}");
    }

    #[test]
    fn known_keys_cover_everything_that_is_written() {
        let all = [
            full_config(),
            Config {
                capture: CaptureMode::Manual,
                ..full_config()
            },
            Config {
                capture: CaptureMode::default(),
                ..full_config()
            },
        ];
        for c in all {
            let doc: DocumentMut = toml::to_string(&c).unwrap().parse().unwrap();
            fn check(t: &Table, name: &str) {
                for (k, v) in t {
                    assert!(known_keys(name).contains(&k), "{name}.{k}");
                    if let Item::Table(n) = v {
                        let child = if name.is_empty() {
                            k.to_string()
                        } else {
                            format!("{name}.{k}")
                        };
                        check(n, &child);
                    }
                }
            }
            check(doc.as_table(), "");
        }
    }

    #[test]
    fn save_keeps_comments_and_unknown_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            "# my clips\nsave_dir = '/old'   # keep this\nfuture_key = 7\nnotify = true\n\n\
             [hotkey]\n# the key\nsave_clip = \"Alt+F10\"\nextra = 1\n",
        )
        .unwrap();
        let mut c = Config::load(&path).unwrap();
        c.save_dir = PathBuf::from("/new");
        c.hotkey.save_clip = "Alt+F9".into();
        c.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my clips"), "{text}");
        assert!(text.contains("# keep this"), "{text}");
        assert!(text.contains("# the key"), "{text}");
        assert!(text.contains("future_key = 7"), "{text}");
        assert!(text.contains("extra = 1"), "{text}");
        assert!(text.contains("save_dir = \"/new\"   # keep this"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), c);
    }

    #[test]
    fn save_keeps_extra_keys_of_an_inline_table() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "hotkey = { save_clip = \"Alt+F10\", extra = 1 }\n").unwrap();
        let mut c = Config::load(&path).unwrap();
        c.hotkey.save_clip = "Alt+F9".into();
        c.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("extra = 1"), "{text}");
        assert!(text.contains("Alt+F9"), "{text}");
    }

    #[test]
    fn save_removes_keys_that_are_not_set() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let mut c = full_config();
        c.save(&path).unwrap();
        // Allowlist to desktop: `apps` goes, `monitor` comes.
        c.capture = CaptureMode::default();
        c.profile = None;
        c.buffer_seconds = None;
        c.buffer_storage = None;
        c.encode.fps = None;
        c.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for gone in ["apps", "profile", "buffer_seconds", "buffer_storage", "fps"] {
            assert!(!text.contains(gone), "{gone} in {text}");
        }
        assert!(text.contains("monitor"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), c);
        // All overrides cleared: the table goes.
        c.encode = EncodeOverrides::default();
        c.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("encode"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), c);
    }

    #[test]
    fn save_keeps_unknown_keys_of_an_encode_table() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "[encode]\nfps = 30\nmystery = 1\n").unwrap();
        Config::default().save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("mystery = 1") && !text.contains("fps"),
            "{text}"
        );
    }

    #[test]
    fn save_does_not_overwrite_a_bad_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "save_dir = [oops\n").unwrap();
        let err = Config::default().save(&path).unwrap_err();
        assert!(matches!(err, ConfigError::Edit(..)), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "save_dir = [oops\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_writes_through_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("dotfiles.toml");
        std::fs::write(&real, "# mine\n").unwrap();
        let link = tmp.path().join("config.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        Config::default().save(&link).unwrap();
        assert!(link.is_symlink());
        let text = std::fs::read_to_string(&real).unwrap();
        assert!(text.contains("save_dir"), "{text}");
    }

    #[test]
    fn overrides_apply_over_the_profile() {
        let mut rec = crate::ProfileSet::builtin()
            .resolve(crate::Vendor::Nvidia, "ada", None)
            .unwrap()
            .recommended
            .clone();
        assert!(EncodeOverrides::default().is_empty());
        let before = rec.clone();
        EncodeOverrides::default().apply(&mut rec);
        assert_eq!(rec, before);
        let o = EncodeOverrides {
            quality: Some(18),
            fps: Some(30),
            ..EncodeOverrides::default()
        };
        assert!(!o.is_empty());
        o.apply(&mut rec);
        assert_eq!(
            (rec.cqp_value, rec.fps, rec.target_quality),
            (Some(18), 30, None)
        );
        let o = EncodeOverrides {
            rate_control: Some("vbr".into()),
            quality: Some(20),
            bitrate_kbps: Some(40_000),
            ..EncodeOverrides::default()
        };
        o.apply(&mut rec);
        assert_eq!(rec.target_quality, Some(20));
        assert_eq!(rec.average_bitrate, Some(40_000));
        assert_eq!(rec.cqp_value, Some(18));
    }

    #[test]
    fn the_preset_is_faster_above_60_fps_unless_the_user_sets_one() {
        let preset = |fps, preset: Option<&str>| {
            let mut rec = crate::ProfileSet::builtin()
                .resolve(crate::Vendor::Nvidia, "ada", None)
                .unwrap()
                .recommended
                .clone();
            EncodeOverrides {
                fps,
                preset: preset.map(Into::into),
                ..EncodeOverrides::default()
            }
            .apply(&mut rec);
            rec.nvenc_preset.unwrap()
        };
        assert_eq!(preset(None, None), "p5");
        assert_eq!(preset(Some(60), None), "p5");
        assert_eq!(preset(Some(120), None), "p3");
        assert_eq!(preset(Some(120), Some("p5")), "p5");
    }

    #[test]
    fn clip_name_format() {
        let t = jiff::civil::date(2026, 3, 7).at(9, 5, 2, 0);
        assert_eq!(
            clip_file_name(&t, ContainerKind::Mkv),
            "Nyxov_2026-03-07_09-05-02.mkv"
        );
        assert_eq!(
            clip_file_name(&t, ContainerKind::Mp4),
            "Nyxov_2026-03-07_09-05-02.mp4"
        );
    }

    #[test]
    fn only_names_of_saved_clips_match() {
        let t = jiff::civil::date(2026, 3, 7).at(9, 5, 2, 0);
        for c in [ContainerKind::Mkv, ContainerKind::Mp4] {
            assert!(is_clip_name(&clip_file_name(&t, c)));
        }
        let tmp = tempfile::tempdir().unwrap();
        for _ in 0..3 {
            let path = reserve_clip_path(tmp.path(), ContainerKind::Mp4).unwrap();
            assert!(is_clip_name(path.file_name().unwrap().to_str().unwrap()));
        }
        assert!(is_clip_name("Nyxov_2026-03-07_09-05-02_12.mkv"));
        for other in [
            "Edit of Nyxov_2026-03-07_09-05-02.mp4",
            "Nyxov_2026-03-07_09-05-02_20mb.mp4",
            "Nyxov_2026-03-07_09-05-02_edit.mp4",
            "Nyxov_2026-03-07_09-05-02_1.mp4",
            "Nyxov_2026-03-07_09-05-02_02.mp4",
            "Nyxov_2026-03-07_09-05-02_.mp4",
            "Nyxov_2026-03-07_09-05-02 ace.mp4",
            "Nyxov_2026-13-07_09-05-02.mp4",
            "Nyxov_2026-03-07.mp4",
            "Nyxov_2026-03-07_09-05-02.webm",
            "Nyxov_2026-03-07_09-05-02.MP4",
            "Nyxov_2026-03-07_09-05-02.track3.mka",
            ".part-Nyxov_2026-03-07_09-05-02.mp4",
            "Nyxov_2026-03-07_09-05-0é.mp4",
            "Nyxov_.mp4",
            ".mp4",
        ] {
            assert!(!is_clip_name(other), "{other}");
        }
    }

    #[test]
    fn auto_delete_is_off_and_sends_no_limits_while_off() {
        let mut c = Config::from_toml("auto_delete_days = 30\nauto_delete_gb = 100").unwrap();
        assert!(!c.auto_delete && !Config::default().auto_delete);
        assert_eq!(c.live().cleanup, None);
        c.auto_delete = true;
        let live = c.live().cleanup.unwrap();
        assert_eq!((live.limits, live.ui_toml), (c.cleanup_limits(), ui_path()));
        assert_eq!(
            (c.cleanup_limits().days, c.cleanup_limits().gb),
            (Some(30), Some(100))
        );
    }

    #[test]
    fn clip_path_avoids_collision() {
        let tmp = tempfile::tempdir().unwrap();
        let a = reserve_clip_path(tmp.path(), ContainerKind::Mkv).unwrap();
        let b = reserve_clip_path(tmp.path(), ContainerKind::Mkv).unwrap();
        assert_ne!(a, b);
        assert!(a.exists() && b.exists());
        assert!(b.extension().is_some_and(|e| e == "mkv"));
    }

    #[test]
    fn clip_path_is_unique_across_threads() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let paths: Vec<PathBuf> = (0..8)
            .map(|_| {
                let d = dir.clone();
                std::thread::spawn(move || reserve_clip_path(&d, ContainerKind::Mp4).unwrap())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        let unique: std::collections::HashSet<_> = paths.iter().collect();
        assert_eq!(unique.len(), paths.len());
    }

    #[test]
    fn concurrent_saves_do_not_collide() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let handles: Vec<_> = (0..6)
            .map(|i| {
                let p = path.clone();
                std::thread::spawn(move || {
                    for j in 0..5 {
                        let cfg = Config {
                            buffer_seconds: Some(30 + i + j),
                            ..Config::default()
                        };
                        cfg.save(&p).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let loaded = Config::load(&path).unwrap();
        assert!(loaded.buffer_seconds.is_some());
        let entries: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec!["config.toml"]);
    }
}
