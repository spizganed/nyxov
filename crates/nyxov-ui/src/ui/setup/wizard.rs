//! The first-launch wizard: four cards. It fills the window on the first
//! start only (no `config.toml` yet); Settings can open it again with the
//! current config. The theme toggle in its header applies at once.

use crate::assets::Lucide;
use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt, AnyElement, App, Context, ElementId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Role, StatefulInteractiveElement, Styled, Window, div, px,
};

use nyxov_core::CaptureMode;

use super::{Apps, HotkeyField, Mode, Setup, SetupEvent};
use crate::i18n::{t, tf};
use crate::setup::{self, Step};
use crate::tokens::{Look, Motion, ThemeName, size, space, text};
use crate::ui::widgets::{
    Eased, Segment, control, error_line, note, section_header, segmented, setting_row, switch,
};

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

    /// Settings opened the wizard again: the config exists, so Cancel and
    /// Esc may leave it. The first launch only ends with Finish or Skip.
    fn rerun(&self) -> bool {
        !setup::is_first_launch(&self.opts.config_path)
    }

    /// Esc or Cancel on a re-run: leave with nothing saved.
    pub fn wizard_cancel(&mut self, cx: &mut Context<Self>) {
        // Esc closes the Pick Running App dialog first.
        if self.dismiss_confirm(cx) {
            return;
        }
        if self.rerun() {
            cx.emit(SetupEvent::Close);
        }
    }

    /// Pick Desktop (0) or Specific apps (1); a kept mode keeps its settings.
    fn set_capture_kind(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.edit(cx, |c| {
            let keep = if ix == 0 {
                matches!(c.capture, CaptureMode::Desktop { .. })
            } else {
                matches!(c.capture, CaptureMode::Allowlist { .. })
            };
            if !keep {
                c.capture = if ix == 0 {
                    CaptureMode::default()
                } else {
                    CaptureMode::Allowlist { apps: Vec::new() }
                };
            }
        });
    }

    fn capture_cards(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let cards = [
            (
                t("Desktop"),
                t("Record the desktop all the time"),
                matches!(self.draft.capture, CaptureMode::Desktop { .. }),
            ),
            (
                t("Specific apps"),
                t("Record only while a listed app runs"),
                matches!(self.draft.capture, CaptureMode::Allowlist { .. }),
            ),
        ];
        let cards = cards
            .into_iter()
            .enumerate()
            .map(|(ix, (title, desc, on))| {
                let el = v_flex().id(("capture-mode", ix));
                control(el, Role::RadioButton, title, on, look)
                    .flex_1()
                    .min_w_0()
                    .gap(space::XXS)
                    .p(space::MD)
                    .cursor_pointer()
                    .bg(look.c(|p| p.canvas))
                    .border_1()
                    .border_color(if on {
                        look.accent()
                    } else {
                        look.c(|p| p.border)
                    })
                    .rounded(size::RADIUS_LG)
                    .child(
                        div()
                            .text_size(text::BODY)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(look.c(|p| p.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(desc),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.set_capture_kind(ix, cx)))
                    .test_support()
            });
        v_flex()
            .w_full()
            .gap(space::SM)
            .child(section_header(t("Capture mode"), look))
            .child(h_flex().w_full().gap(space::MD).children(cards))
            .into_any_element()
    }

    /// The apps that play sound now, each with a one-click Exclude.
    pub(super) fn playing_now(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let split = self.draft.audio_split;
        let list: AnyElement = match &self.apps {
            Apps::Loading => h_flex()
                .id("apps-loading")
                .gap(space::SM)
                .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                .child(note(t("Looking for apps that play sound"), look))
                .into_any_element(),
            Apps::Failed(e) => error_line("apps-error", tf("{0}.", &[e]), look).into_any_element(),
            Apps::Ready(apps) if apps.is_empty() => note(
                t("No app is playing sound. Start a game, call or video to see it here."),
                look,
            )
            .id("apps-empty")
            .into_any_element(),
            Apps::Ready(apps) => v_flex()
                .id("apps-list")
                .w_full()
                .gap(space::SM)
                .children(apps.iter().enumerate().map(|(ix, app)| {
                    let excluded = (self.draft.audio_exclude.iter())
                        .any(|a| a.eq_ignore_ascii_case(&app.name));
                    let name = app.name.clone();
                    let route = if split {
                        app.route.label()
                    } else {
                        t("Desktop")
                    };
                    h_flex()
                        .id(("audio-app", ix))
                        .gap(space::SM)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(text::BODY)
                                .text_color(look.c(|p| p.text))
                                .child(app.name.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text_muted))
                                .child(format!("\u{2192} {route}")),
                        )
                        .child(
                            Button::new(("exclude-app", ix))
                                .outline()
                                .small()
                                .label(if excluded {
                                    t("Excluded")
                                } else {
                                    t("Exclude")
                                })
                                .disabled(excluded)
                                .tooltip(t("Exclude a running app"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pick_exclude_app(&name, cx)
                                })),
                        )
                }))
                .test_support()
                .into_any_element(),
        };
        v_flex()
            .w_full()
            .gap(space::SM)
            .p(space::MD)
            .bg(look.c(|p| p.canvas))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS_LG)
            .child(section_header(t("Playing now"), look))
            .child(list)
            .into_any_element()
    }

    pub(super) fn split_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let on = self.draft.audio_split;
        let default = nyxov_core::Config::default().audio_split;
        setting_row(
            (Lucide::Split, t("Split app audio into separate tracks")),
            Some(
                t("Each app that plays sound gets its own track, plus All and Mic, so you can mute one later.")
                    .into(),
            ),
            self.with_revert(
                switch("audio-split", t("Split app audio into separate tracks"), on)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.audio_split = on);
                    })),
                "audio-split",
                on != default,
                move |this, cx| this.edit(cx, |c| c.audio_split = default),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// "Ready to capture": the last thing the user reads before Finish.
    fn ready_banner(&self, look: &Look) -> AnyElement {
        let secs = (self.draft.buffer_seconds)
            .or_else(|| self.recommended().map(|p| p.recommended.buffer_seconds))
            .unwrap_or(60);
        h_flex()
            .id("wizard-ready")
            .w_full()
            .gap(space::SM)
            .p(space::MD)
            .bg(look.c(|p| p.canvas))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS_LG)
            .child(Icon::new(IconName::Check).small().text_color(look.accent()))
            .child(
                div()
                    .min_w_0()
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text))
                    .child(tf(
                        "Ready to capture \u{2014} press {0} in-game to save the last {1}s to {2}",
                        &[
                            &self.draft.hotkey.save_clip,
                            &secs,
                            &self.draft.save_dir.display(),
                        ],
                    )),
            )
            .test_support()
            .into_any_element()
    }

    pub(super) fn render_wizard(
        &mut self,
        step: Step,
        look: &Look,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let entity = cx.entity();
        let themes = segmented(
            "wizard-theme",
            ThemeName::ALL
                .iter()
                .map(|th| Segment::new(th.label(), tf("Use the {0} theme", &[&th.label()])))
                .collect(),
            ThemeName::ALL.iter().position(|t| *t == self.look),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |_, cx| cx.emit(SetupEvent::Look(ThemeName::ALL[ix])));
            },
        );
        let header = h_flex()
            .w_full()
            .gap(space::MD)
            // Mockup 14: the `R` on an accent badge.
            .child(
                div()
                    .size(size::BRAND)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(size::RADIUS)
                    .bg(look.accent())
                    .child(
                        super::super::app::brand_mark(look)
                            .size(gpui_kit::rems(1.1))
                            .text_color(look.on_accent()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(text::TITLE)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(t("Set up Nyxov")),
            )
            .child(themes)
            .child(
                Button::new("wizard-skip")
                    .outline()
                    .label(t("Skip setup"))
                    .tooltip(t(
                        "Use the default settings. Change them later in Settings.",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.wizard_skip(cx))),
            );
        // Four flat segments; each fills with the accent as its step is reached.
        let progress = h_flex()
            .id("wizard-steps")
            .w_full()
            .gap(space::SM)
            .children(Step::ALL.into_iter().map(|s| {
                let look = *look;
                Eased::new(
                    ("wizard-step-line", s.index()),
                    s.index() <= step.index(),
                    move |on| {
                        div()
                            .flex_1()
                            .h(px(4.))
                            .rounded_full()
                            .bg(Look::mix(look.c(|p| p.border), look.accent(), on))
                            .into_any_element()
                    },
                )
            }));
        let section = |rows: Vec<AnyElement>| {
            v_flex()
                .w_full()
                .gap(space::LG)
                .children(rows)
                .into_any_element()
        };
        let rows = match step {
            Step::Welcome => {
                let mut rows = vec![self.gpu_summary(look), self.capture_cards(look, cx)];
                match &self.draft.capture {
                    CaptureMode::Desktop { monitor } => {
                        rows.push(self.monitor_row(monitor, look, cx).into_any_element())
                    }
                    CaptureMode::Allowlist { apps } => {
                        rows.push(self.allowlist_row(apps, look, cx).into_any_element())
                    }
                    CaptureMode::Manual => {}
                }
                rows
            }
            Step::Audio => vec![
                self.audio_preset_row(look, cx),
                self.split_row(look, cx),
                self.playing_now(look, cx),
                self.record_mic_row(look, cx),
                self.mic_row(look, cx),
            ],
            Step::Keys => {
                let mut rows = vec![
                    self.folder_row(look, cx),
                    self.container_row(look, cx),
                    self.key_row(HotkeyField::Save, look, cx),
                ];
                // Without a shortcut portal the key needs /dev/input:
                // say what that means for anti-cheat before it is on.
                if self.opts.session == setup::Session::Wayland && !cfg!(windows) {
                    rows.push(self.evdev_row(look, cx));
                }
                rows.push(self.sound_row(look, cx));
                rows
            }
            Step::Updates => {
                let mut rows = vec![
                    self.start_with_system_row(t("Start with system"), look, cx),
                    self.close_action_row(look, cx),
                ];
                if self.opts.install != crate::update::InstallKind::Flatpak {
                    rows.push(self.update_mode_row(look, cx));
                }
                rows.push(self.ready_banner(look));
                rows
            }
        };
        let body = v_flex()
            .id(("wizard-card", step.index()))
            .w_full()
            .gap(space::LG)
            .child(
                div()
                    .text_size(text::READOUT)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(format!("{}. {}", step.index() + 1, step.title())),
            )
            .child(section(rows))
            .test_support();
        let page = div()
            .id("wizard-body")
            .w_full()
            // Keeps Back and Next in place between short steps. A longer
            // step grows; the body scrolls when the window is too short.
            .min_h(size::SETUP_BODY_H)
            .p(space::LG)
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
        let left = match step.prev() {
            Some(prev) => Some(
                Button::new("wizard-back")
                    .outline()
                    .label(t("Back"))
                    .tooltip(tf("Back: {0}", &[&prev.title()]))
                    .on_click(cx.listener(|this, _, _, cx| this.wizard_back(cx))),
            ),
            None if self.rerun() => Some(
                Button::new("wizard-cancel")
                    .outline()
                    .label(t("Cancel"))
                    .tooltip(t("Leave without changing anything (Esc)"))
                    .on_click(cx.listener(|this, _, _, cx| this.wizard_cancel(cx))),
            ),
            None => None,
        };
        let footer = h_flex()
            .w_full()
            .px(space::LG)
            .py(space::MD)
            .gap(space::MD)
            .child(h_flex().flex_1().children(left))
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
                    .child(tf(
                        "Step {0} of {1}",
                        &[&(step.index() + 1), &Step::ALL.len()],
                    ))
                    .test_support(),
            )
            .child(
                h_flex().flex_1().justify_end().child(
                    Button::new("wizard-next")
                        .primary()
                        .bg(look.accent())
                        .text_color(look.on_accent())
                        .label(next_label)
                        .tooltip(next_tip)
                        .disabled(block.is_some())
                        .on_click(cx.listener(|this, _, _, cx| this.wizard_next(cx))),
                ),
            );
        let rule = || {
            div()
                .w_full()
                .h(px(1.))
                .flex_shrink_0()
                .bg(look.c(|p| p.border))
        };
        // A flat card. It is never taller than the
        // window: the header, the steps and Back / Next stay in view, and
        // only the step body scrolls.
        v_flex()
            .id("wizard")
            .size_full()
            .items_center()
            .justify_center()
            .p(space::XL)
            .bg(look.c(|p| p.canvas))
            .child(
                v_flex()
                    .id("wizard-frame")
                    .w_full()
                    .max_w(size::SETUP_W)
                    .max_h_full()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(look.c(|p| p.panel))
                    .border_1()
                    .border_color(look.c(|p| p.border))
                    .rounded(size::RADIUS_LG)
                    .child(
                        v_flex()
                            .w_full()
                            .flex_shrink_0()
                            .gap(space::MD)
                            .p(space::LG)
                            .child(header)
                            .child(progress),
                    )
                    .child(rule())
                    .child(
                        div()
                            .id("wizard-scroll")
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(page)
                            .test_support(),
                    )
                    .child(rule())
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
