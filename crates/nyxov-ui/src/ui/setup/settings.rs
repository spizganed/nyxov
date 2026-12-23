//! The settings page (spec section 5): a sidebar of seven tabs, a header
//! with Reset category, the cards of the tab and, on the daemon
//! tabs, the bar of unsaved `config.toml` changes. App & Appearance writes
//! `ui.toml` at once; System & About holds actions.

mod about;
mod app;
mod audio;
mod diagnostics;
mod recording;

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    Role, SharedString, StatefulInteractiveElement, Styled, Window, div,
};
use nyxov_core::ipc::{DirectCapture, PortalReason};
use nyxov_core::profile::Vendor;
use nyxov_core::{AudioPreset, BufferStorage, CaptureMode, Config};

use super::{Confirm, Diagnostics, HotkeyField, KeyTarget, Num, Setup, SetupEvent, Sources};
use crate::assets::{BRAND_GITHUB, BRAND_KOFI, Lucide, TRASH, VOLUME_ON};
use crate::i18n::{Language, t, tf};
use crate::prefs::{CloseAction, Prefs};
use crate::setup::{self, BUFFER_CHOICES, Category, FPS_CHOICES, Quality};
use crate::tokens::{self, ACCENTS, Look, ThemeName, UiScale, size, space, text};
use crate::ui::stage::reveal;
use crate::ui::widgets::{
    Eased, Segment, command_box, control, dialog_first, error_line, keycap, modal, note, segmented,
    setting_block, setting_row, setting_row_open, switch,
};
use crate::ui::{FAQ, FAQ_ENCODER, SHORTCUTS, SITE};
use crate::update::{self, UpdateMode, UpdateState};

const SOURCE: &str = "https://github.com/spizganed/nyxov";
const LATEST: &str = "https://github.com/spizganed/nyxov/releases/latest";
const KOFI: &str = "https://ko-fi.com/spizganed";

/// How many characters of the release notes the page shows.
const NOTES_MAX: usize = 600;

/// Generations with an AV1 encoder.
const AV1_GENERATIONS: [&str; 3] = ["ada", "rdna3", "rdna4"];

