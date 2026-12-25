//! Design tokens. This is the only module that holds colours, sizes,
//! type and durations. Screens read them from here and do not use literals.
//!
//! Visual identity: strictly flat. Solid surfaces, 1 px hairlines, no
//! gradients, glows or drop shadows. The accent (`ui.toml` `accent`, Crimson
//! by default) marks live recording, the playhead, active pills and the
//! selected card. Emerald marks only "Recommended".

use std::time::Duration;

use gpui_kit::base::Spring;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Global, Hsla, Pixels, Rems, Rgba, Window, px, rems, rgb};
use serde::{Deserialize, Serialize};

/// The three built-in themes. The aliases read the names that older
/// `ui.toml` files hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeName {
    #[default]
    #[serde(alias = "oled-pitch", alias = "oled_pitch", alias = "OledPitch")]
    Oled,
    #[serde(
        alias = "studio-charcoal",
        alias = "studio_charcoal",
        alias = "StudioCharcoal"
    )]
    Dark,
    #[serde(
        alias = "daylight-paper",
        alias = "daylight_paper",
        alias = "DaylightPaper"
    )]
    Light,
}

impl ThemeName {
    pub const ALL: [Self; 3] = [Self::Oled, Self::Dark, Self::Light];

    pub fn label(self) -> &'static str {
        match self {
            Self::Oled => crate::i18n::t("Dark"),
            Self::Dark => crate::i18n::t("Dark grey"),
            Self::Light => crate::i18n::t("Light"),
        }
    }

    pub fn is_dark(self) -> bool {
        !matches!(self, Self::Light)
    }
}

/// The interface size (Appearance): a share of `REM_PX`, so it scales
/// every text, control and gap at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiScale {
    Small,
    #[default]
    Default,
    Large,
    Larger,
    Largest,
}

impl UiScale {
    pub const ALL: [Self; 5] = [
        Self::Small,
        Self::Default,
        Self::Large,
        Self::Larger,
        Self::Largest,
    ];

    /// The next size up or down. The smallest and the largest stay.
    pub fn step(self, up: bool) -> Self {
        let ix = self as usize;
        let ix = if up { ix + 1 } else { ix.saturating_sub(1) };
        Self::ALL[ix.min(Self::ALL.len() - 1)]
    }

    /// Percent of the default size.
    pub fn percent(self) -> u16 {
        match self {
            Self::Small => 90,
            Self::Default => 100,
            Self::Large => 115,
            Self::Larger => 130,
            Self::Largest => 150,
        }
    }

    /// One rem at this size.
    pub fn rem(self) -> Pixels {
        px(REM_PX * f32::from(self.percent()) / 100.)
    }
}

/// Colour roles of one theme. Values are sRGB `0xRRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Window background.
    pub canvas: u32,
    /// Rail, bars, cards and other panels.
    pub panel: u32,
    /// Hairline borders and separators.
    pub border: u32,
    /// Main text.
    pub text: u32,
    /// Secondary text: details, hints, labels.
    pub text_muted: u32,
    /// Row or control under the pointer.
    pub hover: u32,
    /// Card under the pointer.
    pub lift: u32,
    /// Row or control while it is pressed.
    pub pressed: u32,
    /// Fill of a selected item (segment, pill, nav item, row): an accent
    /// tint. Its edge is `signal_text`.
    pub selected: u32,
    /// The accent fill (`ui.toml` `accent`): the REC dot, the playhead,
    /// trim handles, active pills, primary buttons.
    pub signal: u32,
    /// The accent for text and edges, moved toward the text colour until it
    /// keeps 4.5:1 contrast on every surface.
    pub signal_text: u32,
    /// Text on the accent fill: white or near black, by luminance.
    pub on_signal: u32,
    /// Emerald fill, only for "Recommended".
    pub recommended: u32,
    /// The Emerald fill under the pointer or pressed.
    pub recommended_hover: u32,
    /// Text on the Emerald fill. Dark in every theme, because white on
    /// Emerald is below 3:1.
    pub recommended_text: u32,
    /// Error text.
    pub danger_text: u32,
    /// Warning text and its dot.
    pub warning: u32,
    /// Keyboard focus ring.
    pub focus: u32,
    /// Area behind the video picture.
    pub stage: u32,
    /// Text over the stage or over a thumbnail. Light in every theme,
    /// because the stage is dark in every theme.
    pub on_stage: u32,
    /// Tick marks of the scrub bar.
    pub tick: u32,
}

