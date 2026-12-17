//! Design tokens. This is the only module that holds colours, sizes,
//! type and durations. Screens read them from here and do not use literals.
//!
//! Visual identity: "Tactile Broadcast Hardware" (spec section 3.2). Soft
//! surfaces: a card sits one step above the page with a 1 px hairline and
//! a faint shadow that grows under the pointer. No gradients, no glows.
//! Signal Vermilion marks live recording, the playhead and the selected
//! card. Emerald marks only "Recommended".

use std::time::Duration;

use gpui_kit::base::Spring;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, BoxShadow, Global, Hsla, Pixels, Rems, Rgba, Window, point, px, rems, rgb};
use serde::{Deserialize, Serialize};

/// The three built-in themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeName {
    OledPitch,
    #[default]
    StudioCharcoal,
    DaylightPaper,
}

impl ThemeName {
    pub const ALL: [Self; 3] = [Self::OledPitch, Self::StudioCharcoal, Self::DaylightPaper];

    pub fn label(self) -> &'static str {
        match self {
            Self::OledPitch => crate::i18n::t("OLED Pitch"),
            Self::StudioCharcoal => crate::i18n::t("Studio Charcoal"),
            Self::DaylightPaper => crate::i18n::t("Daylight Paper"),
        }
    }

    pub fn is_dark(self) -> bool {
        !matches!(self, Self::DaylightPaper)
    }
}

/// The two type presets (spec section 3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TypePreset {
    /// Ubuntu and Cascadia Mono.
    #[default]
    A,
    /// Inter and JetBrains Mono.
    B,
}

impl TypePreset {
    pub const ALL: [Self; 2] = [Self::A, Self::B];

    pub fn label(self) -> &'static str {
        match self {
            Self::A => "Ubuntu + Cascadia Mono",
            Self::B => "Inter + JetBrains Mono",
        }
    }

    /// Font family for interface text.
    pub fn ui_family(self) -> &'static str {
        match self {
            Self::A => "Ubuntu",
            Self::B => "Inter",
        }
    }

    /// Font family for every number: timecodes, sizes, fps, bitrate.
    pub fn mono_family(self) -> &'static str {
        match self {
            Self::A => "Cascadia Mono",
            Self::B => "JetBrains Mono",
        }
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
}

impl UiScale {
    pub const ALL: [Self; 4] = [Self::Small, Self::Default, Self::Large, Self::Larger];

