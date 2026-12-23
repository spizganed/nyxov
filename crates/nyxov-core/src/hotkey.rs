//! The save-clip key combination, for example `Alt+F10`.

use std::fmt;

/// Modifier keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

/// A parsed key combination, for example `Alt+F10`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: Mods,
    /// Key name: `F1`..`F24`, `A`..`Z`, `0`..`9` or one of [`NAMED`].
    pub key: String,
}

/// Hotkey parse error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bad hotkey: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

/// A named key and its code in each backend.
struct Named {
    name: &'static str,
    /// X11 keysym.
    keysym: u32,
    /// Linux input key code (`KEY_*`).
    evdev: u16,
    /// Windows virtual-key code.
    vk: u32,
    /// Name in the XDG shortcuts and compositor syntax (xkb keysym name).
    xkb: &'static str,
}

const fn named(name: &'static str, keysym: u32, evdev: u16, vk: u32, xkb: &'static str) -> Named {
    Named {
        name,
        keysym,
        evdev,
        vk,
        xkb,
    }
}

const NAMED: [Named; 13] = [
    named("Space", 0x20, 57, 0x20, "space"),
    named("Print", 0xff61, 99, 0x2c, "Print"),
    named("Pause", 0xff13, 119, 0x13, "Pause"),
    named("Insert", 0xff63, 110, 0x2d, "Insert"),
    named("Home", 0xff50, 102, 0x24, "Home"),
    named("End", 0xff57, 107, 0x23, "End"),
    named("Delete", 0xffff, 111, 0x2e, "Delete"),
    named("PageUp", 0xff55, 104, 0x21, "Page_Up"),
    named("PageDown", 0xff56, 109, 0x22, "Page_Down"),
    named("Up", 0xff52, 103, 0x26, "Up"),
    named("Down", 0xff54, 108, 0x28, "Down"),
    named("Left", 0xff51, 105, 0x25, "Left"),
    named("Right", 0xff53, 106, 0x27, "Right"),
];

/// A supported mouse button for global hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseBtn {
    /// Middle mouse button (`Mouse3`, X11 button 2, `BTN_MIDDLE`).
    Middle,
    /// Back side button (`Mouse4`, X11 button 8, `BTN_SIDE`, `XBUTTON1`).
    Back,
    /// Forward side button (`Mouse5`, X11 button 9, `BTN_EXTRA`, `XBUTTON2`).
    Forward,
}

impl MouseBtn {
    /// Canonical hotkey key name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Middle => "Mouse3",
            Self::Back => "Mouse4",
            Self::Forward => "Mouse5",
        }
    }

    /// X11 button number for `XGrabButton`.
    pub const fn x11_button(self) -> u8 {
        match self {
            Self::Middle => 2,
            Self::Back => 8,
            Self::Forward => 9,
        }
    }

    /// Linux input button code (`BTN_MIDDLE`, `BTN_SIDE`, `BTN_EXTRA`).
    pub const fn evdev_code(self) -> u16 {
        match self {
            Self::Middle => 274,
            Self::Back => 275,
            Self::Forward => 276,
        }
    }

    /// Windows `RAWMOUSE::usButtonFlags` press bit (`RI_MOUSE_*_DOWN`).
    pub const fn win_raw_down_flag(self) -> u16 {
        match self {
            Self::Middle => 0x0010,  // RI_MOUSE_MIDDLE_BUTTON_DOWN
            Self::Back => 0x0040,    // RI_MOUSE_BUTTON_4_DOWN
            Self::Forward => 0x0080, // RI_MOUSE_BUTTON_5_DOWN
        }
    }

    /// Parse a canonical name or common alias.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "mouse3" | "middle" => Some(Self::Middle),
            "mouse4" | "back" | "xbutton1" => Some(Self::Back),
            "mouse5" | "forward" | "xbutton2" => Some(Self::Forward),
            _ => None,
        }
    }
}

fn named_key(key: &str) -> Option<&'static Named> {
    NAMED.iter().find(|n| n.name == key)
}

