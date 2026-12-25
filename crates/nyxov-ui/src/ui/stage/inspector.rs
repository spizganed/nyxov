//! The right inspector: Previous / Next with the title and the clip facts,
//! the four action buttons, the audio tracks (0 to 200 % each, mute and
//! Always Mute), Censor, Crop and Speed (`effects`) and the Export & Share box, which turns into the job card
//! while a job runs.

use crate::ui::button::Button;
use gpui_kit::TestSupportExt;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{Escape, Input};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::slider::Slider;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Stateful, StatefulInteractiveElement, Styled, div, px, relative, rems,
};

use super::jobs::COPIED_FOR;
use super::{Load, Stage, StageEvent, reveal};
use crate::assets::{Lucide, PENCIL, TRASH, VOLUME_ON, VOLUME_X};
use crate::edit::{MAX_GAIN, TrackMix};
use crate::i18n::{t, tf};
use crate::library::format_size;
use crate::tokens::{Look, size, space, text};
use crate::ui::widgets::{ClipAction, Grow, enter, error_line, favorite_icon, pick_text, star_pop};

/// Tracks with a mute key (Alt+1 to Alt+9).
const MUTE_KEYS: usize = 9;
/// Room around the cards.
const CARD_GAP: gpui_kit::Rems = space::SM;
/// Side of an action button in the header.
const ACTION: gpui_kit::Rems = rems(1.75);
/// Least width of the name of a track, and the width of its percent readout.
/// A longer name is cut; its tooltip shows all of it.
const NAME_W: gpui_kit::Rems = rems(5.);
const PERCENT_W: gpui_kit::Rems = rems(2.5);
/// Least width of the Share half of a save row, so both rows line up.
const SHARE_W: gpui_kit::Rems = rems(6.);

/// A card of the inspector. All cards have one look, and a card gets taller
/// or lower together with its content.
fn card(id: &'static str, content: impl IntoElement, look: &Look) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .p(space::MD)
        .rounded(size::RADIUS_LG)
        .border_1()
        .border_color(look.c(|p| p.border))
        .bg(look.c(|p| p.canvas))
        .child(Grow::new((id, 0usize), content))
}

/// A card with a title, the buttons at the right of the title, and `body`.
pub(super) fn section(
    id: &'static str,
    icon: Lucide,
    title: &'static str,
    actions: Option<AnyElement>,
    body: impl IntoElement,
    look: &Look,
) -> Stateful<Div> {
    let head = h_flex()
        .justify_between()
        .gap(space::SM)
        .child(
            h_flex()
                .min_w_0()
                .gap(space::SM)
                .child(
                    Icon::new(icon)
                        .small()
                        .flex_shrink_0()
                        .text_color(look.c(|p| p.text_muted)),
                )
                .child(section_title(title, look).min_w_0().truncate()),
        )
        .children(actions);
    card(id, v_flex().gap(space::SM).child(head).child(body), look)
}

fn section_title(title: &'static str, look: &Look) -> Div {
    div()
        .text_size(text::BODY)
        .font_weight(FontWeight::MEDIUM)
        .text_color(look.c(|p| p.text))
        .child(title)
}

