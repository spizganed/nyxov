//! The first-launch wizard: four cards. It fills the window on the first
//! start only (no `config.toml` yet). The language and the theme follow
//! the system, so it does not ask for them. Settings can open it again.

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt, AnyElement, App, Context, ElementId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window, div, px,
};

use super::{HotkeyField, Mode, Setup};
use crate::i18n::{t, tf};
use crate::setup::{self, Step};
use crate::tokens::{Look, Motion, size, space, text};
use crate::ui::widgets::{Eased, note, settings_card};

impl Setup {
    /// Go to the next card, or finish on the last one.
    pub fn wizard_next(&mut self, cx: &mut Context<Self>) {
        let Mode::Wizard(step) = self.mode else {
            return;
        };
        if setup::step_block(step, &self.draft).is_some() {
            return;
        }
        match step.next() {
            Some(next) => self.set_mode(Mode::Wizard(next), cx),
            None => self.save(true, cx),
        }
    }

    pub fn wizard_back(&mut self, cx: &mut Context<Self>) {
        if let Mode::Wizard(step) = self.mode
            && let Some(prev) = step.prev()
        {
            self.set_mode(Mode::Wizard(prev), cx);
        }
    }

    /// Leave the wizard with the settings it started with: the defaults on
    /// the first launch, the user's config when Settings opened it.
    pub fn wizard_skip(&mut self, cx: &mut Context<Self>) {
        self.draft = self.saved.clone();
        self.sync_inputs = true;
        self.save(true, cx);
    }

