//! The first-launch wizard: seven cards (spec section 3.4). It fills the
//! window on the first start only (no `config.toml` yet). Settings can
//! open it again.

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt, AnyElement, App, Context, ElementId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window, div, px,
};

use super::{Mode, Setup};
use crate::i18n::{t, tf};
use crate::setup::{self, Category, Step};
use crate::tokens::{Look, Motion, size, space, text};
use crate::ui::widgets::{Eased, field_row, note, recommended_button};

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
            .w(size::SETUP_W)
            .gap(space::MD)
            .child(super::super::app::brand_mark())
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
                    .small()
                    .ghost()
                    .label(t("Skip setup"))
                    .tooltip(t(
                        "Use the default settings. Change them later in Settings.",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.wizard_skip(cx))),
            );
        let progress = h_flex()
            .id("wizard-steps")
            .w(size::SETUP_W)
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
                                            .font_family(look.mono_font())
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
        let (lead, rows): (&str, Vec<AnyElement>) = match step {
            Step::Welcome => (
                t("Pick your language and theme. You can change both later in Settings."),
                vec![self.language_row(look, cx), self.theme_row(look, cx)],
            ),
            Step::Capture => (
                t(
                    "Choose what Revry keeps in the replay buffer. You can change it later in Settings.",
                ),
                self.capture_rows(true, look, cx),
            ),
            Step::Audio => {
                let mut rows = self.audio_rows(look, cx);
                rows.push(self.mic_row(look, cx));
                (
                    t(
                        "Revry can keep each kind of sound on its own track, so a loud call does not ruin a clip.",
                    ),
                    rows,
                )
            }
            Step::Gpu => {
                let in_use = setup::is_recommended(Category::Recording, &self.draft);
                let button = recommended_button(
                    "use-recommended",
                    t("Use recommended"),
                    t("Record with the tuned defaults for this GPU"),
                    false,
                    look,
                    cx,
                )
                .on_click(
                    cx.listener(|this, _, _, cx| this.reset_recommended(Category::Recording, cx)),
                );
                let control = h_flex().gap(space::MD).child(button).child(note(
                    if in_use {
                        t("In use: the defaults for this GPU.")
                    } else {
                        t("You changed the recording values.")
                    },
                    look,
                ));
                (
                    t(
                        "Revry has tuned defaults for each GPU family: codec, quality, frame rate and buffer length.",
                    ),
                    vec![
                        field_row(t("Detected GPU"), None, self.gpu_panel(look), look)
                            .into_any_element(),
                        field_row(t("Profile"), None, control, look).into_any_element(),
                        self.folder_row(look, cx),
                        self.container_row(look, cx),
                    ],
                )
            }
            Step::Keys => (
                t(
                    "Press the save key in a game to keep the last moments. A short sound tells you the clip is saved.",
                ),
                self.key_rows(look, cx),
            ),
            Step::Cloud => (
                t(
                    "Optional. Upload clips to your own cloud drive or home NAS. Clips always stay on this PC too.",
                ),
                vec![self.cloud.clone().into_any_element()],
            ),
            Step::Updates => {
                let mut rows = vec![self.start_with_system_row(t("Launch on startup"), look, cx)];
                rows.extend(self.update_mode_rows(look, cx));
                rows.push(self.close_action_row(look, cx));
                (
                    t(
                        "Choose whether Revry starts when you log in, how it checks for updates, and what closing the window does.",
                    ),
                    rows,
                )
            }
        };
        let body = v_flex()
            .id(("wizard-card", step.index()))
            .w_full()
            .gap(space::SM)
            .child(
                div()
                    .text_size(text::TITLE)
                    .text_color(look.c(|p| p.text))
                    .child(step.title()),
            )
            .child(
                div()
                    .pb(space::SM)
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text_muted))
                    .child(lead),
            )
            .children(rows)
            .test_support();
        let card = div()
            .id("wizard-body")
            .w(size::SETUP_W)
            // Grows with the page, so no text is cut. The wizard scrolls
            // when the window is too short.
            .min_h(size::SETUP_BODY_H)
            .p(space::XL)
            .bg(look.c(|p| p.panel))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS_LG)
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
            .w(size::SETUP_W)
            .gap(space::MD)
            .child(
                Button::new("wizard-back")
                    .small()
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
                    .font_family(look.mono_font())
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(format!("{} / {}", step.index() + 1, Step::ALL.len()))
                    .test_support(),
            )
            .child(
                Button::new("wizard-next")
                    .small()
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
            .overflow_y_scroll()
            .p(space::XL)
            .bg(look.c(|p| p.canvas))
            .child(
                // Auto margins center the page and, unlike `justify_center`,
                // keep its top reachable when it is taller than the window.
                v_flex()
                    .my_auto()
                    .flex_shrink_0()
                    .items_center()
                    .gap(space::LG)
                    .child(header)
                    .child(progress)
                    .child(card)
                    .child(footer),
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
