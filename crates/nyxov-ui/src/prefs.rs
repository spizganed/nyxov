//! UI preferences: `$XDG_CONFIG_HOME/nyxov/ui.toml`, next to `config.toml`.
//!
//! The daemon reads only `language`, the icon tint (`nyxov_core::i18n`) and
//! `starred` (`nyxov_core::cleanup::read_stars`). A missing file or key
//! gives the default. A bad file gives the defaults, one log line and a
//! `ui.toml.bak` copy. Without that copy the file is never written, so its
//! stars are not lost.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::i18n::Language;
use crate::library::SortKey;
use crate::review::Reviewed;
use crate::tokens::{self, ThemeName, UiScale};
use crate::update::UpdateMode;

/// What happens when the user clicks the window close button (`X`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseAction {
    /// Close the UI window while keeping the daemon recording in the tray.
    Tray,
    /// Stop the daemon and quit Nyxov completely.
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// An old file may still hold `type` (the removed type preset): serde
    /// skips the unknown key.
    #[serde(deserialize_with = "lenient")]
    pub theme: ThemeName,
    /// The accent colour, `#RRGGBB`. A bad value gives the default accent.
    pub accent: String,
    /// 0: from a version whose default accent was blue (0.3.6 to 0.3.8). It
    /// wrote that blue into the file without a choice of the user.
    #[serde(default)]
    pub look_version: u8,
    /// Tint the app and tray icons with the accent.
    pub tint_icons: bool,
    /// Short fades only, no movement.
    pub reduce_motion: bool,
    /// Linux: draw the title bar in the window (client-side decorations).
    /// Off for tiling window managers that draw no decorations anyway.
    pub custom_titlebar: bool,
    /// Interface size. An unknown value gives the default, not a reset of
    /// the whole file. Same for `theme`, `sort`, `updates`, `volume` and
    /// `close_action`.
    #[serde(deserialize_with = "lenient")]
    pub ui_scale: UiScale,
    /// Display language (`"auto"` follows the OS locale).
    #[serde(default, skip_serializing_if = "Language::is_auto")]
    pub language: Language,
    /// Order of the clip list.
    #[serde(deserialize_with = "lenient")]
    pub sort: SortKey,
    /// What the app does about new releases.
    #[serde(deserialize_with = "lenient")]
    pub updates: UpdateMode,
    /// Unix seconds of the last update check. 0 when never.
    pub last_update_check: u64,
    /// Player volume in percent, 0 to 100.
    #[serde(deserialize_with = "lenient_volume")]
    pub volume: u8,
    /// The player is muted. The volume stays for the unmute.
    pub muted: bool,
    /// Start the daemon at login (XDG autostart entry).
    pub start_with_system: bool,
    /// What happens when clicking the window close button. `None` asks once.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub close_action: Option<CloseAction>,
    /// Preferred input microphone device name (PipeWire `node.name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_device: Option<String>,
    /// The link hosts that the share menus show, by name. `None`: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_hosts: Option<Vec<String>>,
    /// The user name of the connected Streamable account. The password is in
    /// the keyring (`secret`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamable: Option<String>,
    /// Starred clip file names (e.g. `Nyxov_2026-12-11_17-48-26.mkv`).
    pub starred: BTreeSet<String>,
    /// Audio track titles that start muted by default in the editor (case-insensitive).
    pub muted_tracks: Vec<String>,
    /// Editor volume in percent per track title (lowercase). A track not
    /// listed starts at 100 %.
    pub track_gains: BTreeMap<String, u16>,
    /// In-app shortcuts the user rebound: shortcut id (`ui::SHORTCUTS`) to
    /// the key in the GPUI form (`ctrl-shift-z`). A missing id keeps its
    /// default key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shortcuts: BTreeMap<String, String>,
    /// Ids of the notices the user chose "Don't show again" for
    /// (`widgets::Notices`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_notices: Vec<String>,
    /// "Review new clips": the state of each clip folder. `None` is off.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub reviewed: Option<BTreeMap<String, Reviewed>>,
    /// The file is broken and has no copy: `save` leaves it alone.
    #[serde(skip)]
    keep_file: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: ThemeName::default(),
            accent: nyxov_core::i18n::DEFAULT_ACCENT.to_string(),
            look_version: 1,
            tint_icons: true,
            reduce_motion: false,
            custom_titlebar: cfg!(target_os = "linux"),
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
            link_hosts: None,
            streamable: None,
            starred: BTreeSet::new(),
            muted_tracks: Vec::new(),
            track_gains: BTreeMap::new(),
            shortcuts: BTreeMap::new(),
            hidden_notices: Vec::new(),
            reviewed: None,
            keep_file: false,
        }
    }
}

pub use nyxov_core::config::ui_path as path;

/// `T` from the value, or its default when the value is not a `T`.
fn lenient<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = toml::Value::deserialize(d)?;
    Ok(T::deserialize(value).unwrap_or_default())
}