/// The default accent: the red of the logo.
pub const DEFAULT_ACCENT: u32 = nyxov_core::i18n::BRAND_RED;
/// The blue of Settings, and what the light theme shows for it: Sky is too
/// bright there.
const SKY: u32 = 0x38BDF8;
const SKY_LIGHT: u32 = 0x0284C7;
/// The red of the logo and of a full recording, whatever the accent is.
const RED: u32 = nyxov_core::i18n::BRAND_RED;
/// The accents of Settings: Crimson, Sky, Amber, Emerald, Violet, Pure White.
pub static ACCENTS: [&str; 6] = [
    "#E53935", "#38BDF8", "#F59E0B", "#10B981", "#8B5CF6", "#FFFFFF",
];
const EMERALD: u32 = 0x22C55E;
const EMERALD_HOVER: u32 = 0x16A34A;
const EMERALD_TEXT: u32 = 0x052E16;
const ON_STAGE: u32 = 0xF4F4F5;
const WHITE: u32 = 0xFFFFFF;
/// Near black text on a bright accent.
const INK: u32 = 0x0B0B0D;

impl ThemeName {
    /// The palette with the default accent.
    pub fn palette(self) -> Palette {
        let base = match self {
            Self::Oled => Palette {
                canvas: 0x000000,
                panel: 0x101013,
                border: 0x4A4A54,
                text: 0xFAFAFA,
                text_muted: 0xC2C2CA,
                hover: 0x1F1F25,
                lift: 0x1F1F25,
                pressed: 0x2A2A31,
                selected: 0,
                signal: 0,
                signal_text: 0,
                on_signal: 0,
                recommended: EMERALD,
                recommended_hover: EMERALD_HOVER,
                recommended_text: EMERALD_TEXT,
                danger_text: 0xFF6B61,
                warning: 0xE5A00D,
                focus: 0xFAFAFA,
                stage: 0x000000,
                on_stage: ON_STAGE,
                tick: 0x4A4A54,
            },
            // Discord-style grey.
            Self::Dark => Palette {
                canvas: 0x1E1F22,
                panel: 0x18191C,
                border: 0x3F4147,
                text: 0xF2F3F5,
                text_muted: 0xB5BAC1,
                hover: 0x292B2F,
                lift: 0x292B2F,
                pressed: 0x313338,
                selected: 0,
                signal: 0,
                signal_text: 0,
                on_signal: 0,
                recommended: EMERALD,
                recommended_hover: EMERALD_HOVER,
                recommended_text: EMERALD_TEXT,
                danger_text: 0xFF8A80,
                warning: 0xE5A00D,
                focus: 0xF2F3F5,
                stage: 0x000000,
                on_stage: ON_STAGE,
                tick: 0x3F4147,
            },
            Self::Light => Palette {
                canvas: 0xF4F4F5,
                panel: 0xFFFFFF,
                border: 0xE4E4E7,
                text: 0x18181B,
                text_muted: 0x5B5B63,
                hover: 0xF0F0F2,
                lift: 0xF0F0F2,
                pressed: 0xE6E6E9,
                selected: 0,
                signal: 0,
                signal_text: 0,
                on_signal: 0,
                recommended: EMERALD,
                recommended_hover: EMERALD_HOVER,
                recommended_text: EMERALD_TEXT,
                danger_text: 0xB42318,
                warning: 0x8A5A00,
                focus: 0x18181B,
                stage: 0x0B0B0D,
                on_stage: ON_STAGE,
                tick: 0xC9C9CF,
            },
        };
        base.with_accent(DEFAULT_ACCENT)
    }
}

impl Palette {
    /// Fill the accent roles from `accent` (`0xRRGGBB`).
    pub fn with_accent(mut self, accent: u32) -> Self {
        // White on Light: sliders and selected rows would not show.
        let light = luminance(self.panel) > 0.5;
        let accent = if contrast(accent, self.panel) < 1.3 {
            self.text
        } else if light && accent == SKY {
            SKY_LIGHT
        } else {
            accent
        };
        let tint = if light { 0.10 } else { 0.14 };
        self.signal = accent;
        self.selected = mix_rgb(self.panel, accent, tint);
        let surfaces = [
            self.canvas,
            self.panel,
            self.hover,
            self.lift,
            self.selected,
        ];
        self.signal_text = (0..=10)
            .map(|step| mix_rgb(accent, self.text, step as f32 / 10.0))
            .find(|c| surfaces.iter().all(|bg| contrast(*c, *bg) >= 4.5))
            .unwrap_or(self.text);
        self.on_signal = on_accent(accent);
        self
    }

    /// The accent fill under the pointer: a step toward the text on it, or
    /// away from it where that step would cost the text its contrast.
    fn accent_hover(&self) -> u32 {
        let toward = mix_rgb(self.signal, self.on_signal, 0.12);
        if contrast(self.on_signal, toward) >= 4.5 {
            return toward;
        }
        let away = if self.on_signal == INK { WHITE } else { INK };
        mix_rgb(self.signal, away, 0.12)
    }
}