/// The canonical key name for a name in any case (`pageup`, `F9`, `k`,
/// `mouse4`, `back`), or `None` when Nyxov cannot bind it.
pub fn normalize_key(k: &str) -> Option<String> {
    if let Some(btn) = MouseBtn::from_name(k) {
        return Some(btn.name().to_string());
    }
    let up = k.to_ascii_uppercase();
    if up.len() == 1 && up.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Some(up);
    }
    if let Some(n) = up.strip_prefix('F')
        && let Ok(n) = n.parse::<u8>()
        && (1..=24).contains(&n)
    {
        return Some(format!("F{n}"));
    }
    NAMED
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case(k))
        .map(|n| n.name.to_string())
}

impl Hotkey {
    /// Parse `Mod+Mod+Key`. Case does not matter.
    pub fn parse(s: &str) -> Result<Self, ParseError> {
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        let (key, mods_in) = parts
            .split_last()
            .filter(|(k, _)| !k.is_empty())
            .ok_or_else(|| ParseError(s.into()))?;
        let mut mods = Mods::default();
        for m in mods_in {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "alt" => mods.alt = true,
                "shift" => mods.shift = true,
                "super" | "logo" | "meta" | "win" => mods.logo = true,
                _ => return Err(ParseError(format!("{s}: unknown modifier {m}"))),
            }
        }
        let key = normalize_key(key).ok_or_else(|| ParseError(format!("{s}: unknown key")))?;
        Ok(Self { mods, key })
    }

    /// The key as text, for example `Ctrl+Shift+S`.
    pub fn label(&self) -> String {
        let mut out = Vec::new();
        for (on, name) in [
            (self.mods.ctrl, "Ctrl"),
            (self.mods.alt, "Alt"),
            (self.mods.shift, "Shift"),
            (self.mods.logo, "Super"),
        ] {
            if on {
                out.push(name);
            }
        }
        out.push(&self.key);
        out.join("+")
    }

    /// The trigger in the XDG "shortcuts" format, for example `ALT+F10`.
    /// Empty for mouse buttons, which the GlobalShortcuts portal does not
    /// accept.
    pub fn portal_trigger(&self) -> String {
        if self.is_mouse() {
            return String::new();
        }
        let mut out = Vec::new();
        for (on, name) in [
            (self.mods.ctrl, "CTRL"),
            (self.mods.alt, "ALT"),
            (self.mods.shift, "SHIFT"),
            (self.mods.logo, "LOGO"),
        ] {
            if on {
                out.push(name.to_string());
            }
        }
        let key = if self.key.len() == 1 {
            self.key.to_ascii_lowercase()
        } else {
            self.xkb_name()
        };
        out.push(key);
        out.join("+")
    }

    /// The mouse button if this hotkey uses one.
    pub fn mouse_button(&self) -> Option<MouseBtn> {
        MouseBtn::from_name(&self.key)
    }

    /// True if this hotkey is a mouse button (`Mouse3`, `Mouse4`, `Mouse5`).
    pub fn is_mouse(&self) -> bool {
        self.mouse_button().is_some()
    }

    /// The X11 button number for mouse hotkeys (`XGrabButton`).
    pub fn x11_button(&self) -> Option<u8> {
        self.mouse_button().map(MouseBtn::x11_button)
    }

    /// The key name in compositor configs and the portal (xkb keysym
    /// name): `Page_Up`, `F9`, `K`.
    pub fn xkb_name(&self) -> String {
        named_key(&self.key).map_or_else(|| self.key.clone(), |n| n.xkb.to_string())
    }

    /// The key types text or moves the cursor, so a bare press in a game or
    /// chat also saves a clip. False for any key with a modifier, for mouse
    /// buttons, and for keys that type nothing (`F1`..`F24`, `Print`, `Pause`).
    pub fn types_text_bare(&self) -> bool {
        if self.is_mouse() {
            return false;
        }
        let m = self.mods;
        let bare = !(m.ctrl || m.alt || m.shift || m.logo);
        let function = self.key.len() > 1 && self.key.starts_with('F');
        let silent = function || matches!(self.key.as_str(), "Print" | "Pause");
        bare && !silent
    }

    /// The combination is one a desktop keeps for itself (close window,
    /// lock, switch console).
    pub fn desktop_reserved(&self) -> bool {
        if self.is_mouse() {
            return false;
        }
        let m = self.mods;
        let k = self.key.as_str();
        let fkey = k
            .strip_prefix('F')
            .and_then(|n| n.parse::<u8>().ok())
            .filter(|n| (1..=12).contains(n));
        (m.alt && !(m.ctrl || m.shift || m.logo) && k == "F4")
            || (m.ctrl && m.alt && !(m.shift || m.logo) && (k == "Delete" || fkey.is_some()))
            || (m.logo && !(m.ctrl || m.alt || m.shift) && matches!(k, "L" | "D"))
    }

    /// The Windows virtual-key code of the key for `RegisterHotKey`.
    /// `None` for mouse buttons (handled via Raw Input instead).
    pub fn win_vk(&self) -> Option<u32> {
        if self.is_mouse() {
            return None;
        }
        let k = self.key.as_str();
        if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
            return (1..=24).contains(&n).then_some(0x70 + n - 1);
        }
        if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() {
            return Some(u32::from(k.as_bytes()[0].to_ascii_uppercase()));
        }
        named_key(k).map(|n| n.vk)
    }

    /// The X11 keysym of the key. `0` for mouse buttons (use [`Self::x11_button`]).
    pub fn x11_keysym(&self) -> u32 {
        if self.is_mouse() {
            return 0;
        }
        let k = self.key.as_str();
        if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
            return 0xffbe + n - 1;
        }
        // Letters use the lower case keysym; digits are ASCII.
        named_key(k).map_or_else(
            || u32::from(k.as_bytes()[0].to_ascii_lowercase()),
            |n| n.keysym,
        )
    }

    /// The Linux input key code (`KEY_*` or `BTN_*`) of the key, if it has one.
    pub fn evdev_code(&self) -> Option<u16> {
        if let Some(btn) = self.mouse_button() {
            return Some(btn.evdev_code());
        }
        let k = self.key.as_str();
        if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
            return match n {
                1..=10 => Some(58 + n),
                11 => Some(87),
                12 => Some(88),
                13..=24 => Some(183 + n - 13),
                _ => None,
            };
        }
        let rows: [(&str, u16); 3] = [("QWERTYUIOP", 16), ("ASDFGHJKL", 30), ("ZXCVBNM", 44)];
        if k.len() == 1 {
            let c = k.as_bytes()[0];
            if c.is_ascii_digit() {
                return Some(if c == b'0' {
                    11
                } else {
                    u16::from(c - b'1') + 2
                });
            }
            for (row, base) in rows {
                if let Some(i) = row.bytes().position(|b| b == c) {
                    return Some(base + i as u16);
                }
            }
            return None;
        }
        named_key(k).map(|n| n.evdev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_key_parses_and_formats_for_each_backend() {
        for (text, label, portal, keysym, evdev, vk) in [
            ("home", "Home", "Home", 0xff50, Some(102), Some(0x24)),
            ("f9", "F9", "F9", 0xffc6, Some(67), Some(0x78)),
            ("k", "K", "k", 0x6b, Some(37), Some(0x4b)),
            (
                "pagedown",
                "PageDown",
                "Page_Down",
                0xff56,
                Some(109),
                Some(0x22),
            ),
            ("Delete", "Delete", "Delete", 0xffff, Some(111), Some(0x2e)),
            ("Left", "Left", "Left", 0xff51, Some(105), Some(0x25)),
        ] {
            let h = Hotkey::parse(text).unwrap();
            assert_eq!(h.mods, Mods::default(), "{text}");
            assert_eq!(h.label(), label);
            assert_eq!(h.portal_trigger(), portal);
            assert_eq!(h.x11_keysym(), keysym);
            assert_eq!(h.evdev_code(), evdev);
            assert_eq!(h.win_vk(), vk);
        }
    }

    #[test]
    fn a_combo_formats_for_the_portal() {
        let h = Hotkey::parse("ctrl+shift+PageUp").unwrap();
        assert_eq!(h.label(), "Ctrl+Shift+PageUp");
        assert_eq!(h.portal_trigger(), "CTRL+SHIFT+Page_Up");
        // XKB names are case sensitive.
        let space = Hotkey::parse("Alt+Space").unwrap();
        assert_eq!(space.portal_trigger(), "ALT+space");
        assert_eq!(h.xkb_name(), "Page_Up");
    }

    #[test]
    fn bad_keys_are_refused() {
        for bad in ["", "+", "Ctrl+", "Ctrl+Foo", "Foo+K", "F25", "Tab"] {
            assert!(Hotkey::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_bare_typing_key_is_risky() {
        let risky = |s: &str| Hotkey::parse(s).unwrap().types_text_bare();
        assert!(risky("K") && risky("F") && risky("Home") && risky("Space") && risky("5"));
        assert!(!risky("F9") && !risky("Print") && !risky("Pause"));
        assert!(!risky("Alt+K") && !risky("Shift+Home"));
    }

    #[test]
    fn desktop_reserved_combos() {
        let reserved = |s: &str| Hotkey::parse(s).unwrap().desktop_reserved();
        for r in ["Alt+F4", "Ctrl+Alt+Delete", "Ctrl+Alt+F2", "Super+L"] {
            assert!(reserved(r), "{r}");
        }
        for ok in ["F4", "Alt+F10", "Ctrl+Alt+K", "Super+K", "Ctrl+Shift+F4"] {
            assert!(!reserved(ok), "{ok}");
        }
    }

    #[test]
    fn mouse_buttons_parse_and_map_for_each_backend() {
        for (input, label, btn, x11_btn, evdev, raw_flag) in [
            ("mouse3", "Mouse3", MouseBtn::Middle, 2, 274, 0x0010),
            ("Middle", "Mouse3", MouseBtn::Middle, 2, 274, 0x0010),
            ("mouse4", "Mouse4", MouseBtn::Back, 8, 275, 0x0040),
            ("Back", "Mouse4", MouseBtn::Back, 8, 275, 0x0040),
            ("xbutton1", "Mouse4", MouseBtn::Back, 8, 275, 0x0040),
            ("mouse5", "Mouse5", MouseBtn::Forward, 9, 276, 0x0080),
            ("Forward", "Mouse5", MouseBtn::Forward, 9, 276, 0x0080),
            ("xbutton2", "Mouse5", MouseBtn::Forward, 9, 276, 0x0080),
        ] {
            let h = Hotkey::parse(input).unwrap();
            assert_eq!(h.label(), label, "{input}");
            assert!(h.is_mouse(), "{input}");
            assert_eq!(h.mouse_button(), Some(btn), "{input}");
            assert_eq!(h.x11_button(), Some(x11_btn), "{input}");
            assert_eq!(h.x11_keysym(), 0, "{input}");
            assert_eq!(h.evdev_code(), Some(evdev), "{input}");
            assert_eq!(h.win_vk(), None, "{input}");
            assert_eq!(btn.win_raw_down_flag(), raw_flag, "{input}");
            assert_eq!(h.portal_trigger(), "", "{input}");
            assert!(!h.types_text_bare(), "{input}");
            assert!(!h.desktop_reserved(), "{input}");
        }
        let combo = Hotkey::parse("Ctrl+Back").unwrap();
        assert_eq!(combo.label(), "Ctrl+Mouse4");
        assert!(combo.mods.ctrl);
        assert_eq!(combo.x11_button(), Some(8));
        assert_eq!(combo.evdev_code(), Some(275));
    }
}
