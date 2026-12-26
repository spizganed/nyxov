//! Lock-free 18-language translation for the Nyxov UI and daemon.
//!
//! Call sites pass the canonical English text to [`t`] (or [`tf`] for text
//! with runtime values). The English text is the key into
//! `crates/nyxov-core/i18n/<code>.toml`, one flat `"English" = "translation"`
//! table per language. A missing key falls back to the English text.
//!
//! Templates for [`tf`] use numbered placeholders `{0}`, `{1}`, ... and never
//! `{}`, so translations can reorder them.
//!
//! `cargo test -p nyxov-core --test i18n_coverage -- --ignored --nocapture`
//! lists missing translations; with `NYXOV_I18N_DUMP=1` it also writes every
//! source key to `target/i18n-keys.txt`.

use std::collections::HashMap;
use std::fmt::{Display, Write as _};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// Display language preference (`"auto"` resolves from the OS locale).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Language {
    #[default]
    #[serde(rename = "auto")]
    Auto = 0,
    #[serde(rename = "en")]
    En = 1,
    #[serde(rename = "de")]
    De = 2,
    #[serde(rename = "fr")]
    Fr = 3,
    #[serde(rename = "es")]
    Es = 4,
    #[serde(rename = "pt-BR", alias = "pt-br")]
    PtBr = 5,
    #[serde(rename = "it")]
    It = 6,
    #[serde(rename = "nl")]
    Nl = 7,
    #[serde(rename = "pl")]
    Pl = 8,
    #[serde(rename = "ru")]
    Ru = 9,
    #[serde(rename = "uk")]
    Uk = 10,
    #[serde(rename = "cs")]
    Cs = 11,
    #[serde(rename = "tr")]
    Tr = 12,
    #[serde(rename = "sv")]
    Sv = 13,
    #[serde(rename = "fi")]
    Fi = 14,
    #[serde(rename = "zh-CN", alias = "zh-cn")]
    ZhCn = 15,
    #[serde(rename = "zh-TW", alias = "zh-tw")]
    ZhTw = 16,
    #[serde(rename = "ja")]
    Ja = 17,
    #[serde(rename = "ko")]
    Ko = 18,
}

impl Language {
    /// All selectable options in UI order (`System default` followed by the 18 languages).
    pub const ALL: [Self; 19] = [
        Self::Auto,
        Self::En,
        Self::De,
        Self::Fr,
        Self::Es,
        Self::PtBr,
        Self::It,
        Self::Nl,
        Self::Pl,
        Self::Ru,
        Self::Uk,
        Self::Cs,
        Self::Tr,
        Self::Sv,
        Self::Fi,
        Self::ZhCn,
        Self::ZhTw,
        Self::Ja,
        Self::Ko,
    ];

    /// All 18 concrete languages (excluding `Auto`).
    pub const LANGUAGES: [Self; 18] = [
        Self::En,
        Self::De,
        Self::Fr,
        Self::Es,
        Self::PtBr,
        Self::It,
        Self::Nl,
        Self::Pl,
        Self::Ru,
        Self::Uk,
        Self::Cs,
        Self::Tr,
        Self::Sv,
        Self::Fi,
        Self::ZhCn,
        Self::ZhTw,
        Self::Ja,
        Self::Ko,
    ];