/// The text colour for a fill of `accent`: near black or white, whichever
/// reads better. Every accent of Settings takes near black.
pub fn on_accent(accent: u32) -> u32 {
    if contrast(INK, accent) >= contrast(WHITE, accent) {
        INK
    } else {
        WHITE
    }
}

/// `#RRGGBB` (or `RRGGBB`) to `0xRRGGBB`.
pub fn parse_hex(text: &str) -> Option<u32> {
    nyxov_core::i18n::parse_hex_rgb(text)
}

/// `a` with `b` mixed in by `t` (0 to 1), per sRGB channel.
fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let ch = |shift: u32| {
        let (x, y) = (((a >> shift) & 0xFF) as f32, ((b >> shift) & 0xFF) as f32);
        ((x + (y - x) * t).round() as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}

/// Convert a palette value to a GPUI colour.
pub fn color(value: u32) -> Hsla {
    let rgba: Rgba = rgb(value);
    rgba.into()
}

/// One rem in pixels at the default interface size (`UiScale`). Every size below is in
/// rems, so this one value scales the whole UI; only hairlines, focus rings
/// and other marks stay in pixels.
pub const REM_PX: f32 = 16.0;

/// Spacing scale (3, 5, 9, 14, 18, 27, 36 px at the 14.4 px rem).
pub mod space {
    use super::{Rems, rems};
    pub const XXS: Rems = rems(0.1875);
    pub const XS: Rems = rems(0.3125);
    pub const SM: Rems = rems(0.625);
    pub const MD: Rems = rems(0.9375);
    pub const LG: Rems = rems(1.25);
    pub const XL: Rems = rems(1.875);
    pub const XXL: Rems = rems(2.5);
}

/// Type sizes. At most two sizes in one area.
pub mod text {
    use super::{Rems, rems};
    /// Detail lines, hints, footer.
    pub const DETAIL: Rems = rems(0.8125);
    /// The number in a badge.
    pub const BADGE: Rems = rems(0.6875);
    /// Row titles, body text, buttons.
    pub const BODY: Rems = rems(0.9375);
    /// Panel titles and empty-state headings.
    pub const TITLE: Rems = rems(1.0625);
    /// The transport timecode readout.
    pub const READOUT: Rems = rems(1.25);
}

/// Fixed geometry.
pub mod size {
    use super::{Pixels, Rems, px, rems};
    /// Hairline border. A physical pixel width on purpose: it must stay
    /// 1 px at every zoom level.
    pub const HAIRLINE: Pixels = px(1.);
    /// The release notes in the update banner scroll past this height.
    pub const UPDATE_NOTES_H: Rems = rems(10.);
    /// The custom top bar (38 px at 100 %).
    pub const TOP_BAR: Rems = rems(2.625);
    /// A pill of the top bar (capture status, Daemon stopped).
    pub const PILL_H: Rems = rems(1.75);
    /// Width of the Shortcuts & Help modal.
    pub const HELP_W: Rems = rems(60.);
    /// Key column of the help dialog: three keycaps wide.
    pub const HELP_KEYS_W: Rems = rems(7.75);
    /// Width of a toast.
    pub const TOAST_W: Rems = rems(26.);
    /// Smallest width of a clip card. The grid fits as many columns as
    /// the window allows and stretches the cards to fill the row.
    pub const CARD_MIN_W: Rems = rems(16.);
    /// Title and detail line of a clip card, with their padding.
    pub const CARD_TEXT_H: Rems = rems(4.25);
    /// Width of the search field in the library header.
    pub const SEARCH_W: Rems = rems(18.);
    /// The search field shrinks to this before the header wraps.
    pub const SEARCH_MIN_W: Rems = rems(8.);
    /// A page, toast or new card rises from this far below its place.
    pub const ENTER_SHIFT: Pixels = px(8.);
    /// How far a wizard step slides in from the side.
    pub const STEP_SHIFT: Pixels = px(24.);
    /// Smallest pointer target (36 px).
    pub const TARGET: Rems = rems(2.5);
    /// Header, footer and transport bars.
    pub const BAR: Rems = rems(3.5);
    /// Brand mark in the header.
    pub const BRAND: Rems = rems(1.75);
    /// Status dot.
    pub const DOT: Rems = rems(0.625);
    /// Scrub bar track and playhead.
    pub const TRACK: Rems = rems(0.3125);
    pub const PLAYHEAD_W: Rems = rems(0.25);
    /// The playhead line on the thumbnail strip. Thinner than the scrub
    /// bar playhead, so it does not cover the frames.
    pub const STRIP_PLAYHEAD_W: Pixels = px(2.);
    pub const SCRUB: Rems = rems(2.5);
    pub const TICK_MAJOR: Rems = rems(0.75);
    pub const TICK_MINOR: Rems = rems(0.375);
    /// Width of the timecode readout, so the scrub bar does not move.
    pub const READOUT_W: Rems = rems(16.);
    /// Empty-state text column.
    pub const MESSAGE_W: Rems = rems(28.);
    /// The close dialog: its buttons fit the longest translated choice
    /// (Italian, 52 characters), as button labels do not wrap.
    pub const DIALOG_W: Rems = rems(32.);
    /// Corner radius of small marks: badges, swatches, a segment in its track.
    pub const RADIUS_SM: Pixels = px(5.);
    /// Corner radius of controls.
    pub const RADIUS: Pixels = px(8.);
    /// Corner radius of cards, panels and popups.
    pub const RADIUS_LG: Pixels = px(14.);
    /// Focus ring width.
    pub const FOCUS: Pixels = px(2.);
    /// Smallest window.
    pub const WINDOW_MIN_W: Pixels = px(1040.);
    pub const WINDOW_MIN_H: Pixels = px(680.);
    /// Default window: a 16:9 preview beside the 300 px inspector.
    pub const WINDOW_W: Pixels = px(1400.);
    pub const WINDOW_H: Pixels = px(805.);
    /// Thumbnail file size in pixels: 16:9, sharp on a card of up to 21 rem
    /// at 1x.
    pub const THUMB_PX: (u32, u32) = nyxov_core::clips::THUMB_PX;
    /// Body of the Trim tab of the editor deck.
    pub const DECK_BODY: Rems = rems(10.5);
    /// Time ruler above the timeline strip.
    pub const RULER: Rems = rems(1.5);
    /// The row of the censor boxes between the ruler and the strip.
    pub const CENSOR_LANE: Rems = rems(1.);
    /// Timeline: the small pictures and the waveform under them.
    pub const STRIP: Rems = rems(5.25);
    pub const WAVE: Rems = rems(1.75);
    /// The most that the waveform takes of spare height.
    pub const WAVE_MAX: Rems = rems(4.);
    /// Width of a trim handle.
    pub const HANDLE_W: Rems = rems(1.);
    /// Grip line inside a trim handle.
    pub const GRIP_H: Rems = rems(1.5);
    /// Edges of every kept part of the trim.
    pub const RANGE_EDGE: Pixels = px(3.);
    /// Pointer distance that grabs a trim handle.
    pub const HANDLE_HIT: Pixels = px(18.);
    /// Frames made for the timeline strip and their file size in pixels.
    pub const STRIP_COUNT: usize = 24;
    pub const STRIP_PX: (u32, u32) = (240, 135);
    /// Height of the audio tab: a mixer of vertical track strips.
    pub const MIXER_H: Rems = rems(16.);
    /// Least width of one mixer strip.
    pub const STRIP_W: Rems = rems(7.5);
    /// Volume slider and its readout.
    pub const SLIDER_W: Rems = rems(16.);
    pub const PERCENT_W: Rems = rems(4.5);
    /// Width of one deck tab. The tabs have one width, so the sliding
    /// underline only moves and does not change its width.
    pub const TAB_W: Rems = rems(9.);
    /// Width of one segment of a segmented control (the format switch).
    pub const SEGMENT_W: Rems = rems(3.75);
    /// Height of a segmented control.
    pub const SEGMENT_H: Rems = rems(2.25);
    /// One segment when the control wraps: `SEGMENT_H` without its padding.
    pub const SEGMENT_INNER_H: Rems = rems(1.875);
    /// A switch: its track, the knob and the gap around the knob.
    pub const SWITCH_W: Pixels = px(36.);
    pub const SWITCH_KNOB: Pixels = px(16.);
    pub const SWITCH_GAP: Pixels = px(2.);
    /// Height of the underline of the selected deck tab.
    pub const TAB_LINE: Pixels = px(2.);
    /// The mark of a starred clip on its thumbnail.
    pub const STAR: Rems = rems(1.5);
    /// The website icon of an upload host.
    pub const HOST_ICON: Rems = rems(1.25);
    /// The `#RRGGBB` field of the accent.
    pub const HEX_W: Rems = rems(6.5);
    /// The quick share menu of a clip.
    pub const QUICK_W: Rems = rems(17.);
    /// Icon in an icon button.
    pub const ICON: Rems = rems(1.25);
    /// Save progress bar.
    pub const PROGRESS_W: Rems = rems(7.5);
    pub const PROGRESS_H: Rems = rems(0.3125);
    /// The tile of the icon in the title of a settings card.
    pub const CARD_ICON: Rems = rems(2.);
    /// The name column of the self-check and of the system report.
    pub const CHECK_NAME_W: Rems = rems(6.);
    pub const FACT_NAME_W: Rems = rems(11.);
    /// The filter panel of the library; it scrolls above its height.
    pub const FILTER_W: Rems = rems(26.);
    pub const FILTER_H: Rems = rems(28.);
    /// Height of a filter pill, and the room for the value in a chip.
    pub const CHIP_H: Rems = rems(1.625);
    pub const CHIP_VALUE_W: Rems = rems(12.);
    /// Width of the sort menu.
    pub const SORT_W: Rems = rems(12.);
    /// Popover width.
    pub const POPOVER_W: Rems = rems(23.);
    /// The list of running apps scrolls above this height.
    pub const PICKER_H: Rems = rems(22.);
    /// Number field of the custom Shrink size.
    pub const NUMBER_W: Rems = rems(5.);
    /// A key=value list of the debug options.
    pub const DEBUG_TEXT_W: Rems = rems(14.);
    /// Width of the wizard card.
    pub const SETUP_W: Rems = rems(52.);
    /// Least height of the wizard card body, so Back and Next move little
    /// between steps. A longer page makes the card taller.
    pub const SETUP_BODY_H: Rems = rems(32.);
    /// The icons of an audio preset: up to three.
    pub const PRESET_ICONS_W: Rems = rems(4.25);
    /// Category list of the settings page.
    pub const SETTINGS_NAV: Rems = rems(14.);
    /// Widest settings content column.
    pub const SETTINGS_W: Rems = rems(56.);
    /// The same with two columns of cards, and the least width for them.
    pub const SETTINGS_WIDE_W: Rems = rems(104.);
    pub const SETTINGS_TWO_W: Rems = rems(54.);
    /// Width of the floating unsaved-changes bar of Settings.
    pub const DIRTY_BAR_W: Rems = rems(34.);
    /// Least width of the label of a settings row. A wider control wraps
    /// under the label.
    pub const LABEL_MIN_W: Rems = rems(10.);
    /// Text field of a settings row (folder, host, app name).
    pub const FIELD_W: Rems = rems(24.);
    /// A segment with a longer label (durations, quality).
    pub const SEGMENT_WIDE_W: Rems = rems(6.75);
    /// A segment of the replay length and frame rate controls ("Custom").
    pub const SEGMENT_MID_W: Rems = rems(5.5);
    /// A segment of the buffer storage control ("RAM (recommended)" is
    /// long in every language).
    pub const SEGMENT_XWIDE_W: Rems = rems(7.5);
    /// A segment of the capture mode control ("Specific apps").
    pub const PROVIDER_W: Rems = rems(8.);
    /// A theme segment of Appearance.
    pub const THEME_W: Rems = rems(7.);
    /// Largest decoded picture. The decoder scales to the picture size on
    /// screen and never above this.
    pub const PICTURE_MAX_PX: (u32, u32) = (3840, 2160);
}

/// Opacity of the layer that dims the timeline outside the trim range.
pub const DIM_OUTSIDE: f32 = 0.72;
/// Opacity of a trim handle under the pointer.
pub const HANDLE_HOVER: f32 = 0.8;
/// A success toast hides after this time. An error stays until closed.
pub const SNACK_HIDE: Duration = Duration::from_secs(3);
/// A toast with Undo stays longer.
pub const UNDO_HIDE: Duration = Duration::from_secs(8);

/// In full screen the player controls hide after this time without pointer
/// movement.
pub const CONTROLS_HIDE: Duration = Duration::from_millis(2500);

/// Motion roles. Each state change uses one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    /// Hover and press feedback. A spring, so a hover that ends half way
    /// turns back from where it is.
    Press,
    /// A deleted card collapses.
    Panel,
    /// A page, toast or new card enters: it fades in and rises
    /// `size::ENTER_SHIFT`. With reduced motion only the fade stays.
    Enter,
    /// A late image (thumbnail, first video frame) appears. The full screen
    /// controls fade in and out with it.
    Reveal,
    /// Looping indicator (spinner, REC pulse).
    Pulse,
    /// A selection mark moves to the new choice: the deck tab underline
    /// and the thumb of a segmented control. A spring.
    Slide,
    /// The star of a clip the user just starred grows and settles back;
    /// unstarring dips it.
    Pop,
}

