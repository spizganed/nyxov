//! GNOME key facts: the default keys on GNOME and the check for a GNOME
//! key binding that takes one of Nyxov's keys before the portal.

use std::process::Command;

/// The default save key on desktops other than GNOME.
pub const DEFAULT_SAVE_KEY: &str = "Alt+F10";

/// The default save key on GNOME. GNOME binds Alt+F10 to "Toggle
/// maximization"; no GNOME 51 default binding uses Alt+F9.
pub const GNOME_SAVE_KEY: &str = "Alt+F9";

/// The default buffer toggle key on desktops other than GNOME.
pub const DEFAULT_TOGGLE_BUFFER_KEY: &str = "Alt+F8";

/// The default buffer toggle key on GNOME. GNOME binds Alt+F8 to resize
/// a window; no GNOME 51 default binding uses Alt+F11.
pub const GNOME_TOGGLE_BUFFER_KEY: &str = "Alt+F11";

/// The default recording toggle key on desktops other than GNOME.
pub const DEFAULT_TOGGLE_RECORDING_KEY: &str = "Alt+F7";

/// The default recording toggle key on GNOME. GNOME binds Alt+F7 to move
/// a window; no GNOME 51 default binding uses Alt+F12.
pub const GNOME_TOGGLE_RECORDING_KEY: &str = "Alt+F12";

/// True if `desktop` (`XDG_CURRENT_DESKTOP`, a `:` list) names GNOME.
pub fn is_gnome(desktop: &str) -> bool {
    desktop.split(':').any(|d| d.eq_ignore_ascii_case("gnome"))
}

/// The default save key for `desktop` (`XDG_CURRENT_DESKTOP`).
pub fn default_save_key(desktop: &str) -> &'static str {
    if is_gnome(desktop) {
        GNOME_SAVE_KEY
    } else {
        DEFAULT_SAVE_KEY
    }
}

/// The default buffer toggle key for `desktop` (`XDG_CURRENT_DESKTOP`).
pub fn default_toggle_buffer_key(desktop: &str) -> &'static str {
    if is_gnome(desktop) {
        GNOME_TOGGLE_BUFFER_KEY
    } else {
        DEFAULT_TOGGLE_BUFFER_KEY
    }
}

/// The default recording toggle key for `desktop` (`XDG_CURRENT_DESKTOP`).
pub fn default_toggle_recording_key(desktop: &str) -> &'static str {
    if is_gnome(desktop) {
        GNOME_TOGGLE_RECORDING_KEY
    } else {
        DEFAULT_TOGGLE_RECORDING_KEY
    }
}

/// For each of `keys`, the `schema key` of the GNOME binding that uses it
/// in the current user settings, if any. Runs `gsettings` once per
/// schema; all `None` if it is not installed.
pub fn installed_conflicts(keys: &[&str]) -> Vec<Option<String>> {
    let text: String = KEY_SCHEMAS
        .iter()
        .filter_map(|schema| {
            Command::new("gsettings")
                .args(["list-recursively", schema])
                .output()
                .ok()
                .filter(|o| o.status.success())
        })
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .collect();
    keys.iter().map(|k| find_conflict(&text, k)).collect()
}

/// The GNOME schemas whose keys can take a global key before the portal.
pub const KEY_SCHEMAS: [&str; 5] = [
    "org.gnome.desktop.wm.keybindings",
    "org.gnome.shell.keybindings",
    "org.gnome.mutter.keybindings",
    "org.gnome.mutter.wayland.keybindings",
    "org.gnome.settings-daemon.plugins.media-keys",
];