    pub(super) fn render_wizard(
        &mut self,
        step: Step,
        look: &Look,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let header = h_flex()
            .w_full()
            .max_w(size::SETUP_W)
            .gap(space::MD)
            .child(super::super::app::brand_mark(look))
            .child(
                div()
                    .flex_1()
                    .text_size(text::TITLE)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(t("Set up Revry")),
            )
            .child(
                Button::new("wizard-skip")
                    .ghost()
                    .label(t("Skip setup"))
                    .tooltip(t(
                        "Use the default settings. Change them later in Settings.",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.wizard_skip(cx))),
            );
        let progress = h_flex()
            .id("wizard-steps")
            .w_full()
            .max_w(size::SETUP_W)
            // Steps with a wrapped title stay aligned at the top line.
            .items_start()
            .gap(space::SM)
            .children(Step::ALL.into_iter().map(|s| {
                let look = *look;
                let reached = s.index() <= step.index();
                let current = s == step;
                // The line and the title colour ease as the step is reached.
                Eased::new(("wizard-step-line", s.index()), reached, move |line| {
                    Eased::new(("wizard-step-text", s.index()), current, move |cur| {
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(space::XS)
                            .child(div().h(size::STEP_LINE).w_full().bg(Look::mix(
                                look.c(|p| p.border),
                                look.c(|p| p.text),
                                line,
                            )))
                            .child(
                                h_flex()
                                    .items_start()
                                    .gap(space::XS)
                                    .text_size(text::DETAIL)
                                    .text_color(Look::mix(
                                        look.c(|p| p.text_muted),
                                        look.c(|p| p.text),
                                        cur,
                                    ))
                                    .child(
                                        div()
                                            .font_features(crate::fonts::tnum())
                                            .child(format!("{}", s.index() + 1)),
                                    )
                                    // A long title (a translation) wraps; it is never cut.
                                    .child(div().min_w_0().child(s.title())),
                            )
                            .into_any_element()
                    })
                    .into_any_element()
                })
            }));
        let card = |id: &'static str, header: Option<&'static str>, rows: Vec<AnyElement>| {
            settings_card(id, header, rows, look)
        };
        let (lead, cards): (&str, Vec<AnyElement>) = match step {
            Step::Welcome => {
                let detected = tf(
                    "Language: {0}. Theme: {1}. Change them any time in Settings.",
                    &[&self.language.resolve().native_name(), &self.look.label()],
                );
                (
                    t(
                        "Revry keeps the last moments of your screen in memory. Press the save key and they become a clip.",
                    ),
                    vec![
                        card(
                            "capture-card",
                            Some(t("Capture")),
                            self.capture_rows(true, look, cx),
                        ),
                        card(
                            "gpu-card",
                            Some(t("GPU")),
                            vec![self.gpu_summary(None, look)],
                        ),
                        note(detected, look).px(space::XS).into_any_element(),
                    ],
                )
            }
            Step::Audio => {
                let mut rows = self.audio_rows(look, cx);
                rows.push(self.record_mic_row(look, cx));
                rows.push(self.mic_row(look, cx));
                (
                    t("Each app gets its own track, so a loud call does not ruin a clip."),
                    vec![card("audio-card", None, rows)],
                )
            }
            Step::Keys => {
                let mut keys = vec![self.key_row(HotkeyField::Save, look, cx)];
                // Without a shortcut portal the key needs /dev/input:
                // say what that means for anti-cheat before it is on.
                if self.opts.session == setup::Session::Wayland && !cfg!(windows) {
                    keys.push(self.evdev_row(look, cx));
                }
                keys.push(self.sound_row(look, cx));
                (
                    t("Where clips go, and the key that saves one."),
                    vec![
                        card(
                            "clips-card",
                            Some(t("Clips")),
                            vec![self.folder_row(look, cx), self.container_row(look, cx)],
                        ),
                        card("hotkeys-card", Some(t("Hotkeys")), keys),
                    ],
                )
            }
            Step::Updates => {
                let mut rows = vec![
                    self.start_with_system_row(t("Launch on startup"), look, cx),
                    self.close_action_row(look, cx),
                ];
                rows.extend(self.update_mode_rows(look, cx));
                (
                    t("Last step: when Revry runs, and how it updates."),
                    vec![card("startup-card", None, rows)],
                )
            }
        };
        let body = v_flex()
            .id(("wizard-card", step.index()))
            .w_full()
            .gap(space::LG)
            .child(
                v_flex()
                    .gap(space::XXS)
                    .child(
                        div()
                            .text_size(text::READOUT)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(look.c(|p| p.text))
                            .child(step.title()),
                    )
                    .child(
                        div()
                            .text_size(text::BODY)
                            .text_color(look.c(|p| p.text_muted))
                            .child(lead),
                    ),
            )
            .children(cards)
            .test_support();
        let card = div()
            .id("wizard-body")
            .w_full()
            .max_w(size::SETUP_W)
            // Keeps Back and Next in place between short steps. A longer
            // step grows; the body scrolls when the window is too short.
            .min_h(size::SETUP_BODY_H)
            .child(step_in(
                body,
                ("wizard-page", self.page_seq),
                self.page_back,
                cx,
            ));
        let block = setup::step_block(step, &self.draft);
        let next_label = if step.is_last() {
            t("Finish")
        } else {
            t("Next")
        };
        let next_tip = match (block, step.is_last()) {
            (Some(reason), _) => format!("{next_label}. {reason}"),
            (None, true) => t("Save the settings and start the replay buffer").into(),
            (None, false) => tf("Next: {0}", &[&step.next().map_or("", Step::title)]),
        };
        let footer = h_flex()
            .w_full()
            .max_w(size::SETUP_W)
            .gap(space::MD)
            .child(
                Button::new("wizard-back")
                    .outline()
                    .label(t("Back"))
                    .tooltip(match step.prev() {
                        Some(prev) => tf("Back: {0}", &[&prev.title()]),
                        None => t("Back. This is the first step.").into(),
                    })
                    .disabled(step.prev().is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.wizard_back(cx))),
            )
            .child(div().flex_1())
            .when_some(self.save_error.clone(), |el, e| {
                el.child(
                    div()
                        .min_w_0()
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.danger_text))
                        .child(e),
                )
            })
            .child(
                div()
                    .id("wizard-count")
                    .font_features(crate::fonts::tnum())
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(format!("{} / {}", step.index() + 1, Step::ALL.len()))
                    .test_support(),
            )
            .child(
                Button::new("wizard-next")
                    .primary()
                    .label(next_label)
                    .tooltip(next_tip)
                    .disabled(block.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.wizard_next(cx))),
            );
        v_flex()
            .id("wizard")
            .size_full()
            .items_center()
            .justify_center()
            .p(space::XL)
            .bg(look.c(|p| p.canvas))
            .child(
                // The page is centered and never taller than the window:
                // the header, the steps and Back / Next stay in view, and
                // only the step body scrolls.
                v_flex()
                    .w_full()
                    .max_h_full()
                    .min_h_0()
                    .items_center()
                    .gap(space::LG)
                    .child(header.flex_shrink_0())
                    .child(progress.flex_shrink_0())
                    .child(
                        div()
                            .id("wizard-scroll")
                            .w_full()
                            .max_w(size::SETUP_W)
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(card)
                            .test_support(),
                    )
                    .child(footer.flex_shrink_0()),
            )
            .test_support()
    }
}

/// A wizard step comes in: it fades in and slides from the side it comes
/// from, the right on Next, the left on Back. Reduced motion keeps the
/// fade only.
fn step_in<E>(el: E, id: impl Into<ElementId>, back: bool, cx: &App) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    let reduce = cx.reduce_motion();
    let shift = match (reduce, back) {
        (true, _) => px(0.),
        (false, false) => size::STEP_SHIFT,
        (false, true) => -size::STEP_SHIFT,
    };
    el.with_animation(
        id,
        Animation::new(Motion::Enter.duration(reduce)).with_easing(Motion::ease),
        move |el, t| el.opacity(t).relative().left(shift * (1.0 - t)),
    )
    .into_any_element()
}