impl Motion {
    fn base(self) -> Duration {
        match self {
            Self::Press => Duration::from_millis(90),
            Self::Panel => Duration::from_millis(180),
            Self::Enter => Duration::from_millis(200),
            Self::Reveal => Duration::from_millis(140),
            Self::Pulse => Duration::from_millis(1600),
            Self::Slide => Duration::from_millis(220),
            Self::Pop => Duration::from_millis(300),
        }
    }

    /// Duration of the role. Reduced motion gives zero for movement roles.
    /// A reveal and an enter stay short fades, because a fade does not move
    /// content.
    pub fn duration(self, reduce: bool) -> Duration {
        match (self, reduce) {
            (Self::Panel | Self::Press | Self::Pulse | Self::Slide | Self::Pop, true) => {
                Duration::ZERO
            }
            _ => self.base(),
        }
    }

    /// How far an element of this role starts below its place. Zero with
    /// reduced motion and for roles that only fade.
    pub fn shift(self, reduce: bool) -> Pixels {
        match (self, reduce) {
            (Self::Enter, false) => size::ENTER_SHIFT,
            _ => px(0.),
        }
    }

    /// The spring of the Press role, for a hover value from 0 to 1. It has
    /// no overshoot. GPUI settles a spring at once with reduced motion.
    pub fn press_spring() -> Spring {
        Spring::new(Self::Press.base())
            .with_damping(PRESS_DAMPING)
            .with_epsilon(SLIDE_EPSILON)
    }

