//! UI preferences: `$XDG_CONFIG_HOME/revry/ui.toml`, next to `config.toml`.
//!
//! The daemon reads only `language` (`revry_core::i18n::ui_language`). A
//! missing file or key gives the default. A bad file gives the defaults, one log line and a `ui.toml.bak` copy.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::i18n::Language;
use crate::library::SortKey;
use crate::tokens::{ThemeName, TypePreset, UiScale};
use crate::update::UpdateMode;

/// What happens when the user clicks the window close button (`X`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseAction {
    /// Close the UI window while keeping the daemon recording in the tray.
    Tray,
    /// Stop the daemon and quit Revry completely.
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: ThemeName,
    #[serde(rename = "type")]
    pub preset: TypePreset,
    /// Interface size. An unknown value gives the default size, not a
    /// reset of the whole file.
    #[serde(deserialize_with = "lenient")]
    pub ui_scale: UiScale,
    /// Display language (`"auto"` follows the OS locale).
    #[serde(default, skip_serializing_if = "Language::is_auto")]
    pub language: Language,
    /// Order of the clip list.
    pub sort: SortKey,
    /// What the app does about new releases.
    pub updates: UpdateMode,
    /// Unix seconds of the last update check. 0 when never.
    pub last_update_check: u64,
    /// Player volume in percent, 0 to 100.
    pub volume: u8,
    /// The player is muted. The volume stays for the unmute.
    pub muted: bool,
    /// Start the daemon at login (XDG autostart entry).
    pub start_with_system: bool,
    /// What happens when clicking the window close button. `None` asks once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_action: Option<CloseAction>,
    /// Preferred input microphone device name (PipeWire `node.name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_device: Option<String>,
    /// Starred clip file names (e.g. `Revry_2026-12-11_17-48-26.mkv`).
    pub starred: Vec<String>,
    /// Audio track titles that start muted by default in the editor (case-insensitive).
    pub muted_tracks: Vec<String>,
    /// Editor volume in percent per track title (lowercase). A track not
    /// listed starts at 100 %.
    pub track_gains: BTreeMap<String, u16>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: ThemeName::default(),
            preset: TypePreset::default(),
            ui_scale: UiScale::default(),
            language: Language::default(),
            sort: SortKey::default(),
            updates: UpdateMode::default(),
            last_update_check: 0,
            volume: 100,
            muted: false,
            start_with_system: true,
            close_action: None,
            mic_device: None,
            starred: Vec::new(),
            muted_tracks: Vec::new(),
            track_gains: BTreeMap::new(),
        }
    }
}

pub use revry_core::config::ui_path as path;

/// `T` from the value, or its default when the value is not a `T`.
fn lenient<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = toml::Value::deserialize(d)?;
    Ok(T::deserialize(value).unwrap_or_default())
}