    /// Canonical BCP-47 / config code (e.g. `"auto"`, `"en"`, `"pt-BR"`, `"zh-CN"`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::En => "en",
            Self::De => "de",
            Self::Fr => "fr",
            Self::Es => "es",
            Self::PtBr => "pt-BR",
            Self::It => "it",
            Self::Nl => "nl",
            Self::Pl => "pl",
            Self::Ru => "ru",
            Self::Uk => "uk",
            Self::Cs => "cs",
            Self::Tr => "tr",
            Self::Sv => "sv",
            Self::Fi => "fi",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::Ja => "ja",
            Self::Ko => "ko",
        }
    }

    /// Native display name of the language (`"System default"` for `Auto`).
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::Auto => "System default",
            Self::En => "English",
            Self::De => "Deutsch",
            Self::Fr => "Français",
            Self::Es => "Español",
            Self::PtBr => "Português (Brasil)",
            Self::It => "Italiano",
            Self::Nl => "Nederlands",
            Self::Pl => "Polski",
            Self::Ru => "Русский",
            Self::Uk => "Українська",
            Self::Cs => "Čeština",
            Self::Tr => "Türkçe",
            Self::Sv => "Svenska",
            Self::Fi => "Suomi",
            Self::ZhCn => "简体中文",
            Self::ZhTw => "繁體中文",
            Self::Ja => "日本語",
            Self::Ko => "한국어",
        }
    }

    /// Parse a language code (case-insensitive, accepts `-` or `_`).
    pub fn from_code(code: &str) -> Option<Self> {
        let norm = code.trim().to_ascii_lowercase().replace('_', "-");
        match norm.as_str() {
            "auto" => Some(Self::Auto),
            "en" => Some(Self::En),
            "de" => Some(Self::De),
            "fr" => Some(Self::Fr),
            "es" => Some(Self::Es),
            "pt-br" => Some(Self::PtBr),
            "it" => Some(Self::It),
            "nl" => Some(Self::Nl),
            "pl" => Some(Self::Pl),
            "ru" => Some(Self::Ru),
            "uk" => Some(Self::Uk),
            "cs" => Some(Self::Cs),
            "tr" => Some(Self::Tr),
            "sv" => Some(Self::Sv),
            "fi" => Some(Self::Fi),
            "zh-cn" => Some(Self::ZhCn),
            "zh-tw" => Some(Self::ZhTw),
            "ja" => Some(Self::Ja),
            "ko" => Some(Self::Ko),
            _ => None,
        }
    }

    /// Resolve `Auto` to a concrete [`Language`] using the OS locale, defaulting to [`Self::En`].
    pub fn resolve(self) -> Self {
        match self {
            Self::Auto => detect_system(),
            other => other,
        }
    }

    /// True when `self` is [`Self::Auto`]. Useful for `skip_serializing_if`.
    pub fn is_auto(&self) -> bool {
        *self == Self::Auto
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::En,
            2 => Self::De,
            3 => Self::Fr,
            4 => Self::Es,
            5 => Self::PtBr,
            6 => Self::It,
            7 => Self::Nl,
            8 => Self::Pl,
            9 => Self::Ru,
            10 => Self::Uk,
            11 => Self::Cs,
            12 => Self::Tr,
            13 => Self::Sv,
            14 => Self::Fi,
            15 => Self::ZhCn,
            16 => Self::ZhTw,
            17 => Self::Ja,
            18 => Self::Ko,
            _ => Self::En,
        }
    }
}

/// Parse a POSIX or BCP-47 locale tag (e.g. `"pl_PL.UTF-8"`, `"pt_BR"`, `"zh-TW"`, `"C"`)
/// into a supported concrete [`Language`], defaulting to [`Language::En`].
pub fn resolve_tag(tag: &str) -> Language {
    let stripped = tag
        .trim()
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace('_', "-");
    if stripped.is_empty() || stripped == "c" || stripped == "posix" {
        return Language::En;
    }
    let mut parts = stripped.split('-');
    let primary = parts.next().unwrap_or("");
    match primary {
        "en" => Language::En,
        "de" => Language::De,
        "fr" => Language::Fr,
        "es" => Language::Es,
        "pt" => Language::PtBr,
        "it" => Language::It,
        "nl" => Language::Nl,
        "pl" => Language::Pl,
        "ru" => Language::Ru,
        "uk" => Language::Uk,
        "cs" => Language::Cs,
        "tr" => Language::Tr,
        "sv" => Language::Sv,
        "fi" => Language::Fi,
        "zh" => {
            if parts.any(|p| matches!(p, "tw" | "hk" | "mo" | "hant")) {
                Language::ZhTw
            } else {
                Language::ZhCn
            }
        }
        "ja" => Language::Ja,
        "ko" => Language::Ko,
        _ => Language::En,
    }
}

fn env_locale() -> Option<String> {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(windows)]
fn windows_locale() -> Option<String> {
    // LOCALE_NAME_MAX_LENGTH is 85 UTF-16 code units including NUL.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
    }
    let mut buf = [0u16; 85];
    // SAFETY: `buf` is a valid writable UTF-16 buffer of length 85.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len > 1 {
        String::from_utf16(&buf[..(len as usize - 1)]).ok()
    } else {
        None
    }
}

/// Detect the active system language, defaulting to [`Language::En`].
pub fn detect_system() -> Language {
    if let Some(tag) = env_locale() {
        return resolve_tag(&tag);
    }
    #[cfg(windows)]
    if let Some(tag) = windows_locale() {
        return resolve_tag(&tag);
    }
    Language::En
}

static ACTIVE: AtomicU8 = AtomicU8::new(Language::En as u8);

/// Set the active language (`Auto` is resolved immediately).
pub fn set_language(lang: Language) {
    let resolved = lang.resolve();
    ACTIVE.store(resolved as u8, Ordering::Relaxed);
}