/// The volume, or 100 when the value is not a 0 to 100 number.
fn lenient_volume<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    let value = toml::Value::deserialize(d)?;
    Ok(u8::deserialize(value)
        .ok()
        .filter(|v| *v <= 100)
        .unwrap_or(100))
}

impl Prefs {
    /// The link hosts that the share menus show.
    pub fn links(&self) -> crate::ui::Links {
        crate::ui::Links::from_prefs(self.link_hosts.as_deref(), self.streamable.is_some())
    }

    /// The accent as `0xRRGGBB`.
    pub fn accent_rgb(&self) -> u32 {
        tokens::parse_hex(&self.accent).unwrap_or(tokens::DEFAULT_ACCENT)
    }

    /// Settings › App & Appearance back to the defaults. Clip data (stars,
    /// volumes, track gains, sort) stays.
    pub fn reset_app(&mut self) {
        let d = Self::default();
        self.theme = d.theme;
        self.accent = d.accent;
        self.tint_icons = d.tint_icons;
        self.reduce_motion = d.reduce_motion;
        self.custom_titlebar = d.custom_titlebar;
        self.ui_scale = d.ui_scale;
        self.language = d.language;
        self.start_with_system = d.start_with_system;
        self.close_action = d.close_action;
    }

    pub fn load(path: &Path) -> Self {
        let err = match std::fs::read_to_string(path) {
            // `save` never writes an empty file: a crash cut it short.
            Ok(text) if text.trim().is_empty() => "the file is empty".to_string(),
            Ok(text) => match toml::from_str::<Self>(&text) {
                Ok(mut prefs) => {
                    if prefs.look_version == 0 {
                        prefs.look_version = 1;
                        if (prefs.accent).eq_ignore_ascii_case(nyxov_core::i18n::OLD_DEFAULT_ACCENT)
                        {
                            prefs.accent = Self::default().accent;
                        }
                    }
                    return prefs;
                }
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => e.to_string(),
        };
        // Keep the bad file: the next save overwrites `ui.toml`.
        let bak = path.with_extension("toml.bak");
        let copy = std::fs::copy(path, &bak);
        match &copy {
            Ok(_) => log::warn!(
                "ignoring {}: {err}; copy kept at {}",
                path.display(),
                bak.display()
            ),
            Err(e) => log::error!(
                "ignoring {}: {err}; no copy ({e}), so no change is saved until it is fixed",
                path.display()
            ),
        }
        Self {
            keep_file: copy.is_err(),
            ..Self::default()
        }
    }

    /// Write the file. The write goes to a temporary file first and to the
    /// disk before the rename, so a crash does not leave half a file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if self.keep_file {
            return Err(std::io::Error::other(format!(
                "{} is broken and has no copy, fix it first",
                path.display()
            )));
        }
        let text = toml::to_string(self).map_err(std::io::Error::other)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        let mut file = std::fs::File::create(&tmp)?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    }

    fn star_key(path: &Path) -> Option<String> {
        path.file_name().map(|n| n.to_string_lossy().into_owned())
    }

    pub fn is_starred(&self, path: &Path) -> bool {
        // No allocation for a UTF-8 name.
        path.file_name()
            .is_some_and(|n| self.starred.contains(n.to_string_lossy().as_ref()))
    }

    /// Toggle starred state for `path`. Returns the new starred state.
    pub fn toggle_star(&mut self, path: &Path) -> bool {
        let Some(key) = Self::star_key(path) else {
            return false;
        };
        if self.starred.remove(&key) {
            false
        } else {
            self.starred.insert(key);
            true
        }
    }

    /// Keep starred state attached to a clip after it is renamed.
    pub fn rename_star(&mut self, from: &Path, to: &Path) {
        let (Some(old), Some(new)) = (Self::star_key(from), Self::star_key(to)) else {
            return;
        };
        if self.starred.remove(&old) {
            self.starred.insert(new);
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
    fn the_blue_that_nobody_picked_goes_back_to_red() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui.toml");
        let load = |text: &str| {
            std::fs::write(&path, text).unwrap();
            Prefs::load(&path)
        };
        assert_eq!(load("accent = \"#38BDF8\"\n").accent, "#E53935");
        assert_eq!(load("accent = \"#10B981\"\n").accent, "#10B981");
        // Blue again, picked by the user this time.
        let mut prefs = load("accent = \"#38BDF8\"\n");
        prefs.accent = "#38BDF8".into();
        prefs.save(&path).unwrap();
        assert_eq!(Prefs::load(&path).accent, "#38BDF8");
    }

    #[test]
    fn star_lookup_toggle_and_rename() {
        let mut p = Prefs::default();
        let (a, b) = (Path::new("/x/a.mkv"), Path::new("/y/b.mkv"));
        assert!(!p.is_starred(a));
        assert!(p.toggle_star(a));
        assert!(p.is_starred(Path::new("/other/dir/a.mkv")));
        p.rename_star(a, b);
        assert!((p.is_starred(b), p.is_starred(a)) == (true, false));
        assert!(!p.toggle_star(b));
        assert!(p.starred.is_empty());
    }

    #[test]
    fn bad_value_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui.toml");
        std::fs::write(
            &path,
            "theme = \"nope\"\nvolume = 300\nclose_action = \"x\"\nstarred = [\"a.mkv\"]\n",
        )
        .unwrap();
        let p = Prefs::load(&path);
        assert_eq!(p.starred, BTreeSet::from(["a.mkv".to_string()]));
        assert_eq!(p.volume, 100);
        assert_eq!(p.theme, ThemeName::default());
        assert_eq!(p.close_action, None);
        std::fs::write(&path, "volume = 7\nreviewed = 3\n").unwrap();
        let p = Prefs::load(&path);
        assert_eq!((p.volume, p.reviewed), (7, None));
    }

    #[test]
    fn a_broken_file_is_copied_or_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui.toml");
        let bak = path.with_extension("toml.bak");
        // Missing: clean defaults, no copy.
        assert_eq!(Prefs::load(&path), Prefs::default());
        assert!(!bak.exists());
        let bad: [&[u8]; 4] = [
            b"",
            b" \n",
            b"starred = [\"a.mkv\"",
            b"starred = [\"\xff.mkv\"]",
        ];
        for bad in bad {
            std::fs::write(&path, bad).unwrap();
            let p = Prefs::load(&path);
            assert_eq!(p, Prefs::default());
            assert_eq!(std::fs::read(&bak).unwrap(), bad);
            p.save(&path).unwrap();
            assert_eq!(Prefs::load(&path), p);
            std::fs::remove_file(&bak).unwrap();
        }
        // The copy fails: the file stays as it is.
        std::fs::create_dir(&bak).unwrap();
        std::fs::write(&path, "starred = [\"a.mkv\"").unwrap();
        let mut p = Prefs::load(&path);
        p.reset_app();
        assert!(p.starred.is_empty() && p.save(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"starred = [\"a.mkv\"");
        // A read error (a folder in its place) has no copy either.
        let folder = dir.path().join("x/ui.toml");
        std::fs::create_dir_all(&folder).unwrap();
        assert!(Prefs::load(&folder).save(&folder).is_err());
        assert!(!folder.with_extension("toml.tmp").exists());
    }

    #[test]
    fn round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nyxov/ui.toml");
        assert_eq!(Prefs::load(&path), Prefs::default());
        let prefs = Prefs {
            look_version: 1,
            theme: ThemeName::Light,
            accent: "#10B981".into(),
            tint_icons: false,
            reduce_motion: true,
            custom_titlebar: false,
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
            link_hosts: None,
            streamable: None,
            starred: ["clip.mkv".to_string()].into(),
            muted_tracks: vec!["Spotify".into()],
            track_gains: [("mic".to_string(), 40)].into(),
            hidden_notices: vec!["bare-key".into()],
            reviewed: Some([("/c".to_string(), Reviewed::new(5))].into()),
            shortcuts: [("play".to_string(), "ctrl-p".to_string())].into(),
            keep_file: false,
        };
        prefs.save(&path).unwrap();
        assert_eq!(Prefs::load(&path), prefs);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("theme = \"light\""), "{text}");
        assert!(text.contains("accent = \"#10B981\""), "{text}");
        assert!(text.contains("play = \"ctrl-p\""), "{text}");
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
        // So does the removed type preset, and an old theme name migrates.
        std::fs::write(&path, "type = \"b\"\ntheme = \"oled-pitch\"\nvolume = 7").unwrap();
        let old = Prefs::load(&path);
        assert_eq!((old.theme, old.volume), (ThemeName::Oled, 7));
        assert_eq!(old.accent_rgb(), tokens::DEFAULT_ACCENT);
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
        std::fs::write(&path, "starred = 5").unwrap();
        assert_eq!(Prefs::load(&path), Prefs::default());
        let bak = std::fs::read_to_string(path.with_extension("toml.bak")).unwrap();
        assert_eq!(bak, "starred = 5");
    }

    #[test]
    fn reset_app_keeps_the_clip_data() {
        let mut p = Prefs {
            theme: ThemeName::Light,
            accent: "#FFFFFF".into(),
            close_action: Some(CloseAction::Quit),
            link_hosts: None,
            streamable: None,
            starred: ["a.mkv".to_string()].into(),
            volume: 40,
            ..Prefs::default()
        };
        p.reset_app();
        assert_eq!((p.theme, p.close_action), (ThemeName::default(), None));
        assert_eq!(p.accent, Prefs::default().accent);
        assert_eq!((p.starred.len(), p.volume), (1, 40));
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