    /// Percent of the default size.
    pub fn percent(self) -> u16 {
        match self {
            Self::Small => 90,
            Self::Default => 100,
            Self::Large => 115,
            Self::Larger => 130,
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
    /// Card under the pointer. In a dark theme it is the hover colour; in a
    /// light theme the card stays white and only its shadow grows.
    pub lift: u32,
    /// Row or control while it is pressed.
    pub pressed: u32,
    /// Fill of a selected item (segment, pill, nav item, row): a
    /// Vermilion tint. Its edge is `signal_text`.
    pub selected: u32,
    /// Signal Vermilion fill: the REC dot, the playhead, trim handles.
    pub signal: u32,
    /// Vermilion for text. It is darker than `signal` in a light theme to
    /// keep 4.5:1 contrast.
    pub signal_text: u32,
    /// Emerald fill, only for "Recommended".
    pub recommended: u32,
    /// The Emerald fill under the pointer or pressed.
    pub recommended_hover: u32,
    /// Text on the Emerald fill. Dark in every theme, because white on
    /// Emerald is below 3:1.
    pub recommended_text: u32,
    /// Error text.
    pub danger_text: u32,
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

const SIGNAL_VERMILION: u32 = 0xFF453A;
const EMERALD: u32 = 0x22C55E;
const EMERALD_HOVER: u32 = 0x16A34A;
const EMERALD_TEXT: u32 = 0x052E16;
const ON_STAGE: u32 = 0xF4F4F5;

impl ThemeName {
    pub fn palette(self) -> Palette {
        match self {
            Self::OledPitch => Palette {
                canvas: 0x000000,
                panel: 0x0B0B0D,
                border: 0x1E1E22,
                text: 0xF4F4F5,
                text_muted: 0x9D9DA6,
                hover: 0x141417,
                lift: 0x141417,
                pressed: 0x1A1A1E,
                selected: 0x371515,
                signal: SIGNAL_VERMILION,
                signal_text: SIGNAL_VERMILION,
                recommended: EMERALD,
                recommended_hover: EMERALD_HOVER,
                recommended_text: EMERALD_TEXT,
                danger_text: 0xFF6B61,
                focus: 0xF4F4F5,
                stage: 0x000000,
                on_stage: ON_STAGE,
                tick: 0x3A3A41,
            },
            Self::StudioCharcoal => Palette {
                canvas: 0x18191C,
                panel: 0x202225,
                border: 0x2E3136,
                text: 0xF2F3F5,
                text_muted: 0xA8ABB2,
                hover: 0x282A2E,
                lift: 0x282A2E,
                pressed: 0x2E3035,
                selected: 0x442828,
                signal: SIGNAL_VERMILION,
                signal_text: 0xFF7A70,
                recommended: EMERALD,
                recommended_hover: EMERALD_HOVER,
                recommended_text: EMERALD_TEXT,
                danger_text: 0xFF8A80,
                focus: 0xF2F3F5,
                stage: 0x000000,
                on_stage: ON_STAGE,
                tick: 0x4A4E55,
            },
            Self::DaylightPaper => Palette {
                canvas: 0xF5F5F4,
                panel: 0xFFFFFF,
                border: 0xE4E4E7,
                text: 0x18181B,
                text_muted: 0x5B5B63,
                hover: 0xF2F2F3,
                lift: 0xFFFFFF,
                pressed: 0xEAEAEC,
                selected: 0xFFECEB,
                signal: SIGNAL_VERMILION,
                signal_text: 0xC4291F,
                recommended: EMERALD,
                recommended_hover: EMERALD_HOVER,
                recommended_text: EMERALD_TEXT,
                danger_text: 0xB42318,
                focus: 0x18181B,
                stage: 0x0B0B0D,
                on_stage: ON_STAGE,
                tick: 0xC9C9CF,
            },
        }
    }
}

/// Convert a palette value to a GPUI colour.
pub fn color(value: u32) -> Hsla {
    let rgba: Rgba = rgb(value);
    rgba.into()
}

/// One rem in pixels at the default interface size (`UiScale`). Every size below is in
/// rems, so this one value scales the whole UI; only hairlines, focus rings
/// and other marks stay in pixels.
pub const REM_PX: f32 = 18.;

/// Spacing scale (3, 6, 11, 17, 23, 34, 45 px at the 18 px rem).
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
    /// Navigation rail.
    pub const RAIL: Rems = rems(5.5);
    /// One item of the rail: an icon over its label.
    pub const RAIL_ITEM_H: Rems = rems(3.75);
    /// Smallest width of a clip card. The grid fits as many columns as
    /// the window allows and stretches the cards to fill the row.
    pub const CARD_MIN_W: Rems = rems(16.);
    /// Width of the search field in the library header.
    pub const SEARCH_W: Rems = rems(18.);
    /// A card under the pointer rises by this much.
    pub const LIFT: Pixels = px(2.);
    /// A page, toast or new card rises from this far below its place.
    pub const ENTER_SHIFT: Pixels = px(8.);
    /// How far a wizard step slides in from the side.
    pub const STEP_SHIFT: Pixels = px(24.);
    /// Smallest pointer target (45 px).
    pub const TARGET: Rems = rems(2.5);
    /// Header, footer and transport bars.
    pub const BAR: Rems = rems(3.5);
    /// Brand mark in the header.
    pub const BRAND: Rems = rems(1.75);
    /// App icon on the About page.
    pub const ABOUT_ICON: Rems = rems(5.);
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
    /// Corner radius of controls.
    pub const RADIUS: Pixels = px(4.);
    /// Corner radius of popups.
    pub const RADIUS_LG: Pixels = px(6.);
    /// Focus ring width.
    pub const FOCUS: Pixels = px(2.);
    /// Smallest window.
    pub const WINDOW_MIN_W: Pixels = px(1040.);
    pub const WINDOW_MIN_H: Pixels = px(680.);
    pub const WINDOW_W: Pixels = px(1440.);
    pub const WINDOW_H: Pixels = px(880.);
    /// Thumbnail file size in pixels: 16:9, sharp on a card of up to 21 rem
    /// at 1x.
    pub const THUMB_PX: (u32, u32) = (384, 216);
    /// Body of the Trim tab of the editor deck.
    pub const DECK_BODY: Rems = rems(10.5);
    /// Time ruler above the timeline strip.
    pub const RULER: Rems = rems(1.5);
    /// Timeline thumbnail strip.
    pub const STRIP: Rems = rems(5.5);
    /// Width of a trim handle.
    pub const HANDLE_W: Rems = rems(1.);
    /// Grip line inside a trim handle.
    pub const GRIP_H: Rems = rems(1.5);
    /// Top and bottom edge of the selected range.
    pub const RANGE_EDGE: Pixels = px(2.);
    /// Pointer distance that grabs a trim handle.
    pub const HANDLE_HIT: Pixels = px(18.);
    /// Frames made for the timeline strip and their file size in pixels.
    pub const STRIP_COUNT: usize = 24;
    pub const STRIP_PX: (u32, u32) = (160, 90);
    /// Height of the audio tab: a mixer of vertical track strips.
    pub const MIXER_H: Rems = rems(16.);
    /// Least width of one mixer strip.
    pub const STRIP_W: Rems = rems(7.5);
    /// A row of a list (devices).
    pub const LANE: Rems = rems(2.5);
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
    /// Height of the underline of the selected deck tab.
    pub const TAB_LINE: Pixels = px(2.);
    /// Icon in an icon button.
    pub const ICON: Rems = rems(1.25);
    /// Save progress bar.
    pub const PROGRESS_W: Rems = rems(7.5);
    pub const PROGRESS_H: Rems = rems(0.3125);
    /// Snackbar and popover widths.
    pub const SNACK_W: Rems = rems(42.);
    pub const POPOVER_W: Rems = rems(23.);
    /// The list of running apps scrolls above this height.
    pub const PICKER_H: Rems = rems(22.);
    /// Number field of the custom Shrink size.
    pub const NUMBER_W: Rems = rems(6.25);
    /// Width of the wizard card.
    pub const SETUP_W: Rems = rems(52.);
    /// Least height of the wizard card body, so Back and Next move little
    /// between steps. A longer page makes the card taller.
    pub const SETUP_BODY_H: Rems = rems(32.);
    /// Category list of the settings page.
    pub const SETTINGS_NAV: Rems = rems(17.);
    /// Widest settings content column.
    pub const SETTINGS_W: Rems = rems(56.);
    /// The Signal Vermilion bar at the left of the selected settings
    /// category.
    pub const NAV_ACCENT: Pixels = px(3.);
    /// Width of the floating unsaved-changes bar of Settings.
    pub const DIRTY_BAR_W: Rems = rems(34.);
    /// Space under the last settings card, so the unsaved-changes bar
    /// does not cover it.
    pub const DIRTY_BAR_ROOM: Rems = rems(6.);
    /// Least width of the label of a settings row. A wider control wraps
    /// under the label.
    pub const LABEL_MIN_W: Rems = rems(12.);
    /// Text field of a settings row (folder, host, app name).
    pub const FIELD_W: Rems = rems(24.);
    /// A segment with a longer label (durations, quality).
    pub const SEGMENT_WIDE_W: Rems = rems(6.75);
    /// A segment of the clip sort control in the library header.
    pub const SORT_W: Rems = rems(5.25);
    /// A segment of the replay length and frame rate controls ("Custom").
    pub const SEGMENT_MID_W: Rems = rems(5.5);
    /// A segment of the capture mode control ("Specific apps").
    pub const PROVIDER_W: Rems = rems(8.);
    /// A theme segment of Appearance ("Studio Charcoal").
    pub const THEME_W: Rems = rems(11.);
    /// A type preset segment of Appearance ("Ubuntu + Cascadia Mono").
    pub const PRESET_W: Rems = rems(15.5);
    /// Height of the step progress marks of the wizard.
    pub const STEP_LINE: Pixels = px(2.);
    /// Largest decoded picture. The decoder scales to the picture size on
    /// screen and never above this.
    pub const PICTURE_MAX_PX: (u32, u32) = (3840, 2160);
}

/// Opacity of the layer that dims the timeline outside the trim range.
pub const DIM_OUTSIDE: f32 = 0.72;
/// Opacity of a trim handle under the pointer.
pub const HANDLE_HOVER: f32 = 0.8;
/// A success snackbar hides after this time. An error stays until closed.
pub const SNACK_HIDE: Duration = Duration::from_secs(8);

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

/// The active look: theme, type preset and interface size. A GPUI global.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub theme: ThemeName,
    pub preset: TypePreset,
    pub scale: UiScale,
    pub palette: Palette,
}

impl Global for Look {}

impl Look {
    pub fn new(theme: ThemeName, preset: TypePreset, scale: UiScale) -> Self {
        Self {
            theme,
            preset,
            scale,
            palette: theme.palette(),
        }
    }

