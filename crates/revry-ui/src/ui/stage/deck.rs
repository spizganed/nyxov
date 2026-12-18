//! The editor deck of the Edit step: the tab row, "Video & Trim" (the
//! timeline: ruler, thumbnail strip, kept parts, In and Out handles) and
//! "Audio" (one strip per track with level, mute and volume), and the
//! footer with the size estimate and the way on to Export.

use std::time::Duration;

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::slider::Slider;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, CursorStyle, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, StatefulInteractiveElement,
    Styled, StyledImage, canvas, div, img, relative,
};

use super::{Load, Stage, Step, reveal, tick_steps};
use crate::assets::{Lucide, VOLUME_ON, VOLUME_X};
use crate::edit::{self, DISCORD_MB, DragMode, Handle};
use crate::i18n::{t, tf};
use crate::library::{format_duration, format_size, format_timecode};
use crate::playback;
use crate::tokens::{DIM_OUTSIDE, HANDLE_HOVER, Look, size, space, text};
use crate::ui::widgets::{Eased, SlideMark, choice, dot};

/// Pointer travel in pixels before a press on a kept part slides it.
const MOVE_SLOP: f32 = 3.0;
/// RMS level from which a track counts as playing sound.
const ACTIVE_RMS: f32 = 0.01;

/// The tabs of the deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeckTab {
    Trim,
    Audio,
}

/// Keys of the first audio tracks (Alt+1 to Alt+4).
const MUTE_KEYS: usize = 9;

impl Stage {
    pub(super) fn render_deck(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.tab {
            DeckTab::Trim => self.render_trim(look, cx),
            DeckTab::Audio => self.render_audio(look, cx),
        };
        v_flex()
            .id("deck")
            .flex_shrink_0()
            .bg(look.c(|p| p.panel))
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .child(self.render_tab_row(look, cx))
            .child(
                div()
                    .h(match self.tab {
                        DeckTab::Trim => size::DECK_BODY,
                        DeckTab::Audio => size::MIXER_H,
                    })
                    .border_t_1()
                    .border_color(look.c(|p| p.border))
                    .child(reveal(
                        div().size_full().child(body),
                        ("deck-body", self.tab_seq as usize),
                        cx,
                    )),
            )
            .child(self.render_edit_footer(look, cx))
    }

