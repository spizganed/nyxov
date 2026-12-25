//! Nyxov core: user config, GPU encoder profiles, the GPU prober and the
//! profile resolver, the IPC protocol, and translations.

pub mod appimage;
pub mod cleanup;
pub mod clipboard;
pub mod clips;
pub mod config;
pub mod crash;
pub mod debug;
pub mod effects;
#[cfg(target_os = "linux")]
pub mod egl_vendor;
pub mod files;
pub mod gnome;
pub mod gpu;
pub mod hotkey;
pub mod i18n;
pub mod ipc;
pub mod launcher;
pub mod legacy;
pub mod limit;
pub mod logger;
#[cfg(target_os = "linux")]
pub mod nvidia_profile;
pub mod profile;
pub mod redact;
pub mod report;
#[cfg(windows)]
pub mod store;

pub use config::{
    AudioPreset, BufferStorage, CaptureMode, Config, ContainerKind, CueSound, EncodeOverrides,
    HotkeyConfig, LiveSettings,
};
pub use profile::{
    Architecture, GpuProfile, ProfileError, ProfileSet, Recommended, Vendor, cap_resolution,
    effective_b_frames, parse_max_resolution,
};