    pub fn global(cx: &App) -> &Look {
        cx.global::<Look>()
    }

    pub fn c(&self, value: fn(&Palette) -> u32) -> Hsla {
        color(value(&self.palette))
    }

    /// The shadow of a card. `lift` is 0 at rest and 1 under the pointer.
    /// A light theme needs a fainter shadow than a dark one.
    pub fn card_shadow(&self, lift: f32) -> Vec<BoxShadow> {
        let (rest, raised) = if self.theme.is_dark() {
            (0.30, 0.55)
        } else {
            (0.06, 0.16)
        };
        let mix = |a: f32, b: f32| a + (b - a) * lift;
        vec![BoxShadow {
            color: color(0x000000).opacity(mix(rest, raised)),
            offset: point(px(0.), px(mix(1., 6.))),
            blur_radius: px(mix(3., 16.)),
            spread_radius: px(0.),
            inset: false,
        }]
    }

    /// `base` with the colour of `over` mixed in by `amount` (0 to 1).
    pub fn mix(base: Hsla, over: Hsla, amount: f32) -> Hsla {
        base.blend(over.opacity(amount))
    }

    pub fn ui_font(&self) -> &'static str {
        self.preset.ui_family()
    }

    pub fn mono_font(&self) -> &'static str {
        self.preset.mono_family()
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
        Theme::update(cx, |t| {
            let c = &mut t.colors;
            c.background = color(p.canvas);
            c.foreground = color(p.text);
            c.border = color(p.border);
            c.input = color(p.border);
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
            c.sidebar_primary = color(p.text);
            c.sidebar_primary_foreground = color(p.panel);
            // Primary is neutral and high contrast. Vermilion is kept for
            // live state and the deck.
            c.primary = color(p.text);
            c.primary_hover = color(p.text_muted);
            c.primary_active = color(p.text_muted);
            c.primary_foreground = color(p.canvas);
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
            t.font_family = self.preset.ui_family().into();
            t.mono_font_family = self.preset.mono_family().into();
            t.font_size = self.scale.rem();
            t.radius = size::RADIUS;
            t.radius_lg = size::RADIUS_LG;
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

    #[test]
    fn spec_surfaces_are_exact() {
        let oled = ThemeName::OledPitch.palette();
        assert_eq!(
            (oled.canvas, oled.panel, oled.border),
            (0x000000, 0x0B0B0D, 0x1E1E22)
        );
        let charcoal = ThemeName::StudioCharcoal.palette();
        assert_eq!(
            (charcoal.canvas, charcoal.panel, charcoal.border),
            (0x18191C, 0x202225, 0x2E3136)
        );
        let paper = ThemeName::DaylightPaper.palette();
        assert_eq!(
            (paper.canvas, paper.panel, paper.border),
            (0xF5F5F4, 0xFFFFFF, 0xE4E4E7)
        );
        assert_eq!(ThemeName::default(), ThemeName::StudioCharcoal);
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