    /// The end of the Edit step: the size estimate, the Discord shortcut
    /// and the way on to Export.
    fn render_edit_footer(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let estimate = self
            .editor
            .as_ref()
            .filter(|_| self.is_ready())
            .and_then(super::Editor::estimate);
        let discord_tip = match self.shrink_block() {
            Some(reason) => tf("Discord {0} MB. {1}", &[&DISCORD_MB, &reason]),
            None => tf(
                "Shrink the kept parts and the audio mix to {0} MB and copy the file for Discord",
                &[&DISCORD_MB],
            ),
        };
        h_flex()
            .id("edit-footer")
            .flex_shrink_0()
            .h(size::BAR)
            .px(space::LG)
            .gap(space::SM)
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .when_some(estimate, |el, bytes| {
                el.child(
                    div()
                        .id("size-estimate")
                        .font_features(crate::fonts::tnum())
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.text_muted))
                        .child(tf("Original quality ≈ {0}", &[&format_size(bytes)]))
                        .test_support(),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("discord")
                    .outline()
                    .icon(Icon::new(IconName::Copy))
                    .label(tf("Discord {0} MB", &[&DISCORD_MB]))
                    .tooltip(discord_tip)
                    .disabled(self.shrink_block().is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.export_for_discord(cx))),
            )
            .child(
                Button::new("continue-export")
                    .primary()
                    .label(t("Continue to Export"))
                    .icon(Icon::new(Lucide::ArrowRight))
                    .tooltip(t("Pick the quality or a target size (Ctrl+Shift+S)"))
                    .on_click(cx.listener(|this, _, _, cx| this.set_step(Step::Export, cx))),
            )
    }

    fn render_tab_row(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let right = match self.tab {
            DeckTab::Trim => self.render_marks(look, cx).into_any_element(),
            DeckTab::Audio => div()
                .text_size(text::DETAIL)
                .text_color(look.c(|p| p.text_muted))
                .child(t("The export gets one track that mixes the tracks at these levels. The preview plays the same mix."))
                .into_any_element(),
        };
        let tab = |id: &'static str, label: &'static str, key: &str, which: DeckTab| {
            let selected = self.tab == which;
            choice(Button::new(id), selected, false, look)
                .min_w(size::TAB_W)
                .label(label)
                .tooltip(tf("{0} ({1})", &[&label, &key]))
                .on_click(cx.listener(move |this, _, _, cx| this.set_tab(which, cx)))
        };
        // Equal columns as wide as the longest label, so the underline
        // only slides.
        let tabs = div()
            .id("deck-tabs")
            .relative()
            .grid()
            .grid_cols_min_content(2)
            .items_center()
            .flex_shrink_0()
            .h(size::BAR)
            .child(tab("tab-trim", t("Video & Trim"), "Ctrl+1", DeckTab::Trim))
            .child(tab("tab-audio", t("Audio"), "Ctrl+2", DeckTab::Audio))
            .child(SlideMark {
                id: "tab-line".into(),
                at: self.tab as usize,
                count: 2,
                mark: div().bottom_0().h(size::TAB_LINE).bg(look.c(|p| p.text)),
            });
        // A long translation wraps the right part to a second line
        // instead of pushing it out of the window.
        h_flex()
            .flex_wrap()
            .min_h(size::BAR)
            .px(space::MD)
            .gap(space::LG)
            .child(tabs)
            .child(div().flex_1())
            .child(div().min_w_0().child(right))
    }

    /// The trim readout (In, Out, kept length) and Reset.
    fn render_marks(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let trim = self.trim();
        let busy = self.job.is_some() || trim.is_none();
        let pair = |id: &'static str, label: &'static str, value: String| {
            h_flex()
                .id(id)
                .gap(space::XS)
                .child(div().text_color(look.c(|p| p.text_muted)).child(label))
                .child(
                    div()
                        .font_features(crate::fonts::tnum())
                        .text_color(look.c(|p| p.text))
                        .child(value),
                )
        };
        let time =
            |value: Option<Duration>| value.map_or_else(|| "--".to_string(), format_timecode);
        let can_reset = !busy && trim.as_ref().is_some_and(|t| !t.is_full());
        h_flex()
            .id("trim-readout")
            .gap(space::MD)
            .text_size(text::DETAIL)
            .child(pair(
                "mark-in",
                t("In"),
                time(trim.as_ref().map(|t| t.start())),
            ))
            .child(pair(
                "mark-out",
                t("Out"),
                time(trim.as_ref().map(|t| t.end())),
            ))
            .child(pair(
                "mark-length",
                t("Length"),
                time(trim.as_ref().map(|t| t.length())),
            ))
            .when(can_reset, |el| {
                el.child(
                    Button::new("reset-trim")
                        .small()
                        .ghost()
                        .label(t("Reset"))
                        .tooltip(t("Reset trim to the full clip"))
                        .on_click(cx.listener(|this, _, _, cx| this.reset_trim(cx))),
                )
            })
    }

    /// The fraction of the strip under `x`, not clamped.
    fn strip_fraction(&self, x: Pixels) -> f32 {
        let b = self.strip_bounds.get();
        let w = b.size.width.as_f32();
        if w <= 0.0 {
            return 0.0;
        }
        (x - b.origin.x).as_f32() / w
    }

    /// A press on a handle grabs it where it is, and a press inside a kept
    /// part that has room grabs the part: neither moves until the pointer
    /// moves. Any other press (and the ruler) moves the playhead.
    fn strip_press(&mut self, x: Pixels, ruler: bool, cx: &mut Context<Self>) {
        let at = self.strip_fraction(x);
        let width = self.strip_bounds.get().size.width.as_f32().max(1.0);
        let tolerance = size::HANDLE_HIT.as_f32() / width;
        let duration = self.duration();
        let clicked = duration.mul_f32(at.clamp(0.0, 1.0));
        let grabbed = self.trim().filter(|_| !ruler).and_then(|t| {
            if let Some(handle) = edit::pick_handle(&t, at, tolerance) {
                let (a, b) = t.fractions();
                let edge = if handle == Handle::In { a } else { b };
                return Some((DragMode::Handle(handle), edge - at));
            }
            let ix = t.segment_at(clicked)?;
            t.can_move(ix)
                .then(|| (DragMode::MoveSegment(ix), t.segment_fractions(ix).0 - at))
        });
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        ed.press = at;
        match grabbed {
            Some((mode, grab)) => {
                ed.drag = Some(mode);
                ed.grab = grab;
                if let (DragMode::MoveSegment(ix), Some(trim)) = (mode, ed.trim.as_mut()) {
                    trim.select_segment(ix);
                    // A click without a drag still moves the playhead.
                    self.seek(clicked, cx);
                }
                // Repaint, so the window starts to follow the pointer.
                cx.notify();
            }
            None => {
                ed.drag = Some(DragMode::Scrub);
                if let Some(trim) = ed.trim.as_mut()
                    && let Some(ix) = trim.segment_at(clicked)
                {
                    trim.select_segment(ix);
                }
                self.strip_move(x, cx);
            }
        }
    }

    fn strip_move(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let at = self.strip_fraction(x);
        let width = self.strip_bounds.get().size.width.as_f32().max(1.0);
        let duration = self.duration();
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let target = duration.mul_f32((at + ed.grab).clamp(0.0, 1.0));
        let to = match (ed.drag, ed.trim.as_mut()) {
            (Some(DragMode::Handle(Handle::In)), Some(trim)) => {
                trim.set_start(target);
                trim.start()
            }
            (Some(DragMode::Handle(Handle::Out)), Some(trim)) => {
                trim.set_end(target);
                trim.end()
            }
            (Some(DragMode::MoveSegment(ix)), Some(trim)) => {
                // A shaky click does not move the part.
                if (at - ed.press).abs() * width < MOVE_SLOP {
                    return;
                }
                match trim.move_segment(ix, target) {
                    Some(start) => start,
                    None => return,
                }
            }
            _ => duration.mul_f32(at.clamp(0.0, 1.0)),
        };
        // The picture follows the handle. Skip seeks under one frame at
        // 60 fps.
        if to.abs_diff(self.position) >= Duration::from_millis(16) {
            self.seek(to, cx);
        } else {
            cx.notify();
        }
    }

    fn strip_release(&mut self, cx: &mut Context<Self>) {
        if let Some(ed) = self.editor.as_mut()
            && ed.drag.take().is_some()
        {
            cx.notify();
        }
    }

    fn render_trim(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(ed) = &self.editor else {
            return div().into_any_element();
        };
        let ready = self.is_ready() && ed.trim.is_some();
        let loaded = ed.strip.iter().all(Option::is_some);
        let (a, b) = ed.trim.as_ref().map_or((0.0, 1.0), |t| t.fractions());
        let busy = self.job.is_some();
        // (start, end, active, movable) of each kept part.
        let seg_fracs: Vec<(f32, f32, bool, bool)> = ed.trim.as_ref().map_or_else(Vec::new, |t| {
            (0..t.segments().len())
                .map(|ix| {
                    let (sa, sb) = t.segment_fractions(ix);
                    (sa, sb, ix == t.active_index(), t.can_move(ix))
                })
                .collect()
        });
        let removable = seg_fracs.len() >= 2 && !busy;
        let mut gaps: Vec<(f32, f32)> = Vec::new();
        let mut cursor = 0.0_f32;
        for &(sa, sb, _, _) in &seg_fracs {
            if sa > cursor {
                gaps.push((cursor, sa));
            }
            cursor = cursor.max(sb);
        }
        if cursor < 1.0 {
            gaps.push((cursor, 1.0));
        }
        let playhead = edit::fraction(self.position, self.duration());
        let bounds = self.strip_bounds.clone();
        let dragging = ed.drag.is_some();
        let moving = match ed.drag {
            Some(DragMode::MoveSegment(ix)) => Some(ix),
            _ => None,
        };
        let this = cx.entity().downgrade();
        let signal = look.c(|p| p.signal);
        let dim = look.c(|p| p.panel).opacity(DIM_OUTSIDE);
        let frames = ed.strip.iter().enumerate().map(|(n, slot)| {
            let cell = div()
                .id(("strip-frame", n))
                .flex_1()
                .h_full()
                .overflow_hidden()
                .bg(look.c(|p| p.stage));
            match slot {
                Some(Ok(path)) => {
                    cell.child(img(path.clone()).size_full().object_fit(ObjectFit::Cover))
                }
                Some(Err(_)) => cell,
                None => cell.bg(look.c(|p| p.hover)),
            }
        });
        let handle = |id: &'static str, left: bool| {
            let grip = div()
                .w(size::HAIRLINE)
                .h(size::GRIP_H)
                .bg(look.c(|p| p.stage));
            let hovered = self.handle_hover == Some(left);
            let on_hover = cx.listener(move |this, on: &bool, _, cx| {
                let next = on.then_some(left);
                if *on || this.handle_hover == Some(left) {
                    this.handle_hover = next;
                    cx.notify();
                }
            });
            let block = Eased::new(("handle-hover", left as usize), hovered, move |t| {
                div()
                    .id(if left {
                        "handle-in-grip"
                    } else {
                        "handle-out-grip"
                    })
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(size::HANDLE_W)
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_hover(on_hover)
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(signal.opacity(1.0 - (1.0 - HANDLE_HOVER) * t))
                    .child(grip)
                    .map(|b| {
                        if left {
                            b.right_0().rounded_l(size::RADIUS)
                        } else {
                            b.left_0().rounded_r(size::RADIUS)
                        }
                    })
                    .into_any_element()
            });
            // A zero-width anchor at the mark. In hangs to its left, Out
            // to its right, so neither covers the range.
            div()
                .id(id)
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(if left { a } else { b }))
                .w(Pixels::ZERO)
                .child(block)
        };
        // A kept part: its four edges (every part shows where it starts
        // and ends), the grab cursor when it can slide, and
        // a delete button on hover.
        let part = |ix: usize, (sa, sb, active, movable): (f32, f32, bool, bool)| {
            let edge = if active { signal } else { signal.opacity(0.8) };
            let hovered = self.segment_hover == Some(ix);
            let line = || div().absolute().bg(edge);
            let across = || line().left_0().right_0().h(size::RANGE_EDGE);
            let down = || line().top_0().bottom_0().w(size::RANGE_EDGE);
            div()
                .id(("segment", ix))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(sa))
                .w(relative((sb - sa).max(0.0)))
                .when(movable && !busy, |el| {
                    el.cursor(if moving == Some(ix) {
                        CursorStyle::ClosedHand
                    } else {
                        CursorStyle::OpenHand
                    })
                })
                .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                    if *on || this.segment_hover == Some(ix) {
                        this.segment_hover = on.then_some(ix);
                        cx.notify();
                    }
                }))
                .child(across().top_0())
                .child(across().bottom_0())
                .child(down().left_0())
                .child(down().right_0())
                .when(hovered && removable, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(space::XS)
                            .right(space::XS)
                            // The press must not grab the part under it.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                Button::new(("remove-segment", ix))
                                    .small()
                                    .icon(IconName::Close)
                                    .tooltip(t("Remove this part from the export"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_trim_segment(ix, cx)
                                    })),
                            ),
                    )
                })
                .test_support()
        };
        let track = div()
            .relative()
            .size_full()
            .child(
                canvas(
                    move |bnd, _, _| bounds.set(bnd),
                    move |_, _, window, _| {
                        // While a handle is dragged, the window gets the
                        // pointer, so the drag goes on outside the strip.
                        if !dragging {
                            return;
                        }
                        let moved = this.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if phase.bubble() && ev.pressed_button == Some(MouseButton::Left) {
                                let _ = moved.update(cx, |t, cx| t.strip_move(ev.position.x, cx));
                            }
                        });
                        let released = this.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase.bubble() {
                                let _ = released.update(cx, |t, cx| t.strip_release(cx));
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(reveal(
                h_flex().size_full().children(frames),
                (
                    "strip-frames",
                    (self.editor_seq * 2 + u64::from(loaded)) as usize,
                ),
                cx,
            ))
            .when(ready, |el| {
                el.children(gaps.into_iter().map(|(ga, gb)| {
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(ga))
                        .w(relative((gb - ga).max(0.0)))
                        .bg(dim)
                }))
                .children(seg_fracs.iter().enumerate().map(|(ix, &f)| part(ix, f)))
                .child(
                    div()
                        .id("strip-playhead")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(playhead))
                        .w(size::STRIP_PLAYHEAD_W)
                        .bg(signal),
                )
                .child(handle("handle-in", true))
                .child(handle("handle-out", false))
            });
        let strip = div()
            .id("strip")
            .h(size::STRIP)
            .px(size::HANDLE_W)
            .when(ready, |el| {
                el.cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            this.strip_press(ev.position.x, false, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        if ev.pressed_button == Some(MouseButton::Left)
                            && this.editor.as_ref().is_some_and(|e| e.drag.is_some())
                        {
                            this.strip_move(ev.position.x, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.strip_release(cx)),
                    )
            })
            .child(track)
            .test_support();
        v_flex()
            .id("trim-body")
            .size_full()
            .justify_center()
            .px(space::LG)
            .py(space::SM)
            .gap(space::XS)
            .child(self.render_ruler(playhead, ready, look, cx))
            .child(strip)
            .into_any_element()
    }

    /// Time labels over the strip at each major tick. The ruler is the
    /// scrub bar: a press or a drag moves the playhead.
    fn render_ruler(
        &self,
        playhead: f32,
        ready: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let duration = self.duration();
        let secs = duration.as_secs_f32();
        let (major, _) = tick_steps(duration);
        let labels: Vec<(f32, String)> = if secs > 0.0 {
            let count = (secs / major).floor() as u32;
            // A label at the right end would hang out of the deck.
            (0..=count)
                .map(|n| n as f32 * major)
                .filter(|t| t / secs < 0.95)
                .map(|t| (t / secs, format_duration(Duration::from_secs_f32(t))))
                .collect()
        } else {
            Vec::new()
        };
        div()
            .id("scrub")
            .h(size::RULER)
            .mx(size::HANDLE_W)
            .relative()
            .when(ready, |el| {
                el.cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            this.strip_press(ev.position.x, true, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        if ev.pressed_button == Some(MouseButton::Left)
                            && this.editor.as_ref().is_some_and(|e| e.drag.is_some())
                        {
                            this.strip_move(ev.position.x, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.strip_release(cx)),
                    )
            })
            .children(labels.into_iter().map(|(at, label)| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(at))
                    .flex()
                    .items_end()
                    .gap(space::XXS)
                    .child(div().w(size::HAIRLINE).h_full().bg(look.c(|p| p.tick)))
                    .child(
                        div()
                            .font_features(crate::fonts::tnum())
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(label),
                    )
            }))
            // The playhead runs on into the strip below.
            .when(ready, |el| {
                el.child(
                    div()
                        .id("playhead")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(playhead))
                        .w(size::STRIP_PLAYHEAD_W)
                        .bg(look.c(|p| p.signal)),
                )
            })
    }

    /// The level of each audio track of the editor (in the order of the
    /// facts) from the preview player; 0 for a track it does not play.
    fn track_levels(&self) -> Vec<f32> {
        let (Some(audio), Some(ed)) = (&self.audio, &self.editor) else {
            return Vec::new();
        };
        let Load::Ready(facts) = &ed.facts else {
            return Vec::new();
        };
        let titles: Vec<&str> = facts.audio.iter().map(|t| t.title.as_str()).collect();
        let levels = audio.levels();
        let mut out = vec![0.0; facts.audio.len()];
        for (n, ix) in playback::select_tracks(&titles).into_iter().enumerate() {
            if let Some(slot) = out.get_mut(ix) {
                *slot = levels.get(n).copied().unwrap_or(0.0);
            }
        }
        out
    }

    fn render_audio(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(ed) = &self.editor else {
            return div().into_any_element();
        };
        let center = || {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
        };
        let facts = match &ed.facts {
            Load::Loading => {
                return center()
                    .id("audio-loading")
                    .child(Spinner::new().color(look.c(|p| p.text_muted)))
                    .into_any_element();
            }
            Load::Failed(e) => {
                return center()
                    .id("audio-error")
                    .text_color(look.c(|p| p.danger_text))
                    .child(tf(
                        "Cannot read the audio tracks: {0}. Save cannot mix them.",
                        &[&e],
                    ))
                    .into_any_element();
            }
            Load::Ready(facts) => facts,
        };
        if facts.audio.is_empty() {
            return center()
                .id("audio-empty")
                .child(t("This clip has no audio tracks."))
                .test_support()
                .into_any_element();
        }
        let busy = self.job.is_some();
        let levels = self.track_levels();
        // A mixer: one vertical strip per track, side by side. From the
        // top: the activity dot and the level, the fader, mute, the name,
        // Always mute.
        let strips = facts.audio.iter().enumerate().map(|(ix, track)| {
            let mix = ed.mix.get(ix).copied().unwrap_or_default();
            let alt = (ix < MUTE_KEYS).then_some(ix + 1);
            let (tip, icon) = match (mix.muted, alt) {
                (true, Some(n)) => (tf("Unmute {0} (Alt+{1})", &[&track.title, &n]), VOLUME_X),
                (true, None) => (tf("Unmute {0}", &[&track.title]), VOLUME_X),
                (false, Some(n)) => (tf("Mute {0} (Alt+{1})", &[&track.title, &n]), VOLUME_ON),
                (false, None) => (tf("Mute {0}", &[&track.title]), VOLUME_ON),
            };
            let readout = if mix.output_gain() == 0.0 {
                t("Muted").to_string()
            } else {
                format!("{:.0} %", mix.gain * 100.0)
            };
            let name_color = if mix.muted {
                look.c(|p| p.text_muted)
            } else {
                look.c(|p| p.text)
            };
            v_flex()
                .id(("strip", ix))
                .min_w(size::STRIP_W)
                .h_full()
                .items_center()
                .gap(space::SM)
                .px(space::SM)
                .py(space::SM)
                .when(ix > 0, |el| {
                    el.border_l_1().border_color(look.c(|p| p.border))
                })
                .child({
                    let live = !mix.muted && levels.get(ix).is_some_and(|l| *l >= ACTIVE_RMS);
                    h_flex()
                        .gap(space::XS)
                        .child(
                            dot(if live {
                                look.c(|p| p.signal)
                            } else {
                                look.c(|p| p.border)
                            })
                            .id(("activity", ix))
                            .test_support(),
                        )
                        .child(
                            div()
                                .font_features(crate::fonts::tnum())
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text_muted))
                                .whitespace_nowrap()
                                .child(readout),
                        )
                })
                .when_some(ed.sliders.get(ix), |el, slider| {
                    el.child(
                        div().flex_1().min_h_0().flex().justify_center().child(
                            Slider::new(slider)
                                .vertical()
                                .h_full()
                                .disabled(mix.muted || busy)
                                .accessibility_label(tf("{0} volume", &[&track.title])),
                        ),
                    )
                })
                .child(
                    // The icon fades in when it changes (Reveal).
                    Button::new(("mute", ix))
                        .ghost()
                        .w(size::TARGET)
                        .h(size::TARGET)
                        .child(reveal(
                            Icon::empty().path(icon).w(size::ICON).h(size::ICON),
                            ("mute-icon", ix * 2 + usize::from(mix.muted)),
                            cx,
                        ))
                        .accessibility_label(tf("Mute {0}", &[&track.title]))
                        .tooltip(tip)
                        .selected(mix.muted)
                        .toggled(mix.muted)
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_mute(ix, cx))),
                )
                .child(
                    // A long app name wraps; it is never cut.
                    div()
                        .w_full()
                        .text_center()
                        .text_size(text::BODY)
                        .text_color(name_color)
                        .child(track.title.clone()),
                )
                .child({
                    let always = self.is_default_muted(&track.title);
                    let title = track.title.clone();
                    Button::new(("auto-mute", ix))
                        .outline()
                        .small()
                        .selected(always)
                        .toggled(always)
                        .when(always, |b| b.bg(look.c(|p| p.selected)))
                        .when(!busy, |b| {
                            b.text_color(if always {
                                look.c(|p| p.text)
                            } else {
                                look.c(|p| p.text_muted)
                            })
                        })
                        .label(if always {
                            t("Auto-muted")
                        } else {
                            t("Always mute")
                        })
                        .tooltip(if always {
                            tf("Stop auto-muting {0} on new clips", &[&track.title])
                        } else {
                            tf(
                                "Always mute {0} by default when opening clips",
                                &[&track.title],
                            )
                        })
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let will_mute = !this.is_default_muted(&title);
                            if will_mute
                                && this
                                    .editor
                                    .as_ref()
                                    .and_then(|e| e.mix.get(ix))
                                    .is_some_and(|m| !m.muted)
                            {
                                this.toggle_mute(ix, cx);
                            }
                            cx.emit(super::StageEvent::ToggleDefaultMute(title.clone()));
                        }))
                })
        });
        let count = facts.audio.len();
        reveal(
            div()
                .id("audio-lanes")
                .size_full()
                .overflow_x_scroll()
                .child(
                    // Equal strips as wide as the widest one (a long name
                    // or translation); many tracks scroll sideways.
                    div()
                        .h_full()
                        .grid()
                        .grid_cols_min_content(count as u16)
                        .children(strips),
                ),
            ("audio-lanes", self.editor_seq as usize),
            cx,
        )
    }
}