impl Stage {
    pub(super) fn render_inspector(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        // Save & Share stays in view, the rest scrolls in a low window.
        v_flex()
            .size_full()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id("inspector-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.panel_scroll)
                            .p(CARD_GAP)
                            .pb_0()
                            .gap(CARD_GAP)
                            .child(self.render_header(look, cx))
                            .child(self.render_tracks(look, cx))
                            .child(self.render_censor(look, cx))
                            .child(self.render_crop(look, cx))
                            .test_support(),
                    )
                    // Always there when the panel has more than it shows.
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&self.panel_scroll)
                                .mode(ScrollbarMode::Always)
                                .viewport_from_layout(),
                        ),
                    ),
            )
            .child(self.render_export_box(look, cx))
    }

    /// The title with the pencil (rename) and `<` `>`; under it
    /// `duration · size · date` and the buttons for the file.
    fn render_header(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, detail) = self
            .clip
            .as_ref()
            .map(|c| (c.title.clone(), c.detail.clone()))
            .unwrap_or_default();
        let nav = |id: &'static str, icon: IconName, on: bool, tip: &'static str, next: bool| {
            Button::new(id)
                .outline()
                .small()
                .icon(icon)
                .disabled(!on)
                .tooltip(tip)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(if next {
                        StageEvent::NextClip
                    } else {
                        StageEvent::PrevClip
                    })
                }))
        };
        let head =
            v_flex()
                .gap(space::XS)
                .child(
                    h_flex()
                        .gap(space::SM)
                        .child(match &self.rename {
                            Some((input, _)) => div()
                                .flex_1()
                                .min_w_0()
                                .on_action(cx.listener(|_, _: &Escape, _, cx| {
                                    cx.emit(StageEvent::CancelRename)
                                }))
                                .child(Input::new(input).id("rename-input").small())
                                .into_any_element(),
                            None => h_flex()
                                .id("rename-title")
                                .flex_1()
                                .min_w_0()
                                .gap(space::XS)
                                .child(
                                    self.step_in(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(text::TITLE)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(look.c(|p| p.text))
                                            .child(title),
                                        "title-in",
                                        cx,
                                    ),
                                )
                                .child(
                                    Button::new("rename-clip")
                                        .ghost()
                                        .xsmall()
                                        .child(Icon::empty().path(PENCIL).small())
                                        .tooltip(t("Rename"))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(StageEvent::Clip(ClipAction::Rename))
                                        })),
                                )
                                .into_any_element(),
                        })
                        .child(nav(
                            "prev-clip",
                            IconName::ChevronLeft,
                            self.has_prev,
                            t("Previous clip ([ or Alt+Left)"),
                            false,
                        ))
                        .child(nav(
                            "next-clip",
                            IconName::ChevronRight,
                            self.has_next,
                            t("Next clip (] or Alt+Right)"),
                            true,
                        )),
                )
                .children(
                    self.rename
                        .as_ref()
                        .and_then(|(_, e)| e.clone())
                        .map(|e| error_line("rename-error", e, look).test_support()),
                )
                .child(
                    h_flex()
                        .gap(space::XS)
                        .child(
                            self.step_in(
                                div()
                                    .id("clip-detail")
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_features(crate::fonts::tnum())
                                    .text_size(text::DETAIL)
                                    .text_color(look.c(|p| p.text_muted))
                                    .child(detail.clone())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(detail.clone()).build(window, cx)
                                    }),
                                "detail-in",
                                cx,
                            ),
                        )
                        .child(self.render_actions(look, cx)),
                );
        card("stage-title", head, look)
    }

    /// Star, copy, show in folder and, a bit apart, delete.
    fn render_actions(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let button = |id: &'static str, icon: AnyElement, name: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .w(ACTION)
                .h(ACTION)
                .child(icon)
                .accessibility_label(name)
        };
        let small = |i: Icon| i.small().into_any_element();
        // It pops when the user toggles it.
        let star = favorite_icon(self.starred, look).small();
        let star = if self.star_pops == 0 {
            star.into_any_element()
        } else {
            star_pop(
                star,
                ("star-pop", self.star_pops),
                self.starred,
                cx.reduce_motion(),
            )
        };
        let (copy_icon, copy_tip) = if self.copied.is_some() {
            (
                Icon::new(IconName::Check).text_color(look.accent()),
                t("Copied"),
            )
        } else {
            (Icon::new(Lucide::Clipboard), t("Copy clip to clipboard"))
        };
        h_flex()
            .id("clip-actions")
            .flex_shrink_0()
            .gap(space::XXS)
            .child(
                button("star-clip", star, t("Star clip"))
                    .toggled(self.starred)
                    .tooltip(if self.starred {
                        t("Remove star")
                    } else {
                        t("Star clip")
                    })
                    .on_click(
                        cx.listener(|_, _, _, cx| {
                            cx.emit(StageEvent::Clip(ClipAction::ToggleStar))
                        }),
                    ),
            )
            .child(
                button(
                    "copy-clip",
                    reveal(
                        copy_icon.small(),
                        ("copy-icon", usize::from(self.copied.is_some())),
                        cx,
                    ),
                    t("Copy clip to clipboard"),
                )
                .tooltip(copy_tip)
                .on_click(cx.listener(|this, _, _, cx| this.copy_clip(cx))),
            )
            .child(
                button(
                    "show-clip",
                    small(Icon::new(IconName::Folder)),
                    t("Show in folder"),
                )
                .tooltip(t("Show in folder"))
                .on_click(cx.listener(|_, _, _, cx| {
                    cx.emit(StageEvent::Clip(ClipAction::ShowInFileManager))
                })),
            )
            .child(
                button("delete-clip", small(Icon::empty().path(TRASH)), t("Delete"))
                    .ml(space::SM)
                    .tooltip(t("Delete"))
                    .on_click(cx.listener(|this, _, _, cx| this.ask_delete(cx))),
            )
    }

    /// The copy button: the app copies the file and says so; the button
    /// shows a check for a moment.
    fn copy_clip(&mut self, cx: &mut Context<Self>) {
        self.copies += 1;
        let n = self.copies;
        self.copied = Some(n);
        cx.emit(StageEvent::Clip(ClipAction::CopyFile));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied == Some(n) {
                    this.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// "Audio Tracks": one line per track, one "All Audio" line for a
    /// single mixed track, or a note when the clip has none.
    fn render_tracks(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let section = |body: AnyElement| {
            section(
                "audio-tracks",
                Lucide::AudioLines,
                t("Audio Tracks"),
                None,
                body,
                look,
            )
        };
        let center = |id: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .text_center()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
        };
        let Some(ed) = &self.editor else {
            return section(div().into_any_element());
        };
        let facts = match &ed.facts {
            Load::Loading => {
                return section(
                    center("audio-loading")
                        .child(Spinner::new().color(look.c(|p| p.text_muted)))
                        .into_any_element(),
                );
            }
            Load::Failed(e) => {
                return section(
                    center("audio-error")
                        .child(tf(
                            "Cannot read the audio tracks: {0}. Save cannot mix them.",
                            &[&e],
                        ))
                        .into_any_element(),
                );
            }
            Load::Ready(facts) => facts,
        };
        if facts.audio.is_empty() {
            return section(
                center("audio-empty")
                    .child(t("No audio tracks"))
                    .test_support()
                    .into_any_element(),
            );
        }
        let single = facts.audio.len() == 1;
        let lines = facts.audio.iter().enumerate().map(|(ix, track)| {
            let mix = ed.mix.get(ix).copied().unwrap_or_default();
            let name = if single {
                t("All Audio").to_string()
            } else {
                track.title.clone()
            };
            self.render_track(ix, &track.title, name, mix, single, look, cx)
        });
        section(reveal(
            v_flex().id("audio-lanes").gap(space::XS).children(lines),
            ("audio-lanes", self.editor_seq as usize),
            cx,
        ))
    }

    /// A track line: the name, mute, Always Mute, the 0 to 200 % slider
    /// with its 100 % tick (double click snaps there) and the percent.
    #[allow(clippy::too_many_arguments)]
    fn render_track(
        &self,
        ix: usize,
        title: &str,
        name: String,
        mix: TrackMix,
        single: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.clip_job().is_some();
        let alt = (ix < MUTE_KEYS).then_some(ix + 1);
        let (tip, icon) = match (mix.muted, alt) {
            (true, Some(n)) => (tf("Unmute {0} (Alt+{1})", &[&title, &n]), VOLUME_X),
            (true, None) => (tf("Unmute {0}", &[&title]), VOLUME_X),
            (false, Some(n)) => (tf("Mute {0} (Alt+{1})", &[&title, &n]), VOLUME_ON),
            (false, None) => (tf("Mute {0}", &[&title]), VOLUME_ON),
        };
        let always = self.is_default_muted(title);
        let owned = title.to_string();
        let icon_button = |id: (&'static str, usize)| {
            Button::new(id).ghost().xsmall().w(rems(1.75)).h(rems(1.75))
        };
        let slider = self
            .editor
            .as_ref()
            .and_then(|e| e.sliders.get(ix).cloned())
            .map(|slider| {
                div()
                    .id(("gain", ix))
                    .flex_1()
                    .min_w_0()
                    .relative()
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() == 2 {
                            this.snap_to_unity(ix, window, cx);
                        }
                    }))
                    // The 100 % tick: the middle of 0 to 200 %.
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(1.0 / MAX_GAIN))
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .w(size::HAIRLINE)
                                    .h(px(10.))
                                    .bg(look.c(|p| p.text_muted)),
                            ),
                    )
                    .child(
                        Slider::new(&slider)
                            .horizontal()
                            .text_color(look.c(|p| p.text))
                            .disabled(mix.muted || busy)
                            .accessibility_label(tf("{0} volume", &[&title])),
                    )
                    .test_support()
            });
        let readout = format!("{:.0}%", mix.gain * 100.0);
        let full = if single {
            t("Single mixed audio track").to_string()
        } else {
            name.clone()
        };
        h_flex()
            .id(("track", ix))
            .flex_shrink_0()
            .gap(space::SM)
            .child(
                div()
                    .id(("track-name", ix))
                    .flex_shrink_0()
                    // One name has no column to keep.
                    .map(|el| {
                        if single {
                            el.max_w(NAME_W * 1.5)
                        } else {
                            el.w(relative(0.27)).min_w(NAME_W)
                        }
                    })
                    .truncate()
                    .text_size(text::BODY)
                    .text_color(if mix.muted {
                        look.c(|p| p.text_muted)
                    } else {
                        look.c(|p| p.text)
                    })
                    .child(name)
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx)),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap(space::XXS)
                    .child(pick_text(
                        ("mute-on", ix),
                        icon_button(("mute", ix))
                            .child(reveal(
                                Icon::empty().path(icon).small(),
                                ("mute-icon", ix * 2 + usize::from(mix.muted)),
                                cx,
                            ))
                            .accessibility_label(tf("Mute {0}", &[&title]))
                            .tooltip(tip)
                            .selected(mix.muted)
                            .toggled(mix.muted)
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_mute(ix, cx))),
                        mix.muted,
                        look.c(|p| p.text),
                        look,
                    ))
                    // "Always mute" makes sense only on a muted track.
                    .child(
                        div()
                            .when(!mix.muted && !always, |el| el.invisible())
                            .child(pick_text(
                                ("auto-mute-on", ix),
                                icon_button(("auto-mute", ix))
                                    .child(Icon::new(Lucide::Pin).small())
                                    .selected(always)
                                    .toggled(always)
                                    .tooltip(if always {
                                        tf("Stop auto-muting {0} on new clips", &[&title])
                                    } else {
                                        tf(
                                            "Always mute {0} by default when opening clips",
                                            &[&title],
                                        )
                                    })
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let will_mute = !this.is_default_muted(&owned);
                                        if will_mute
                                            && this
                                                .editor
                                                .as_ref()
                                                .and_then(|e| e.mix.get(ix))
                                                .is_some_and(|m| !m.muted)
                                        {
                                            this.toggle_mute(ix, cx);
                                        }
                                        cx.emit(StageEvent::ToggleDefaultMute(owned.clone()));
                                    })),
                                always,
                                look.c(|p| p.text),
                                look,
                            )),
                    ),
            )
            .children(slider)
            .child(
                div()
                    .flex_shrink_0()
                    .w(PERCENT_W)
                    .text_right()
                    .font_features(crate::fonts::tnum())
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(readout),
            )
            .test_support()
            .into_any_element()
    }

    /// The bottom box: the estimate, Save as new and Replace original, each
    /// with Share;
    /// the job card while a job runs.
    fn render_export_box(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let reduce = cx.reduce_motion();
        let body: AnyElement = match self.clip_job() {
            Some(job) => {
                let card = div().child(self.render_job(job, look, cx));
                enter(card, "export-job-in", reduce)
            }
            None => enter(
                self.render_save_buttons(look, cx),
                "export-buttons-in",
                reduce,
            ),
        };
        div().flex_shrink_0().p(CARD_GAP).child(section(
            "export-box",
            Lucide::Upload,
            t("Save & Share"),
            None,
            body,
            look,
        ))
    }

    fn render_save_buttons(&self, look: &Look, cx: &mut Context<Self>) -> Div {
        let estimate = self
            .editor
            .as_ref()
            .filter(|_| self.is_ready())
            .and_then(super::Editor::estimate);
        v_flex()
            .gap(space::SM)
            .child(
                div()
                    .id("size-estimate")
                    .font_features(crate::fonts::tnum())
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(match estimate {
                        Some(bytes) => tf("Original ≈ {0}", &[&format_size(bytes)]),
                        None => "--".to_string(),
                    })
                    .test_support(),
            )
            .child(self.discord_button(cx))
            .child(self.save_row(false, look, cx))
            .child(self.save_row(true, look, cx))
    }

    /// The way most clips go: a copy that plays in Discord, on the clipboard.
    fn discord_button(&self, cx: &mut Context<Self>) -> Button {
        let tip = tf(
            "Makes a copy that plays in Discord, {0} MB at most, and puts it on the clipboard. Your edits are in it.",
            &[&crate::edit::DISCORD_MB],
        );
        let block = self.shrink_block();
        Button::new("copy-discord")
            .primary()
            .w_full()
            .icon(Icon::empty().path(crate::assets::BRAND_DISCORD))
            .label(t("Copy for Discord"))
            .tooltip(match &block {
                Some(why) => format!("{tip} {why}"),
                None => tip,
            })
            .disabled(block.is_some())
            .on_click(cx.listener(|this, _, _, cx| this.copy_for_discord(cx)))
    }

    /// One way to save and, at its right, the same with sharing: as a new
    /// file, or over the original.
    fn save_row(&self, replace: bool, look: &Look, cx: &mut Context<Self>) -> Div {
        let block = self.save_block();
        let failed = matches!(self.phase, super::Phase::Failed(_));
        let (id, icon, label, tip) = if replace {
            (
                "save-replace",
                Lucide::Replace,
                t("Replace Original"),
                t("Write your edit over the clip. It asks first."),
            )
        } else {
            (
                "save",
                Lucide::FilePlus,
                t("Save as new"),
                t("Write a new file next to the clip (Ctrl+S)"),
            )
        };
        // Sharing a clip as it is needs no edit; replacing it does.
        let share_block = if replace {
            block.map(|b| b.reason())
        } else if self.job.is_some() {
            Some(t("Wait until the current save, shrink or upload ends."))
        } else {
            (failed || !self.is_ready()).then(|| t("The clip is still opening."))
        };
        let share_tip = if replace {
            t("Replace the original, then share it")
        } else {
            t("Save & Share (Ctrl+U)")
        };
        h_flex()
            .child(
                Button::new(id)
                    .outline()
                    .flex_1()
                    .min_w_0()
                    .rounded_r_none()
                    .icon(Icon::new(icon))
                    .label(label)
                    .tooltip(match block {
                        Some(b) => format!("{tip}. {}", b.reason()),
                        None => tip.to_string(),
                    })
                    .disabled(block.is_some())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if replace {
                            this.ask_replace(cx)
                        } else {
                            this.save(cx)
                        }
                    })),
            )
            .child(
                Button::new(if replace { "share-replace" } else { "share" })
                    .outline()
                    .flex_shrink_0()
                    .min_w(SHARE_W)
                    .rounded_l_none()
                    .icon(Icon::new(Lucide::Upload))
                    // One "Share" is enough: the second one is an icon.
                    .when(!replace, |b| b.label(t("Share")))
                    .accessibility_label(share_tip)
                    .tooltip(match share_block {
                        Some(why) => format!("{share_tip}. {why}"),
                        None => share_tip.to_string(),
                    })
                    .disabled(share_block.is_some())
                    .on_click(cx.listener(move |this, _, _, cx| this.open_save_share(replace, cx))),
            )
            .text_color(look.c(|p| p.text))
    }
}
