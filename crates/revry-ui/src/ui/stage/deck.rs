//! The editor deck under the transport: the tab row, "Video & Trim" (ruler,
//! thumbnail strip, In and Out handles, output format) and "Audio" (one
//! lane per track with mute and volume).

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

use super::{Load, Stage, reveal, tick_steps};
use crate::assets::{VOLUME_ON, VOLUME_X};
use crate::edit::{self, Format, Handle};
use crate::i18n::{t, tf};
use crate::library::{format_duration, format_timecode};
use crate::tokens::{DIM_OUTSIDE, HANDLE_HOVER, Look, size, space, text};
use crate::ui::widgets::{Eased, SlideMark, choice};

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
                    .when(self.tab == DeckTab::Trim, |el| {
                        let multi = self.trim().is_some_and(|t| t.segments().len() >= 2);
                        if multi {
                            el.min_h(size::DECK_BODY)
                        } else {
                            el.h(size::DECK_BODY)
                        }
                    })
                    .when(self.tab == DeckTab::Audio, |el| el.h(size::MIXER_H))
                    .border_t_1()
                    .border_color(look.c(|p| p.border))
                    .child(reveal(
                        div().size_full().child(body),
                        ("deck-body", self.tab_seq as usize),
                        cx,
                    )),
            )
    }

    fn render_tab_row(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let right = match self.tab {
            DeckTab::Trim => self.render_marks(look, cx).into_any_element(),
            DeckTab::Audio => div()
                .text_size(text::DETAIL)
                .text_color(look.c(|p| p.text_muted))
                .child(t("The saved file gets one track that mixes the tracks at these levels. The preview plays the same mix."))
                .into_any_element(),
        };
        let tab = |id: &'static str, label: &'static str, key: &str, which: DeckTab| {
            let selected = self.tab == which;
            choice(Button::new(id).small(), selected, false, look)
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

    /// The trim readout (In, Out, length) and the format switch.
    fn render_marks(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let trim = self.trim();
        let format = self.editor.as_ref().map(|e| e.format);
        let busy = self.job.is_some() || trim.is_none();
        let pair = |id: &'static str, label: &'static str, value: String| {
            h_flex()
                .id(id)
                .gap(space::XS)
                .child(div().text_color(look.c(|p| p.text_muted)).child(label))
                .child(
                    div()
                        .font_family(look.mono_font())
                        .text_color(look.c(|p| p.text))
                        .child(value),
                )
        };
        let time =
            |value: Option<Duration>| value.map_or_else(|| "--".to_string(), format_timecode);
        let readout = h_flex()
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
            ));
        let can_split = !busy && trim.as_ref().is_some_and(|t| t.can_split_at(self.position));
        let can_reset = !busy && trim.as_ref().is_some_and(|t| !t.is_full());
        let trim_actions = h_flex()
            .gap(space::XS)
            .child(
                Button::new("split-trim")
                    .xsmall()
                    .outline()
                    .label(t("Split at playhead"))
                    .tooltip(if can_split {
                        t("Split the kept segment at the current playhead")
                    } else {
                        t("Move the playhead inside a kept segment to split it")
                    })
                    .disabled(!can_split)
                    .on_click(cx.listener(|this, _, _, cx| this.split_at_playhead(cx))),
            )
            .when(can_reset, |el| {
                el.child(
                    Button::new("reset-trim")
                        .xsmall()
                        .ghost()
                        .label(t("Reset"))
                        .tooltip(t("Reset trim to the full clip"))
                        .on_click(cx.listener(|this, _, _, cx| this.reset_trim(cx))),
                )
            });
        let segment = |f: Format| {
            choice(
                Button::new(("format", f as usize)).xsmall(),
                format == Some(f),
                busy,
                look,
            )
            .w(size::SEGMENT_W)
            .h_full()
            .label(f.label())
            .tooltip(tf("Save as {0} (F switches)", &[&f.label()]))
            .disabled(busy)
            .on_click(cx.listener(move |this, _, _, cx| this.set_format(f, cx)))
        };
        let switch = h_flex()
            .id("format-switch")
            .relative()
            .h(size::SEGMENT_H)
            .p(space::XXS)
            .bg(look.c(|p| p.canvas))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS)
            .child(
                // The thumb sits behind the segments, inside the padding.
                div().absolute().inset(space::XXS).child(SlideMark {
                    id: "format-thumb".into(),
                    at: format.map_or(0, |f| f as usize),
                    count: 2,
                    mark: div()
                        .top_0()
                        .rounded(size::RADIUS)
                        .bg(look.c(|p| p.selected))
                        .border_1()
                        .border_color(look.c(|p| p.tick))
                        .when(format.is_none(), |el| el.invisible()),
                }),
            )
            .child(segment(Format::Mkv))
            .child(segment(Format::Mp4));
        h_flex()
            .gap(space::LG)
            .child(readout)
            .child(trim_actions)
            .child(switch)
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

    /// A press on a handle grabs it where it is: the handle does not move
    /// until the pointer moves. A press elsewhere seeks.
    fn strip_press(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let at = self.strip_fraction(x);
        let width = self.strip_bounds.get().size.width.as_f32().max(1.0);
        let tolerance = size::HANDLE_HIT.as_f32() / width;
        let grabbed = self.trim().and_then(|t| {
            let handle = edit::pick_handle(&t, at, tolerance)?;
            let (a, b) = t.fractions();
            Some((handle, if handle == Handle::In { a } else { b } - at))
        });
        let duration = self.duration();
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        match grabbed {
            Some((handle, grab)) => {
                ed.drag = Some(handle);
                ed.grab = grab;
                // Repaint, so the window starts to follow the pointer.
                cx.notify();
            }
            None => {
                ed.drag = None;
                let clicked = duration.mul_f32(at.clamp(0.0, 1.0));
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
        let duration = self.duration();
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let to = match (ed.drag, ed.trim.as_mut()) {
            (Some(Handle::In), Some(trim)) => {
                trim.set_start(duration.mul_f32((at + ed.grab).clamp(0.0, 1.0)));
                trim.start()
            }
            (Some(Handle::Out), Some(trim)) => {
                trim.set_end(duration.mul_f32((at + ed.grab).clamp(0.0, 1.0)));
                trim.end()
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
        let seg_fracs: Vec<(f32, f32, bool)> = ed.trim.as_ref().map_or_else(Vec::new, |t| {
            (0..t.segments().len())
                .map(|ix| {
                    let (sa, sb) = t.segment_fractions(ix);
                    (sa, sb, ix == t.active_index())
                })
                .collect()
        });
        let mut gaps: Vec<(f32, f32)> = Vec::new();
        let mut cursor = 0.0_f32;
        for &(sa, sb, _) in &seg_fracs {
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
                .children(seg_fracs.iter().flat_map(|&(sa, sb, active)| {
                    let edge_color = if active { signal } else { signal.opacity(0.55) };
                    let width = (sb - sa).max(0.0);
                    [
                        div()
                            .absolute()
                            .top_0()
                            .left(relative(sa))
                            .w(relative(width))
                            .h(size::RANGE_EDGE)
                            .bg(edge_color),
                        div()
                            .absolute()
                            .bottom_0()
                            .left(relative(sa))
                            .w(relative(width))
                            .h(size::RANGE_EDGE)
                            .bg(edge_color),
                    ]
                }))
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
                            this.strip_press(ev.position.x, cx);
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.strip_release(cx)),
                    )
            })
            .child(track)
            .test_support();
        let busy = self.job.is_some();
        let segment_chips = ed
            .trim
            .as_ref()
            .filter(|t| t.segments().len() >= 2)
            .map(|trim| {
                let active_ix = trim.active_index();
                h_flex()
                    .id("trim-segments")
                    .flex_wrap()
                    .gap(space::XS)
                    .pt(space::XS)
                    .px(size::HANDLE_W)
                    .children(trim.segments().iter().enumerate().map(|(ix, seg)| {
                        let active = ix == active_ix;
                        let look = *look;
                        let select = Button::new(("select-segment", ix))
                            .ghost()
                            .xsmall()
                            .label(tf(
                                "Part {0} · {1}–{2}",
                                &[
                                    &(ix + 1),
                                    &format_duration(seg.start),
                                    &format_duration(seg.end),
                                ],
                            ))
                            .tooltip(t("Select this kept segment to edit its In and Out points"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.select_trim_segment(ix, cx)),
                            );
                        let remove = Button::new(("remove-segment", ix))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip(t("Remove this segment from the exported clip"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.remove_trim_segment(ix, cx)),
                            );
                        // The active border and fill ease in and out.
                        Eased::new(("trim-segment-active", ix), active, move |t| {
                            h_flex()
                                .id(("trim-segment", ix))
                                .gap(space::XXS)
                                .pl(space::XS)
                                .pr(space::XXS)
                                .h(size::SEGMENT_H)
                                .border_1()
                                .border_color(Look::mix(look.c(|p| p.border), signal, t))
                                .rounded(size::RADIUS)
                                .bg(Look::mix(look.c(|p| p.canvas), look.c(|p| p.selected), t))
                                .child(select)
                                .child(remove)
                                .test_support()
                                .into_any_element()
                        })
                        .into_any_element()
                    }))
            });
        v_flex()
            .id("trim-body")
            .size_full()
            .justify_center()
            .px(space::LG)
            .py(space::SM)
            .gap(space::XS)
            .child(self.render_ruler(look))
            .child(strip)
            .children(segment_chips)
            .into_any_element()
    }

    /// Time labels over the strip at each major tick.
    fn render_ruler(&self, look: &Look) -> impl IntoElement {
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
            .h(size::RULER)
            .mx(size::HANDLE_W)
            .relative()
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
                            .font_family(look.mono_font())
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(label),
                    )
            }))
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
        // A mixer: one vertical strip per track, side by side. From the
        // top: the level, the fader, mute, the name, Always mute.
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
                .child(
                    div()
                        .font_family(look.mono_font())
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.text_muted))
                        .whitespace_nowrap()
                        .child(readout),
                )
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
                        .xsmall()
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