    /// The spring of the Slide role, for a value from 0 to 1. GPUI settles
    /// a spring at once with reduced motion.
    pub fn slide_spring() -> Spring {
        Spring::new(Self::Slide.base())
            .with_damping(SLIDE_DAMPING)
            .with_epsilon(SLIDE_EPSILON)
    }

    /// Ease-out cubic for enter and move roles.
    pub fn ease(t: f32) -> f32 {
        1.0 - (1.0 - t).powi(3)
    }
}

/// Damping ratio of the Slide spring. Below 1, so the mark overshoots a
/// little and settles.
const SLIDE_DAMPING: f32 = 0.8;
/// Damping ratio of the Press spring: critical, so a card never bounces.
const PRESS_DAMPING: f32 = 1.0;
/// The Slide spring stops when it is this near to its target (a fraction
/// of the control width).
const SLIDE_EPSILON: f32 = 0.001;

/// Time after which an action shows progress.
pub const PROGRESS_DELAY: Duration = Duration::from_millis(300);
/// Redraw interval while a Save or Shrink runs.
pub const PROGRESS_TICK: Duration = Duration::from_millis(100);
/// Daemon status poll interval.
pub const STATUS_POLL: Duration = Duration::from_millis(1000);
/// How long the UI waits for a started daemon before it reports an error.
pub const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(6);

