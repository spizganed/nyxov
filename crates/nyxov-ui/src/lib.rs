//! Nyxov GUI: the clip library, the player, the daemon status, the
//! first-launch wizard, the settings and the upload.
//!
//! The UI is a separate process. It reads and writes
//! `config.toml`, polls the daemon with `Status` over IPC and keeps its own
//! preferences in `ui.toml`.

pub mod assets;
pub mod autostart;
#[cfg(target_os = "linux")]
mod clip_serve;
pub mod daemon;
pub mod edit;
pub mod files;
pub mod fonts;
#[cfg(target_os = "linux")]
pub mod handover;
pub mod i18n;
pub mod library;
pub mod media;
pub mod playback;
pub mod prefs;
pub mod pwapps;
pub mod review;
pub mod running;
mod secret;
pub mod setup;
pub mod thumbs;
pub mod tokens;
pub mod ui;
pub mod update;
#[cfg(target_os = "linux")]
pub mod video_gpu;
#[cfg(target_os = "windows")]
#[path = "video_gpu_win.rs"]
pub mod video_gpu;
mod voice;

pub use ui::{AppOptions, NyxovApp, run, startup_mark};
