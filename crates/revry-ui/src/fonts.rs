//! The bundled font: Geist, the one UI font (variable weight). Many systems
//! do not have it, so the binary carries it. Licence:
//! `assets/fonts/Geist-OFL.txt`.

use std::borrow::Cow;
use std::sync::LazyLock;

use gpui_kit::{App, FontFeatureTag, FontFeatures};

/// Family name of the bundled font.
pub const FAMILY: &str = "Geist";

const GEIST: &[u8] = include_bytes!("../assets/fonts/Geist[wght].ttf");

/// Register the bundled font with the GPUI text system.
pub fn register(cx: &mut App) {
    if let Err(err) = cx.text_system().add_fonts(vec![Cow::Borrowed(GEIST)]) {
        log::warn!("cannot load the bundled font: {err}");
    }
}

/// Tabular numerals (`tnum`): every digit has one width, so timecodes,
/// sizes and percentages do not jitter as they change.
pub fn tnum() -> FontFeatures {
    static TNUM: LazyLock<FontFeatures> =
        LazyLock::new(|| FontFeatures::new([(FontFeatureTag::expect_valid(*b"tnum"), 1)]));
    TNUM.clone()
}