/// The active look: theme, accent and interface size. A GPUI global.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub theme: ThemeName,
    pub scale: UiScale,
    /// Tint the monochrome app icons (the `R` mark) with the accent.
    pub tint_icons: bool,
    /// The user picked no accent of their own.
    default_accent: bool,
    pub palette: Palette,
}

impl Global for Look {}

impl Look {
    /// `accent` is `0xRRGGBB`; see `parse_hex`.
    pub fn new(theme: ThemeName, scale: UiScale, accent: u32, tint_icons: bool) -> Self {
        Self {
            theme,
            scale,
            tint_icons,
            default_accent: accent == DEFAULT_ACCENT,
            palette: theme.palette().with_accent(accent),
        }
    }

    pub fn global(cx: &App) -> &Look {
        cx.global::<Look>()
    }

    pub fn c(&self, value: fn(&Palette) -> u32) -> Hsla {
        color(value(&self.palette))
    }

    /// The accent fill.
    pub fn accent(&self) -> Hsla {
        self.c(|p| p.signal)
    }

    /// Text and icons on the accent fill.
    pub fn on_accent(&self) -> Hsla {
        self.c(|p| p.on_signal)
    }

    /// The colour of the monochrome logo: red, or the accent that the user
    /// picked while icon tint is on.
    pub fn logo(&self) -> Hsla {
        if self.tint_icons && !self.default_accent {
            self.accent()
        } else {
            color(RED)
        }
    }

    /// The red of a full recording.
    pub fn rec(&self) -> Hsla {
        color(RED)
    }

    /// Text and icons on [`Look::rec`].
    pub fn on_rec(&self) -> Hsla {
        color(on_accent(RED))
    }

    /// `base` with the colour of `over` mixed in by `amount` (0 to 1).
    pub fn mix(base: Hsla, over: Hsla, amount: f32) -> Hsla {
        base.blend(over.opacity(amount))
    }