fn seconds_label(s: u32) -> String {
    if s >= 60 && s.is_multiple_of(60) {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// Strip a surrounding markdown code fence (e.g. ```` ```text\n...\n``` ````)
/// for display inside the UI box while preserving the fenced text for clipboard
/// copy.
fn strip_markdown_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let Some((_, body)) = rest.split_once('\n') else {
        return trimmed;
    };
    let Some(inner) = body.strip_suffix("```") else {
        return trimmed;
    };
    inner.trim_end_matches(['\r', '\n'])
}

/// A settings card: a panel with its icon and title inside, then the rows.
fn card(
    id: &'static str,
    icon: impl Into<Icon>,
    title: &'static str,
    rows: Vec<AnyElement>,
    look: &Look,
) -> AnyElement {
    card_with_sign(id, icon, title, None, rows, look)
}

/// A card with a warning sign at the right of its title.
fn card_with_sign(
    id: &'static str,
    icon: impl Into<Icon>,
    title: &'static str,
    sign: Option<AnyElement>,
    rows: Vec<AnyElement>,
    look: &Look,
) -> AnyElement {
    v_flex()
        .id(id)
        .w_full()
        .gap(space::SM)
        .p(space::LG)
        .bg(look.c(|p| p.panel))
        .border_1()
        .border_color(look.c(|p| p.border))
        .rounded(size::RADIUS_LG)
        .child(
            h_flex()
                .gap(space::SM)
                .pb(space::XS)
                .child(
                    h_flex()
                        .size(size::CARD_ICON)
                        .flex_shrink_0()
                        .justify_center()
                        .rounded(size::RADIUS)
                        .bg(look.accent().opacity(0.14))
                        .child(icon.into().text_color(look.accent())),
                )
                .child(
                    div()
                        .text_size(text::TITLE)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(look.c(|p| p.text))
                        .child(title),
                )
                .children(sign.map(|sign| div().ml_auto().child(sign))),
        )
        .children(rows.into_iter().flat_map(|row| {
            let line = div()
                .w_full()
                .h(size::HAIRLINE)
                .bg(look.c(|p| p.border).opacity(0.45));
            [line.into_any_element(), row]
        }))
        .test_support()
        .into_any_element()
}

impl Setup {
    // Capture & Video.

    /// A small "More" link to a section of the FAQ.
    pub(super) fn more_link(
        &self,
        id: &'static str,
        url: &'static str,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .icon(Icon::new(Lucide::CircleQuestionMark))
            .label(t("More"))
            .text_color(Look::global(cx).c(|p| p.text_muted))
            .tooltip(url)
            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(url)))
    }

    // Audio.

    // App & Appearance. These write `ui.toml` at once.

    // System & About.

    /// The destructive confirm (mockup 05 pattern): Reset all settings, or
    /// Remove Nyxov from this PC.
    fn confirm_dialog(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let confirm = self.confirm.clone()?;
        let ready = confirm != Confirm::AutoDelete || matches!(self.cleanup, Some(Ok(_)));
        let (title, body, yes) = match &confirm {
            Confirm::AutoDelete => (
                t("Delete old clips"),
                self.auto_delete_preview(look),
                t("Turn on"),
            ),
            Confirm::ResetAll => (
                t("Reset all settings?"),
                t("Every setting goes back to its default and the recorder restarts. Your clips and the clip folder stay.").into_any_element(),
                t("Reset all"),
            ),
            Confirm::Uninstall(image) => {
                let config = nyxov_core::config::config_path();
                let config_dir = config.parent().unwrap_or(&config).display().to_string();
                (
                    t("Remove Nyxov from this PC?"),
                    tf(
                        "Nyxov quits and deletes {0}. Your clips stay in {1}. \
                         Your settings stay in {2}.",
                        &[
                            &image.display(),
                            &self.draft.resolved_save_dir().display(),
                            &config_dir,
                        ],
                    )
                    .into_any_element(),
                    t("Remove Nyxov"),
                )
            }
        };
        let footer = h_flex()
            .child(
                Button::new("confirm-cancel")
                    .track_focus(&dialog_first("confirm-dialog", cx))
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm = None;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("confirm-yes")
                    .danger()
                    .label(yes)
                    .disabled(!ready)
                    .on_click(cx.listener(move |this, _, _, cx| match confirm.clone() {
                        Confirm::ResetAll => this.reset_all(cx),
                        Confirm::AutoDelete => {
                            this.confirm = None;
                            this.edit(cx, |c| c.auto_delete = true);
                        }
                        #[cfg(not(target_os = "windows"))]
                        Confirm::Uninstall(image) => this.uninstall(image, cx),
                        #[cfg(target_os = "windows")]
                        Confirm::Uninstall(_) => {}
                    })),
            );
        Some(modal(
            "confirm-dialog",
            Some(Icon::new(IconName::TriangleAlert)),
            title,
            size::DIALOG_W,
            div()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
                .child(body),
            Some(footer),
            cx.listener(|this, _, _, cx| {
                this.confirm = None;
                cx.notify();
            }),
            look,
            cx,
        ))
    }

    // The page.

    /// Which cards of `category` go to the right when there are two columns.
    fn right_cards(category: Category) -> &'static [usize] {
        match category {
            Category::Audio => &[1, 2],
            Category::Capture => &[1, 3],
            _ => &[1],
        }
    }

    /// The cards of `category`, top to bottom.
    fn sections(
        &self,
        category: Category,
        wide: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        match category {
            Category::Capture => vec![
                card(
                    "source-card",
                    Lucide::Monitor,
                    t("Capture Source"),
                    self.capture_rows(look, cx),
                    look,
                ),
                card(
                    "replay-card",
                    Lucide::Rewind,
                    t("Replay & Quality"),
                    self.recording_rows(look, cx),
                    look,
                ),
                card(
                    "gpu-card",
                    Lucide::Cpu,
                    t("Graphics Card (GPU)"),
                    self.gpu_rows(look, cx),
                    look,
                ),
                card(
                    "advanced-card",
                    Lucide::SlidersHorizontal,
                    t("Advanced video settings"),
                    self.recording_advanced(look, cx),
                    look,
                ),
            ],
            Category::Audio => vec![
                card(
                    "tracks-card",
                    Lucide::AudioLines,
                    t("Audio Tracks"),
                    vec![self.audio_preset_row(look, cx), self.split_row(look, cx)],
                    look,
                ),
                card(
                    "input-card",
                    Lucide::Mic,
                    t("Microphone"),
                    vec![
                        self.record_mic_row(look, cx),
                        self.mic_noise_suppression_row(look, cx),
                        self.mic_row(look, cx),
                    ],
                    look,
                ),
                card(
                    "apps-card",
                    Lucide::Headset,
                    t("Apps"),
                    vec![self.playing_now(look, cx), self.exclude_apps_row(look, cx)],
                    look,
                ),
            ],
            Category::Clips => {
                let mut cards = vec![card(
                    "clips-card",
                    Lucide::HardDrive,
                    t("Clips & Storage"),
                    self.clips_rows(look, cx),
                    look,
                )];
                if self.can_auto_delete() {
                    let rows = self.auto_delete_rows(look, cx).into();
                    let icon = Icon::empty().path(TRASH);
                    cards.push(card(
                        "cleanup-card",
                        icon,
                        t("Delete old clips"),
                        rows,
                        look,
                    ));
                }
                cards
            }
            Category::Hotkeys => vec![
                card(
                    "hotkeys-card",
                    Lucide::Keyboard,
                    t("Global Shortcuts"),
                    self.global_keys(look, cx),
                    look,
                ),
                card(
                    "app-keys-card",
                    Lucide::Command,
                    t("In-App Shortcuts"),
                    self.app_keys(if wide { 1 } else { 2 }, look, cx),
                    look,
                ),
            ],
            Category::Notify => vec![
                card(
                    "notify-card",
                    Lucide::BellRing,
                    t("Notifications"),
                    {
                        let mut rows = self.notify_rows(look, cx);
                        rows.extend(self.overlay_rows(look, cx));
                        rows
                    },
                    look,
                ),
                card(
                    "sounds-card",
                    Icon::empty().path(VOLUME_ON),
                    t("Sound Cues"),
                    vec![self.sound_row(look, cx), self.key_cue_row(look, cx)],
                    look,
                ),
            ],
            Category::App => vec![
                card(
                    "look-card",
                    Lucide::Palette,
                    t("Theme & Accent"),
                    self.app_rows(look, cx),
                    look,
                ),
                card(
                    "startup-card",
                    Lucide::Power,
                    t("Startup & Window"),
                    self.startup_rows(look, cx),
                    look,
                ),
            ],
            Category::Troubleshooting => vec![
                card(
                    "selfcheck-card",
                    Lucide::HeartPulse,
                    t("Self-check"),
                    self.selfcheck_rows(look, cx),
                    look,
                ),
                card(
                    "diagnostics-card",
                    Lucide::ClipboardList,
                    t("System report"),
                    self.diagnostics_rows(look, cx),
                    look,
                ),
                card_with_sign(
                    "debug-card",
                    Lucide::Bug,
                    t("Debug options"),
                    self.notice_el(
                        "debug-troubleshooting",
                        t("For bug reports. Can make recording slower or fail."),
                        look,
                        cx,
                    ),
                    self.debug_rows(look, cx),
                    look,
                ),
            ],
            Category::System => {
                let mut cards = vec![
                    card(
                        "about-card",
                        Lucide::Info,
                        t("About Nyxov"),
                        self.about_rows(look, cx),
                        look,
                    ),
                    card(
                        "maintenance-card",
                        Lucide::Wrench,
                        t("Maintenance"),
                        self.maintenance_rows(look, cx),
                        look,
                    ),
                ];
                // Flatpak updates the app: no update check there.
                if self.opts.install != update::InstallKind::Flatpak {
                    let rows = vec![self.update_status(look, cx), self.update_mode_row(look, cx)];
                    cards.insert(
                        1,
                        card("updates-card", Lucide::RefreshCw, t("Updates"), rows, look),
                    );
                }
                cards
            }
        }
    }

    fn nav_icon(category: Category) -> Icon {
        match category {
            Category::Capture => Icon::new(Lucide::Video),
            Category::Audio => Icon::empty().path(VOLUME_ON),
            Category::Clips => Icon::new(Lucide::HardDrive),
            Category::Hotkeys => Icon::new(Lucide::Keyboard),
            Category::Notify => Icon::new(Lucide::BellRing),
            Category::App => Icon::new(IconName::Palette),
            Category::Troubleshooting => Icon::new(Lucide::HeartPulse),
            Category::System => Icon::new(IconName::Info),
        }
    }

    /// True when Reset category has nothing to reset.
    fn category_is_default(&self, category: Category, look: &Look) -> bool {
        match category {
            Category::App => self.app_is_default(look),
            Category::Clips => !self.review_clips && setup::is_recommended(category, &self.draft),
            Category::Hotkeys => {
                self.shortcuts.is_empty() && setup::is_recommended(category, &self.draft)
            }
            c => setup::is_recommended(c, &self.draft),
        }
    }

    pub(super) fn render_settings(
        &mut self,
        category: Category,
        look: &Look,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // The doctor box runs on the first open of its page.
        if category == Category::Troubleshooting
            && self.opts.background
            && self.diagnostics == Diagnostics::Idle
        {
            self.run_diagnostics(cx);
        }
        let nav = v_flex()
            .id("settings-nav")
            .flex_shrink_0()
            .w(size::SETTINGS_NAV)
            .h_full()
            .py(space::SM)
            .px(space::XS)
            .gap(space::XXS)
            .bg(look.c(|p| p.panel))
            .border_r_1()
            .border_color(look.c(|p| p.border))
            .children(Category::ALL.iter().enumerate().map(|(ix, c)| {
                let selected = *c == category;
                let look = *look;
                let c = *c;
                let button = Button::new(("settings-category", ix))
                    .ghost()
                    .w_full()
                    .h(size::TARGET)
                    .selected(selected)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_mode(super::Mode::Settings(c), cx)
                    }));
                // The highlight, the text colour and the accent bar ease
                // between tabs.
                Eased::new(("settings-category-ease", ix), selected, move |t| {
                    let fg = Look::mix(look.c(|p| p.text_muted), look.c(|p| p.text), t);
                    div()
                        .relative()
                        .w_full()
                        .child(
                            button
                                .rounded(size::RADIUS)
                                .bg(Look::mix(look.c(|p| p.panel), look.c(|p| p.selected), t))
                                .text_color(fg)
                                // The Button centres its label. A child that
                                // fills the button keeps the text at the
                                // leading edge.
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .gap(space::SM)
                                        .px(space::SM)
                                        .child(Self::nav_icon(c).small().text_color(fg))
                                        .child(c.label()),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top(size::RADIUS)
                                .bottom(size::RADIUS)
                                .w(size::NAV_ACCENT)
                                .rounded_full()
                                .bg(look.accent())
                                .opacity(t),
                        )
                        .into_any_element()
                })
            }));
        let reset = (category != Category::System).then(|| {
            Button::new("reset-category")
                .ghost()
                .small()
                .icon(Icon::new(Lucide::RotateCcw))
                .label(t("Reset category"))
                .text_color(look.c(|p| p.text_muted))
                .disabled(self.category_is_default(category, look))
                .on_click(cx.listener(move |this, _, _, cx| this.reset_recommended(category, cx)))
        });
        let header = h_flex()
            .id("settings-header")
            .flex_shrink_0()
            .h(size::BAR)
            .px(space::XL)
            .gap(space::MD)
            .border_b_1()
            .border_color(look.c(|p| p.border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(text::READOUT)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(category.label()),
            )
            .children(reset);
        let rem = window.rem_size();
        let room = window.viewport_size().width - size::SETTINGS_NAV.to_pixels(rem);
        let wide = room >= size::SETTINGS_TWO_W.to_pixels(rem);
        let cards = self.sections(category, wide, look, cx);
        let page = div()
            .id(("settings-page", category as usize))
            .w_full()
            .mx_auto()
            .map(|el| {
                if !wide {
                    let column = v_flex().gap(space::LG).children(cards);
                    return el.max_w(size::SETTINGS_W).child(column);
                }
                let (mut left, mut right) = (Vec::new(), Vec::new());
                for (ix, card) in cards.into_iter().enumerate() {
                    if Self::right_cards(category).contains(&ix) {
                        right.push(card);
                    } else {
                        left.push(card);
                    }
                }
                let column = |cards| v_flex().flex_1().min_w_0().gap(space::LG).children(cards);
                el.max_w(size::SETTINGS_WIDE_W).child(
                    h_flex()
                        .items_start()
                        .gap(space::LG)
                        .child(column(left))
                        .child(column(right)),
                )
            })
            .test_support();
        let content = div()
            .id("settings-content")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(space::XXL)
            .py(space::XL)
            .child(reveal(page, ("settings-reveal", self.page_seq), cx))
            .test_support();
        h_flex()
            .id("settings")
            .relative()
            .size_full()
            .items_start()
            .bg(look.c(|p| p.canvas))
            .child(nav)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(header)
                    .child(content)
                    .children(self.save_bar(category, look, cx)),
            )
            .children(self.confirm_dialog(look, cx))
            .test_support()
    }

    /// The bar of unsaved daemon changes: only on the `config.toml` tabs,
    /// only while the draft differs from the file or a save failed.
    fn save_bar(
        &self,
        category: Category,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // An error shows on every tab: "Reset all" is on one without daemon values.
        if self.save_error.is_none() && !(category.in_config() && self.is_dirty()) {
            return None;
        }
        let (status, color): (SharedString, _) = match &self.save_error {
            Some(e) => (e.clone().into(), look.c(|p| p.danger_text)),
            None => (
                t("Unsaved recorder changes").into(),
                look.c(|p| p.text_muted),
            ),
        };
        Some(
            h_flex()
                .id("settings-footer")
                .flex_shrink_0()
                .w_full()
                .px(space::XL)
                .py(space::SM)
                .gap(space::MD)
                .bg(look.c(|p| p.panel))
                .border_t_1()
                .border_color(look.c(|p| p.border))
                .child(
                    div()
                        .id("settings-status")
                        .flex_1()
                        .min_w_0()
                        .text_size(text::BODY)
                        .text_color(color)
                        .child(status)
                        .test_support(),
                )
                .child(
                    Button::new("settings-discard")
                        .outline()
                        .label(t("Discard"))
                        .tooltip(t("Drop the unsaved changes"))
                        .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
                )
                .child(
                    Button::new("settings-save")
                        .primary()
                        .label(if self.restarts_daemon() {
                            t("Save & Restart (Ctrl+S)")
                        } else {
                            t("Save (Ctrl+S)")
                        })
                        .tooltip(t("Save settings"))
                        .on_click(cx.listener(|this, _, _, cx| this.save(false, cx))),
                )
                .test_support()
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{seconds_label, strip_markdown_fences};

    #[test]
    fn strips_surrounding_markdown_code_fences() {
        assert_eq!(
            strip_markdown_fences("```text\nNyxov: 0.1.0\nDaemon: running\n```\n"),
            "Nyxov: 0.1.0\nDaemon: running"
        );
        assert_eq!(strip_markdown_fences("```\nplain line\n```"), "plain line");
        assert_eq!(
            strip_markdown_fences("Nyxov: 0.1.0\nDaemon: stopped"),
            "Nyxov: 0.1.0\nDaemon: stopped"
        );
    }

    #[test]
    fn replay_lengths_read_short() {
        assert_eq!(seconds_label(15), "15s");
        assert_eq!(seconds_label(60), "1m");
        assert_eq!(seconds_label(90), "90s");
    }
}