impl Prefs {
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                // Keep the bad file: the next save overwrites `ui.toml`.
                let bak = path.with_extension("toml.bak");
                let kept = std::fs::copy(path, &bak).is_ok();
                log::warn!(
                    "ignoring {}: {err}; copy kept at {} ({kept})",
                    path.display(),
                    bak.display()
                );
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Write the file. The write goes to a temporary file first, so a crash
    /// does not leave half a file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string(self).map_err(std::io::Error::other)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    fn star_key(path: &Path) -> Option<String> {
        path.file_name().map(|n| n.to_string_lossy().into_owned())
    }

    pub fn is_starred(&self, path: &Path) -> bool {
        Self::star_key(path).is_some_and(|k| self.starred.iter().any(|s| s == &k))
    }

    /// Toggle starred state for `path`. Returns the new starred state.
    pub fn toggle_star(&mut self, path: &Path) -> bool {
        let Some(key) = Self::star_key(path) else {
            return false;
        };
        if let Some(pos) = self.starred.iter().position(|s| s == &key) {
            self.starred.remove(pos);
            false
        } else {
            self.starred.push(key);
            true
        }
    }

    /// Keep starred state attached to a clip after it is renamed.
    pub fn rename_star(&mut self, from: &Path, to: &Path) {
        let (Some(old), Some(new)) = (Self::star_key(from), Self::star_key(to)) else {
            return;
        };
        if let Some(slot) = self.starred.iter_mut().find(|s| **s == old) {
            *slot = new;
        }
    }

    pub fn is_track_muted(&self, title: &str) -> bool {
        let lower = title.trim().to_lowercase();
        !lower.is_empty()
            && self
                .muted_tracks
                .iter()
                .any(|t| t.trim().to_lowercase() == lower)
    }

    /// Remember the editor volume of `title` for the next clips. 100 %
    /// forgets it.
    pub fn set_track_gain(&mut self, title: &str, percent: u16) {
        let key = title.trim().to_lowercase();
        if key.is_empty() {
            return;
        }
        if percent == 100 {
            self.track_gains.remove(&key);
        } else {
            self.track_gains.insert(key, percent);
        }
    }

    /// Toggle whether `title` starts muted by default in the editor.
    pub fn toggle_default_mute(&mut self, title: &str) -> bool {
        let clean = title.trim();
        let lower = clean.to_lowercase();
        if lower.is_empty() {
            return false;
        }
        if let Some(pos) = self
            .muted_tracks
            .iter()
            .position(|t| t.trim().to_lowercase() == lower)
        {
            self.muted_tracks.remove(pos);
            false
        } else {
            self.muted_tracks.push(clean.to_string());
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("revry/ui.toml");
        assert_eq!(Prefs::load(&path), Prefs::default());
        let prefs = Prefs {
            theme: ThemeName::DaylightPaper,
            preset: TypePreset::B,
            ui_scale: UiScale::Larger,
            language: Language::Pl,
            sort: SortKey::Size,
            updates: UpdateMode::Auto,
            last_update_check: 1_700_000_000,
            volume: 35,
            muted: true,
            start_with_system: false,
            close_action: Some(CloseAction::Tray),
            mic_device: Some("alsa_input.usb-mic".into()),
            starred: vec!["clip.mkv".into()],
            muted_tracks: vec!["Spotify".into()],
            track_gains: [("mic".to_string(), 40)].into(),
        };
        prefs.save(&path).unwrap();
        assert_eq!(Prefs::load(&path), prefs);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("theme = \"daylight-paper\""), "{text}");
        assert!(text.contains("language = \"pl\""), "{text}");
        assert!(text.contains("ui_scale = \"larger\""), "{text}");
        assert!(text.contains("sort = \"size\""), "{text}");
        assert!(text.contains("updates = \"auto\""), "{text}");
        assert!(
            text.contains("volume = 35") && text.contains("muted = true"),
            "{text}"
        );
        std::fs::write(&path, "sort = \"size\"").unwrap();
        assert_eq!(
            (Prefs::load(&path).volume, Prefs::load(&path).muted),
            (100, false)
        );
        // A removed key from an old file still loads.
        std::fs::write(&path, "purge_original_after_trim = true\nvolume = 7").unwrap();
        assert_eq!(Prefs::load(&path).volume, 7);
        // A bad interface size gives the default size and keeps the rest.
        std::fs::write(&path, "ui_scale = \"huge\"\nvolume = 7").unwrap();
        assert_eq!(
            (Prefs::load(&path).ui_scale, Prefs::load(&path).volume),
            (UiScale::Default, 7)
        );
        std::fs::write(&path, "ui_scale = 3").unwrap();
        assert_eq!(Prefs::load(&path).ui_scale, UiScale::Default);
        std::fs::write(&path, "ui_scale = \"small\"").unwrap();
        assert_eq!(Prefs::load(&path).ui_scale, UiScale::Small);
        std::fs::write(&path, "theme = 5").unwrap();
        assert_eq!(Prefs::load(&path), Prefs::default());
        let bak = std::fs::read_to_string(path.with_extension("toml.bak")).unwrap();
        assert_eq!(bak, "theme = 5");
    }

    #[test]
    fn track_gains_are_remembered_by_title() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ui.toml");
        let mut p = Prefs::default();
        p.set_track_gain(" Mic ", 40);
        p.set_track_gain("Discord", 120);
        p.set_track_gain("Discord", 100);
        assert_eq!(p.track_gains.get("mic"), Some(&40));
        assert!(!p.track_gains.contains_key("discord"));
        p.save(&path).unwrap();
        assert_eq!(Prefs::load(&path).track_gains, p.track_gains);
    }
}