    /// Install the look: the global, and the projection into the gpui-kit
    /// theme, so its components (buttons, menus, tooltips) match.
    pub fn apply(self, window: Option<&mut Window>, cx: &mut App) {
        cx.set_global(self);
        let mode = if self.theme.is_dark() {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, window, cx);
        let p = self.palette;
        let accent_hover = color(p.accent_hover());
        Theme::update(cx, |t| {
            let c = &mut t.colors;
            c.background = color(p.canvas);
            c.foreground = color(p.text);
            c.border = color(p.border);
            c.input = color(p.border);
            // Not the accent: a bright one vanishes on Light.
            c.ring = color(p.focus);
            c.muted = color(p.hover);
            c.muted_foreground = color(p.text_muted);
            c.accent = color(p.hover);
            c.accent_foreground = color(p.text);
            c.popover = color(p.panel);
            c.popover_foreground = color(p.text);
            c.sidebar = color(p.panel);
            c.sidebar_foreground = color(p.text);
            c.sidebar_border = color(p.border);
            c.sidebar_accent = color(p.hover);
            c.sidebar_accent_foreground = color(p.text);
            c.sidebar_primary = color(p.signal);
            c.sidebar_primary_foreground = color(p.on_signal);
            // Primary is the solid accent fill.
            c.primary = color(p.signal);
            c.primary_hover = accent_hover;
            c.primary_active = accent_hover;
            c.primary_foreground = color(p.on_signal);
            // Buttons read their own fields, not `primary`.
            c.button_primary = color(p.signal);
            c.button_primary_hover = accent_hover;
            c.button_primary_active = accent_hover;
            c.button_primary_foreground = color(p.on_signal);
            c.secondary = color(p.panel);
            c.secondary_hover = color(p.hover);
            c.secondary_active = color(p.pressed);
            c.secondary_foreground = color(p.text);
            c.list = color(p.panel);
            c.list_hover = color(p.hover);
            c.list_active = color(p.selected);
            c.list_active_border = color(p.selected);
            c.danger = color(p.danger_text);
            c.success = color(p.recommended);
            c.skeleton = color(p.hover);
            c.scrollbar = color(p.panel).opacity(0.0);
            c.scrollbar_thumb = color(p.tick);
            c.scrollbar_thumb_hover = color(p.text_muted);
            c.selection = color(p.signal).opacity(0.3);
            c.caret = color(p.text);
            c.slider_bar = color(p.signal);
            c.slider_thumb = color(p.signal);
            c.switch = color(p.tick);
            c.progress_bar = color(p.signal);
            c.link = color(p.signal_text);
            c.link_hover = color(p.signal_text);
            c.link_active = color(p.signal_text);
            c.title_bar = color(p.panel);
            c.title_bar_border = color(p.border);
            c.window_border = color(p.border);
            c.overlay = color(0x000000).opacity(0.6);
            t.font_family = crate::fonts::FAMILY.into();
            t.mono_font_family = crate::fonts::FAMILY.into();
            t.font_size = self.scale.rem();
            t.radius = size::RADIUS;
            t.radius_lg = size::RADIUS_LG;
            t.window_radius = px(0.);
            t.shadow = false;
        });
    }
}