/// A key as a sorted modifier list and a lower-case key name.
/// Takes the config form (`Ctrl+Shift+S`) or the GTK form (`<Control><Shift>s`).
fn normalize_accel(text: &str) -> Option<(Vec<&'static str>, String)> {
    let mut mods = Vec::new();
    let mut add = |name: &str| -> Option<()> {
        let m = match name.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "primary" => "ctrl",
            "alt" | "mod1" => "alt",
            "shift" => "shift",
            "super" | "mod4" | "logo" | "meta" | "win" => "super",
            _ => return None,
        };
        if !mods.contains(&m) {
            mods.push(m);
        }
        Some(())
    };
    let mut rest = text.trim();
    let key = if rest.starts_with('<') {
        while let Some(r) = rest.strip_prefix('<') {
            let (name, after) = r.split_once('>')?;
            add(name)?;
            rest = after;
        }
        rest
    } else {
        let mut parts: Vec<&str> = rest.split('+').map(str::trim).collect();
        let key = parts.pop()?;
        for p in parts {
            add(p)?;
        }
        key
    };
    if key.is_empty() {
        return None;
    }
    mods.sort_unstable();
    // `Page_Up` (GTK) and `PageUp` (Nyxov) are the same key.
    Some((mods, key.replace('_', "").to_ascii_lowercase()))
}

/// The `schema key` in `gsettings list-recursively` text that binds
/// `save_key`, if any.
pub fn find_conflict(gsettings: &str, save_key: &str) -> Option<String> {
    let want = normalize_accel(save_key)?;
    gsettings.lines().find_map(|line| {
        let mut it = line.splitn(3, ' ');
        let (schema, key, value) = (it.next()?, it.next()?, it.next()?);
        let hit = value
            .split(['\'', '"'])
            .any(|v| normalize_accel(v).is_some_and(|a| a == want));
        hit.then(|| format!("{schema} {key}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_key_follows_the_desktop() {
        assert_eq!(default_save_key("GNOME"), "Alt+F9");
        assert_eq!(default_save_key("ubuntu:GNOME"), "Alt+F9");
        assert_eq!(default_save_key("KDE"), "Alt+F10");
        assert_eq!(default_save_key(""), "Alt+F10");
        assert_eq!(default_save_key("GNOME-Flashback:GNOME"), "Alt+F9");
        assert!(!is_gnome("GNOME-Flashback"));
        assert_eq!(default_toggle_buffer_key("ubuntu:GNOME"), "Alt+F11");
        assert_eq!(default_toggle_recording_key("ubuntu:GNOME"), "Alt+F12");
        assert_eq!(default_toggle_buffer_key("KDE"), "Alt+F8");
        assert_eq!(default_toggle_recording_key(""), "Alt+F7");
    }

    #[test]
    fn finds_a_gnome_key_conflict() {
        let text = "org.gnome.desktop.wm.keybindings toggle-maximized ['<Alt>F10']\n\
                    org.gnome.desktop.wm.keybindings close ['<Alt>F4']\n\
                    org.gnome.desktop.wm.keybindings switch-windows ['<Super>Tab', '<Alt>Tab']\n\
                    org.gnome.desktop.wm.keybindings maximize @as []\n\
                    org.gnome.settings-daemon.plugins.media-keys screenshot ['<Primary><Shift>s']\n";
        let find = |k| find_conflict(text, k);
        assert_eq!(
            find("Alt+F10").as_deref(),
            Some("org.gnome.desktop.wm.keybindings toggle-maximized")
        );
        assert_eq!(find("alt+f10").as_deref(), find("Alt+F10").as_deref());
        assert_eq!(find("Alt+F9"), None);
        assert_eq!(find("Alt+F11"), None);
        assert_eq!(find("Alt+F12"), None);
        assert_eq!(find("F10"), None);
        assert_eq!(
            find("Ctrl+Shift+S").as_deref(),
            Some("org.gnome.settings-daemon.plugins.media-keys screenshot")
        );
        assert_eq!(
            find("Super+Tab").as_deref(),
            Some("org.gnome.desktop.wm.keybindings switch-windows")
        );
        assert_eq!(find("Alt+"), None);
        assert_eq!(
            find_conflict("a b ['<Super>Page_Up']", "Super+PageUp").as_deref(),
            Some("a b")
        );
        assert_eq!(find_conflict("a b ['F9']", "F9").as_deref(), Some("a b"));
        assert_eq!(
            normalize_accel("<Mod4><Ctrl>x"),
            normalize_accel("Super+Control+X")
        );
    }
}