/// The currently active concrete [`Language`].
pub fn current() -> Language {
    Language::from_u8(ACTIVE.load(Ordering::Relaxed))
}

/// Translate canonical English text into the currently active language.
#[inline]
pub fn t(en: &'static str) -> &'static str {
    translate(current(), en)
}

/// Translate canonical English text into `lang`.
pub fn translate(lang: Language, en: &'static str) -> &'static str {
    table(lang.resolve()).get(en).copied().unwrap_or(en)
}

/// The English source of `text`, a result of [`t`] in the active language.
/// For a place that cannot draw the script of that language.
pub fn english(text: &'static str) -> &'static str {
    table(current())
        .iter()
        .find(|(_, v)| **v == text)
        .map_or(text, |(en, _)| en)
}

/// Translate the template `en`, then replace `{0}`, `{1}`, ... with `args`.
/// Unknown or out-of-range placeholders stay as written.
pub fn tf(en: &'static str, args: &[&dyn Display]) -> String {
    let mut rest = t(en);
    let mut out = String::with_capacity(rest.len());
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let arg = after.find('}').and_then(|close| {
            let index: usize = after[..close].parse().ok()?;
            Some((close, args.get(index)?))
        });
        match arg {
            Some((close, arg)) => {
                let _ = write!(out, "{arg}");
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Embedded translation file of `lang` (`None` for English and `Auto`).
fn source(lang: Language) -> Option<&'static str> {
    Some(match lang {
        Language::Auto | Language::En => return None,
        Language::De => include_str!("../i18n/de.toml"),
        Language::Fr => include_str!("../i18n/fr.toml"),
        Language::Es => include_str!("../i18n/es.toml"),
        Language::PtBr => include_str!("../i18n/pt-BR.toml"),
        Language::It => include_str!("../i18n/it.toml"),
        Language::Nl => include_str!("../i18n/nl.toml"),
        Language::Pl => include_str!("../i18n/pl.toml"),
        Language::Ru => include_str!("../i18n/ru.toml"),
        Language::Uk => include_str!("../i18n/uk.toml"),
        Language::Cs => include_str!("../i18n/cs.toml"),
        Language::Tr => include_str!("../i18n/tr.toml"),
        Language::Sv => include_str!("../i18n/sv.toml"),
        Language::Fi => include_str!("../i18n/fi.toml"),
        Language::ZhCn => include_str!("../i18n/zh-CN.toml"),
        Language::ZhTw => include_str!("../i18n/zh-TW.toml"),
        Language::Ja => include_str!("../i18n/ja.toml"),
        Language::Ko => include_str!("../i18n/ko.toml"),
    })
}

/// Parsed table of `lang`, built once. The parsed strings are leaked on
/// purpose: they live for the whole process anyway.
fn table(lang: Language) -> &'static HashMap<&'static str, &'static str> {
    static TABLES: [OnceLock<HashMap<&'static str, &'static str>>; 19] =
        [const { OnceLock::new() }; 19];
    TABLES[lang as usize].get_or_init(|| {
        // A broken file gives English; the `files_parse` test catches it.
        let parsed: HashMap<String, String> = source(lang)
            .and_then(|text| toml::from_str(text).ok())
            .unwrap_or_default();
        parsed
            .into_iter()
            .map(|(k, v)| -> (&'static str, &'static str) {
                (Box::leak(k.into_boxed_str()), Box::leak(v.into_boxed_str()))
            })
            .collect()
    })
}

/// Language saved by the UI in `ui.toml` (`language = "<code>"`), for the
/// daemon. A missing file, key or bad value gives [`Language::Auto`].
pub fn ui_language() -> Language {
    #[derive(Deserialize)]
    struct Ui {
        #[serde(default)]
        language: Language,
    }
    std::fs::read_to_string(crate::config::ui_path())
        .ok()
        .and_then(|text| toml::from_str::<Ui>(&text).ok())
        .map_or(Language::Auto, |ui| ui.language)
}

/// The default accent of the UI (`accent` in `ui.toml`).
pub const DEFAULT_ACCENT: &str = "#E53935";

/// The red of the logo.
pub const BRAND_RED: u32 = 0xE53935;

/// The default accent of 0.3.6 to 0.3.8. The app of these versions wrote it
/// into `ui.toml` without a choice of the user.
pub const OLD_DEFAULT_ACCENT: &str = "#38BDF8";

/// The colour to tint the monochrome app icons with (`0xRRGGBB`): the
/// `accent` of `ui.toml` while `tint_icons` is on (the default), else `None`.
/// The default accent, a missing file or a bad value gives the red of the logo.
pub fn ui_icon_tint() -> Option<u32> {
    icon_tint(&std::fs::read_to_string(crate::config::ui_path()).unwrap_or_default())
}

fn icon_tint(ui_toml: &str) -> Option<u32> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Ui {
        accent: Option<String>,
        tint_icons: Option<bool>,
        look_version: u8,
    }
    let ui = toml::from_str::<Ui>(ui_toml).unwrap_or_default();
    ui.tint_icons.unwrap_or(true).then(|| {
        (ui.accent.as_deref())
            // The app shows red then, and writes it with its next change.
            .filter(|a| ui.look_version > 0 || !a.eq_ignore_ascii_case(OLD_DEFAULT_ACCENT))
            .and_then(parse_hex_rgb)
            .unwrap_or(BRAND_RED)
    })
}

/// `#RRGGBB` (the `#` is optional) to `0xRRGGBB`.
pub fn parse_hex_rgb(text: &str) -> Option<u32> {
    let hex = text.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_has_the_colour_of_the_app() {
        assert_eq!(icon_tint(""), Some(BRAND_RED));
        assert_eq!(icon_tint("accent = 'no colour'"), Some(BRAND_RED));
        assert_eq!(icon_tint("accent = '#10B981'"), Some(0x10B981));
        // The old default is red now, a chosen blue stays.
        assert_eq!(icon_tint("accent = '#38bdf8'"), Some(BRAND_RED));
        assert_eq!(
            icon_tint("accent = '#38BDF8'\nlook_version = 1"),
            Some(0x38BDF8)
        );
        assert_eq!(icon_tint("tint_icons = false"), None);
    }

    #[test]
    fn code_round_trip() {
        for lang in Language::ALL {
            assert_eq!(Language::from_code(lang.code()), Some(lang));
            assert!(!lang.native_name().is_empty());
        }
        assert_eq!(Language::LANGUAGES.len(), 18);
        assert_eq!(Language::from_code("pt_br"), Some(Language::PtBr));
        assert_eq!(Language::from_code("ZH-TW"), Some(Language::ZhTw));
        assert_eq!(Language::from_code("unknown"), None);
    }

    #[test]
    fn resolve_locale_tags() {
        assert_eq!(resolve_tag("pl_PL.UTF-8"), Language::Pl);
        assert_eq!(resolve_tag("pt_BR.UTF-8"), Language::PtBr);
        assert_eq!(resolve_tag("zh-TW"), Language::ZhTw);
        assert_eq!(resolve_tag("zh_HK.UTF-8"), Language::ZhTw);
        assert_eq!(resolve_tag("zh-Hant"), Language::ZhTw);
        assert_eq!(resolve_tag("zh_CN.UTF-8"), Language::ZhCn);
        assert_eq!(resolve_tag("de_DE@euro"), Language::De);
        assert_eq!(resolve_tag("en_US.UTF-8"), Language::En);
        assert_eq!(resolve_tag("C"), Language::En);
        assert_eq!(resolve_tag("POSIX"), Language::En);
        assert_eq!(resolve_tag(""), Language::En);
        assert_eq!(resolve_tag("xx_XX"), Language::En);
    }

    #[test]
    fn files_parse() {
        for lang in Language::LANGUAGES {
            let text = source(lang).unwrap_or_default();
            toml::from_str::<HashMap<String, String>>(text)
                .unwrap_or_else(|err| panic!("{}.toml: {err}", lang.code()));
        }
    }

    #[test]
    fn all_non_english_languages_translate_core_keys() {
        let core_keys = ["Settings", "Audio Tracks", "Stop recording", "Save clip"];
        for lang in Language::LANGUAGES {
            for key in core_keys {
                let translated = translate(lang, key);
                if lang == Language::En {
                    assert_eq!(translated, key);
                } else {
                    assert!(
                        !translated.is_empty(),
                        "{lang:?} returned empty for {key:?}"
                    );
                    assert_ne!(
                        translated, key,
                        "{lang:?} did not translate core key {key:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn tf_fills_placeholders() {
        let one: &dyn Display = &1;
        let name: &dyn Display = &"a{1}b";
        // English is the template itself; args are not re-scanned.
        assert_eq!(
            tf("{1} of {0} {2} {x} {", &[one, name]),
            "a{1}b of 1 {2} {x} {"
        );
        assert_eq!(tf("no args", &[]), "no args");
    }
}