/// WCAG 2 relative luminance of an sRGB value.
pub fn luminance(value: u32) -> f64 {
    let channel = |shift: u32| {
        let c = f64::from((value >> shift) & 0xFF) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// WCAG 2 contrast ratio of two sRGB values.
pub fn contrast(a: u32, b: u32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Player controls.
pub mod player {
    use super::{Rems, rems};
    /// Width of the volume slider in the transport bar.
    pub const VOLUME_W: Rems = rems(6.);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_accent_shows_on_every_theme() {
        for theme in ThemeName::ALL {
            for hex in ACCENTS {
                let p = theme.palette().with_accent(parse_hex(hex).unwrap());
                assert!(contrast(p.signal, p.panel) > 1.3, "{hex} on {theme:?}");
                assert_ne!(p.selected, p.panel, "{hex} on {theme:?}");
            }
        }
    }

    #[test]
    fn text_contrast_is_at_least_4_5_in_every_theme() {
        for theme in ThemeName::ALL {
            let p = theme.palette();
            for (bg_name, bg) in [
                ("canvas", p.canvas),
                ("panel", p.panel),
                ("hover", p.hover),
                ("lift", p.lift),
                ("selected", p.selected),
            ] {
                for (fg_name, fg) in [
                    ("text", p.text),
                    ("text_muted", p.text_muted),
                    ("signal_text", p.signal_text),
                    ("danger_text", p.danger_text),
                ] {
                    let ratio = contrast(fg, bg);
                    assert!(
                        ratio >= 4.5,
                        "{theme:?}: {fg_name} on {bg_name} is {ratio:.2}:1"
                    );
                }
            }
            // Text on the Recommended button, at rest and under the pointer.
            assert!(contrast(p.recommended_text, p.recommended) >= 4.5);
            assert!(contrast(p.recommended_text, p.recommended_hover) >= 4.5);
            // Text on the video stage (the stage overlay and messages).
            assert!(contrast(p.on_stage, p.stage) >= 4.5);
        }
    }

    #[test]
    fn signal_and_focus_are_visible_on_panels() {
        // 3:1 is the WCAG minimum for non-text marks.
        for theme in ThemeName::ALL {
            let p = theme.palette();
            assert!(contrast(p.signal, p.panel) >= 3.0, "{theme:?} signal");
            assert!(contrast(p.focus, p.panel) >= 3.0, "{theme:?} focus");
            assert!(contrast(p.signal, p.stage) >= 3.0, "{theme:?} handle");
            assert!(contrast(p.signal, p.canvas) >= 3.0, "{theme:?} playhead");
            let edge = contrast(p.signal_text, p.selected);
            assert!(edge >= 3.0, "{theme:?} selected edge");
        }
    }

    /// The colours the kit and the capture pills draw with, for each theme
    /// and accent of Settings.
    #[gpui_kit::test]
    fn focus_ring_and_warning_are_visible_with_every_accent(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        for theme in ThemeName::ALL {
            for accent in ACCENTS {
                let look = Look::new(theme, UiScale::default(), parse_hex(accent).unwrap(), true);
                let ring: Rgba = cx.update(|cx| {
                    look.apply(None, cx);
                    Theme::global(cx).ring.into()
                });
                let ring = u32::from(ring) >> 8;
                let p = look.palette;
                for bg in [p.canvas, p.panel, p.hover, p.lift, p.selected] {
                    for (name, color) in [("kit ring", ring), ("focus", p.focus)] {
                        let ratio = contrast(color, bg);
                        assert!(ratio >= 3.0, "{theme:?} {accent}: {name} is {ratio:.2}:1");
                    }
                }
                // The capture pills sit on the canvas. A paused one is muted.
                for (name, color) in [("warning", p.warning), ("paused", p.text_muted)] {
                    for bg in [p.canvas, p.panel, p.hover] {
                        let ratio = contrast(color, bg);
                        assert!(ratio >= 4.5, "{theme:?} {accent}: {name} is {ratio:.2}:1");
                    }
                }
            }
        }
    }

    #[test]
    fn spec_surfaces_are_exact() {
        let oled = ThemeName::Oled.palette();
        assert_eq!(
            (oled.canvas, oled.panel, oled.hover, oled.border),
            (0x000000, 0x101013, 0x1F1F25, 0x4A4A54)
        );
        assert_eq!(oled.signal, DEFAULT_ACCENT);
        assert_eq!(ThemeName::default(), ThemeName::Oled);
    }

    #[test]
    fn old_theme_names_still_load() {
        #[derive(Deserialize)]
        struct T {
            theme: ThemeName,
        }
        for (text, want) in [
            ("oled-pitch", ThemeName::Oled),
            ("oled_pitch", ThemeName::Oled),
            ("OledPitch", ThemeName::Oled),
            ("studio-charcoal", ThemeName::Dark),
            ("StudioCharcoal", ThemeName::Dark),
            ("daylight_paper", ThemeName::Light),
            ("light", ThemeName::Light),
        ] {
            let t: T = toml::from_str(&format!("theme = \"{text}\"")).unwrap();
            assert_eq!(t.theme, want, "{text}");
        }
    }

    #[test]
    fn accent_text_stays_readable() {
        for accent in ACCENTS {
            let p = ThemeName::Oled
                .palette()
                .with_accent(parse_hex(accent).unwrap());
            for fill in [p.signal, p.accent_hover()] {
                let ratio = contrast(p.on_signal, fill);
                assert!(ratio >= 4.5, "{accent}: {ratio:.2}:1 on {fill:06x}");
            }
        }
        // A deep custom accent takes white.
        assert_eq!(on_accent(0x1E3A8A), WHITE);
        // Pure White on Light falls back toward the text colour.
        for accent in [0xFFFFFF, 0xF59E0B, 0x8B5CF6, DEFAULT_ACCENT] {
            for theme in ThemeName::ALL {
                let p = theme.palette().with_accent(accent);
                assert!(
                    contrast(p.signal_text, p.panel) >= 4.5,
                    "{theme:?} {accent:06x}"
                );
            }
        }
        assert_eq!(parse_hex("#e53935"), Some(0xE53935));
        assert_eq!(parse_hex("E53935"), Some(0xE53935));
        assert_eq!(parse_hex("#E5393"), None);
    }

    #[test]
    fn reduced_motion_stops_movement() {
        assert_eq!(Motion::Panel.duration(true), Duration::ZERO);
        assert!(Motion::Reveal.duration(true) > Duration::ZERO);
        // A page enter keeps its fade and loses its rise.
        assert!(Motion::Enter.duration(true) > Duration::ZERO);
        assert_eq!(Motion::Enter.shift(true), px(0.));
        assert_eq!(Motion::Enter.shift(false), size::ENTER_SHIFT);
        assert_eq!(Motion::Press.duration(true), Duration::ZERO);
        assert!(Motion::Panel.duration(false) > Duration::ZERO);
        assert_eq!(Motion::Slide.duration(true), Duration::ZERO);
    }
}
