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
    /// Key name: `F1`..`F24`, `A`..`Z`, `0`..`9`, `Space`, `Print`,
    /// `Pause`, `Insert`, `Home`, `End`.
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

const NAMED: [&str; 6] = ["Space", "Print", "Pause", "Insert", "Home", "End"];

fn normalize_key(k: &str) -> Option<String> {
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
        .find(|n| n.eq_ignore_ascii_case(k))
        .map(|n| n.to_string())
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
    pub fn portal_trigger(&self) -> String {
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
            self.key.clone()
        };
        out.push(key);
        out.join("+")
    }

    /// The X11 keysym of the key.
    pub fn x11_keysym(&self) -> u32 {
        let k = self.key.as_str();
        if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
            return 0xffbe + n - 1;
        }
        match k {
            "Space" => 0x20,
            "Print" => 0xff61,
            "Pause" => 0xff13,
            "Insert" => 0xff63,
            "Home" => 0xff50,
            "End" => 0xff57,
            // Letters use the lower case keysym; digits are ASCII.
            _ => u32::from(k.as_bytes()[0].to_ascii_lowercase()),
        }
    }

    /// The Linux input key code (`KEY_*`) of the key, if it has one.
    pub fn evdev_code(&self) -> Option<u16> {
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
        match k {
            "Space" => Some(57),
            "Print" => Some(99),
            "Pause" => Some(119),
            "Insert" => Some(110),
            "Home" => Some(102),
            "End" => Some(107),
            _ => None,
        }
    }
}
