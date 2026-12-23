//! The timeline under the transport: the time ruler and the filmstrip
//! with the kept parts, the accent In and Out handles, the playhead and
//! the audio waveform under the pictures.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::ui::button::Button;
use ffmpeg_next as ff;
use gpui_kit::TestSupportExt;
use gpui_kit::component::{IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, Context, CursorStyle, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels,
    StatefulInteractiveElement, Styled, StyledImage, Window, canvas, div, fill, img, point, px,
    relative,
};

use super::effects::{duration_to_ns, ns_to_duration};
use super::{LivePart, Stage, reveal, tick_steps};
use crate::edit::{self, DragMode, Handle};
use crate::i18n::tf;
use crate::library::format_duration;
use crate::tokens::{DIM_OUTSIDE, HANDLE_HOVER, Look, size, space, text};
use crate::ui::widgets::{Eased, Glide};

/// Pointer travel in pixels before a press on a kept part slides it.
const MOVE_SLOP: f32 = 3.0;
/// Loudness values of a clip: enough for a bar every `WAVE_STEP` on a 4K
/// screen.
pub(super) const WAVE_VALUES: usize = 1200;
/// Width of a waveform bar with its gap.
const WAVE_STEP: Pixels = px(3.);
/// Sample frames that are measured together (0.7 ms at 48 kHz).
const WAVE_CHUNK: usize = 32;
/// The bars are relative to the loudest part, but near silence (-50 dB) is
/// not blown up.
const WAVE_FLOOR: f64 = 0.003;

impl Stage {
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
        let busy = self.clip_job().is_some();
        let grabbed = self.trim().filter(|_| !ruler && !busy).and_then(|t| {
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
                ed.begin_gesture();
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
            (Some(DragMode::Censor(ix, edge)), _) => {
                let Some(c) = ed.effects.censors.get_mut(ix) else {
                    return;
                };
                if (at - ed.press).abs() * width < MOVE_SLOP {
                    return;
                }
                match edge {
                    Some(edge) => {
                        // An end stops at the other one here.
                        let least = edit::MIN_CENSOR_LEN;
                        let (from, to) = (ns_to_duration(c.start_ns), ns_to_duration(c.end_ns));
                        let target = match edge {
                            Handle::In => target.min(to.saturating_sub(least)),
                            Handle::Out => target.max(from + least),
                        };
                        edit::set_censor_end(c, edge == Handle::In, target, duration);
                        target.min(duration)
                    }
                    None => {
                        let len = c.end_ns - c.start_ns;
                        let last = duration_to_ns(duration) - len;
                        c.start_ns = duration_to_ns(target).clamp(0, last.max(0));
                        c.end_ns = c.start_ns + len;
                        ns_to_duration(c.start_ns)
                    }
                }
            }
            _ => duration.mul_f32(at.clamp(0.0, 1.0)),
        };
        // The picture follows the handle. Skip seeks under one frame at
        // 60 fps.
        if to.abs_diff(self.position) >= Duration::from_millis(16) {
            self.seek_scrub(to, cx);
        } else {
            cx.notify();
        }
    }

    /// A press on the bar of a censor box: `edge` is the end it takes.
    fn censor_press(&mut self, ix: usize, edge: Option<Handle>, x: Pixels, cx: &mut Context<Self>) {
        let at = self.strip_fraction(x);
        let duration = self.duration();
        self.select_censor(ix, cx);
        let Some(ed) = self.editable() else {
            return;
        };
        let Some(c) = ed.effects.censors.get(ix) else {
            return;
        };
        let from = match edge {
            Some(Handle::Out) => c.end_ns,
            _ => c.start_ns,
        };
        ed.grab = edit::fraction(ns_to_duration(from), duration) - at;
        ed.press = at;
        ed.drag = Some(DragMode::Censor(ix, edge));
        ed.begin_gesture();
        cx.notify();
    }

    fn on_censor_press(
        ix: usize,
        edge: Option<Handle>,
        cx: &Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static + use<> {
        let this = cx.entity();
        move |ev: &MouseDownEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
            this.update(cx, |this, cx| {
                this.censor_press(ix, edge, ev.position.x, cx)
            });
        }
    }

    /// The height of the row of the censor boxes: none without a box.
    pub(super) fn censor_lane_h(&self, rem: Pixels) -> Pixels {
        match &self.editor {
            Some(ed) if !ed.effects.censors.is_empty() => {
                let rows = edit::censor_rows(&ed.effects.censors).1;
                (size::CENSOR_LANE + space::XXS).to_pixels(rem) * rows as f32
            }
            _ => Pixels::ZERO,
        }
    }

    /// When each censor box shows: a bar over the strip. Drag it to move the
    /// time, drag an end to change it.
    fn render_censor_lane(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.lane_now <= Pixels::ZERO {
            return None;
        }
        // The row opens and closes with `lane_now`. It takes back the gap
        // above it, so its height is all that it needs.
        let room = div()
            .mt(space::XXS * -1.0)
            .h(self.lane_now)
            .pt(space::XXS)
            .overflow_hidden();
        let ed = self.editor.as_ref()?;
        if ed.effects.censors.is_empty() || !self.is_ready() {
            return Some(room.into_any_element());
        }
        let duration = self.duration();
        let selected = ed.selected_censor;
        let (rows, count) = edit::censor_rows(&ed.effects.censors);
        let held = ed.drag.is_some();
        let seq = self.editor_seq as usize;
        let boxes = ed.effects.censors.len();
        let look = *look;
        let bar = |ix: usize, cx: &mut Context<Self>| {
            let c = &ed.effects.censors[ix];
            let from = edit::fraction(ns_to_duration(c.start_ns), duration);
            let to = edit::fraction(ns_to_duration(c.end_ns), duration);
            let row = rows[ix] as f32;
            let on = selected == Some(ix);
            let press = Self::on_censor_press(ix, None, cx);
            let press_in = Self::on_censor_press(ix, Some(Handle::In), cx);
            let press_out = Self::on_censor_press(ix, Some(Handle::Out), cx);
            let bar = Eased::new(("censor-bar-on", ix), on, move |t| {
                // Not the accent: that is the trim under it.
                let bg = Look::mix(look.c(|p| p.hover), look.c(|p| p.text), t);
                let fg = Look::mix(look.c(|p| p.text), look.c(|p| p.canvas), t);
                let grip = |id: &'static str| {
                    div()
                        .id((id, ix))
                        .flex_shrink_0()
                        .w(px(8.))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .child(div().w(size::HAIRLINE).h(px(8.)).bg(fg))
                };
                div()
                    .id(("censor-bar", ix))
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .overflow_hidden()
                    .rounded(size::RADIUS_SM)
                    .bg(bg)
                    .border_1()
                    .border_color(Look::mix(look.c(|p| p.border), bg, t))
                    .text_size(text::DETAIL)
                    .text_color(fg)
                    .cursor(CursorStyle::OpenHand)
                    .on_mouse_down(MouseButton::Left, press)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(crate::i18n::t(
                            "Censor box: drag to move its time, drag an end to change it",
                        ))
                        .build(window, cx)
                    })
                    .child(
                        grip("censor-bar-in")
                            .on_mouse_down(MouseButton::Left, press_in)
                            .test_support(),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .line_height(relative(1.))
                            .child(tf("Box {0}", &[&(ix + 1)])),
                    )
                    .child(
                        grip("censor-bar-out")
                            .on_mouse_down(MouseButton::Left, press_out)
                            .test_support(),
                    )
                    .test_support()
                    .into_any_element()
            });
            // Another number of boxes gives other places: no way between them.
            let id = ("censor-bar-at", (seq * 64 + boxes) * 64 + ix);
            Glide::new(id, [from, to, row], held, move |at| {
                div()
                    .absolute()
                    .top((size::CENSOR_LANE + space::XXS) * at[2])
                    .h(size::CENSOR_LANE)
                    .left(relative(at[0]))
                    .w(relative((at[1] - at[0]).max(0.0)))
                    // A short time still has both ends to take.
                    .min_w(px(20.))
                    .child(bar)
                    .into_any_element()
            })
        };
        // The selected box lies on top of the others.
        let mut order: Vec<usize> = (0..ed.effects.censors.len()).collect();
        order.sort_by_key(|ix| selected == Some(*ix));
        let bars: Vec<_> = order.into_iter().map(|ix| bar(ix, cx)).collect();
        let lane = div()
            .id("censor-lane")
            .relative()
            .h((size::CENSOR_LANE + space::XXS) * count as f32 - space::XXS)
            .mx(size::HANDLE_W)
            .children(bars);
        Some(room.child(lane).into_any_element())
    }

    /// The drag ends. A changed trim goes on the Undo list.
    fn strip_release(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        if ed.drag.take().is_none() {
            return;
        }
        ed.end_gesture();
        // The release may be off the strip: a move over it shows the time
        // again.
        self.scrub_hover = None;
        self.seek(self.position, cx);
    }

    pub(super) fn render_timeline(
        &self,
        wave_h: Pixels,
        rem: Pixels,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(ed) = &self.editor else {
            return div().into_any_element();
        };
        let ready = self.is_ready() && ed.trim.is_some();
        let loaded = ed.strip.iter().all(Option::is_some);
        let (a, b) = ed.trim.as_ref().map_or((0.0, 1.0), |t| t.fractions());
        let busy = self.clip_job().is_some();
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
        let bounds = self.strip_bounds.clone();
        let dragging = ed.drag.is_some();
        let moving = match ed.drag {
            Some(DragMode::MoveSegment(ix)) => Some(ix),
            _ => None,
        };
        let this = cx.entity().downgrade();
        let accent = look.accent();
        let dim = look.c(|p| p.canvas).opacity(DIM_OUTSIDE);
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
        // Without sound the pictures take the place of the waveform.
        let sound = self.sound;
        // Spare height of the window goes to the waveform.
        let extra = if sound {
            wave_h - size::WAVE.to_pixels(rem)
        } else {
            Pixels::ZERO
        };
        let strip_h = size::STRIP.to_pixels(rem) + extra;
        let handle = |id: &'static str, left: bool| {
            let grip = div().w(size::HAIRLINE).h(size::GRIP_H).bg(look.on_accent());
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
                    .bg(accent.opacity(1.0 - (1.0 - HANDLE_HOVER) * t))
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
                .w(Pixels::ZERO)
                .child(block)
        };
        // A kept part: its four accent edges (every part shows where it
        // starts and ends), the grab cursor when it can slide, and a
        // delete button on hover when 2+ parts exist.
        let part = |ix: usize, active: bool, movable: bool| {
            let edge = if active { accent } else { accent.opacity(0.7) };
            let hovered = self.segment_hover == Some(ix);
            let remove =
                cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_trim_segment(ix, cx));
            let line = || div().absolute().bg(edge);
            let across = || line().left_0().right_0().h(size::RANGE_EDGE);
            let down = || line().top_0().bottom_0().w(size::RANGE_EDGE);
            div()
                .id(("segment", ix))
                .absolute()
                .top_0()
                .bottom_0()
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
                .child(Eased::new(
                    ("remove-segment-shown", ix),
                    hovered && removable,
                    move |t| {
                        if t == 0.0 && !(hovered && removable) {
                            return div().absolute().into_any_element();
                        }
                        div()
                            .absolute()
                            .top(space::XS)
                            .right(space::XS)
                            .opacity(t)
                            // The press must not grab the part under it.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                Button::new(("remove-segment", ix))
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .tooltip(crate::i18n::t("Remove this part"))
                                    .on_click(remove),
                            )
                            .into_any_element()
                    },
                ))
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
                            if !phase.bubble() {
                                return;
                            }
                            let _ = moved.update(cx, |t, cx| {
                                if ev.pressed_button == Some(MouseButton::Left) {
                                    t.strip_move(ev.position.x, cx);
                                } else {
                                    // The release happened outside the window.
                                    t.strip_release(cx);
                                }
                            });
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
                h_flex()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .bottom(if sound { wave_h } else { Pixels::ZERO })
                    .children(frames),
                (
                    "strip-frames",
                    (self.editor_seq * 2 + u64::from(loaded)) as usize,
                ),
                cx,
            ))
            .children(sound.then(|| self.render_wave(wave_h, look, cx)))
            .when(ready, |el| {
                // In, Out, Undo and Reset move the parts and the handles; a
                // drag has them under the pointer. A split or a removed part
                // makes other parts: no way between them.
                let id = ("trim-at", self.editor_seq as usize * 1000 + seg_fracs.len());
                let mut to = vec![a, b];
                to.extend(seg_fracs.iter().flat_map(|s| [s.0, s.1]));
                let parts: Vec<_> = (seg_fracs.iter().enumerate())
                    .map(|(ix, s)| part(ix, s.2, s.3))
                    .collect();
                let playhead = self.live_view(LivePart::StripPlayhead);
                let (left, right) = (handle("handle-in", true), handle("handle-out", false));
                el.child(Glide::new(id, to, dragging, move |at| {
                    let (ends, segments) = at.split_at(2);
                    let segments = segments.as_chunks::<2>().0;
                    let mut gaps: Vec<(f32, f32)> = Vec::new();
                    let mut cursor = 0.0_f32;
                    for s in segments {
                        if s[0] > cursor {
                            gaps.push((cursor, s[0]));
                        }
                        cursor = cursor.max(s[1]);
                    }
                    if cursor < 1.0 {
                        gaps.push((cursor, 1.0));
                    }
                    div()
                        .absolute()
                        .inset_0()
                        .children(gaps.into_iter().map(|(ga, gb)| {
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(relative(ga))
                                .w(relative((gb - ga).max(0.0)))
                                .bg(dim)
                        }))
                        .children(parts.into_iter().zip(segments).map(|(part, s)| {
                            part.left(relative(s[0]))
                                .w(relative((s[1] - s[0]).max(0.0)))
                        }))
                        .child(playhead)
                        .child(left.left(relative(ends[0])))
                        .child(right.left(relative(ends[1])))
                        .into_any_element()
                }))
            });
        let strip = self
            .seek_control(div().id("strip"), look, cx)
            .rounded(size::RADIUS)
            .h(strip_h)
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
            .id("timeline")
            .flex_shrink_0()
            .px(space::MD)
            .pb(space::MD)
            .gap(space::XXS)
            .border_t_1()
            .border_color(look.c(|p| p.border))
            // The time under the pointer shows in the ruler.
            .when(ready, |el| {
                el.on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                    let at = this.strip_fraction(ev.position.x).clamp(0.0, 1.0);
                    this.scrub_hover = Some(at);
                    this.notify_part(LivePart::RulerPlayhead, cx);
                }))
                .on_hover(cx.listener(|this, on: &bool, _, cx| {
                    if !*on && this.scrub_hover.take().is_some() {
                        this.notify_part(LivePart::RulerPlayhead, cx);
                    }
                }))
            })
            .child(self.render_ruler(ready, look, cx))
            .children(self.render_censor_lane(look, cx))
            .child(strip)
            .into_any_element()
    }

    /// The loudness of the clip under the pictures, so shots and shouts show.
    fn render_wave(&self, height: Pixels, look: &Look, cx: &App) -> impl IntoElement {
        let wave = self.editor.as_ref().map(|ed| ed.wave.clone());
        let wave = wave.unwrap_or_default();
        let bar = look.c(|p| p.text).opacity(0.85);
        div()
            .id("waveform")
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .h(height)
            // The edge of a kept part covers the last pixels.
            .pb(size::RANGE_EDGE)
            .bg(look.c(|p| p.panel))
            .when(!wave.is_empty(), |el| {
                let bars = canvas(
                    |_, _, _| (),
                    move |b, (), window, _| {
                        let count = (b.size.width / WAVE_STEP) as usize;
                        for n in 0..count {
                            // The loudest value under the bar.
                            let from = n * wave.len() / count;
                            let to = ((n + 1) * wave.len() / count).max(from + 1);
                            let level = wave[from..to].iter().max().copied().unwrap_or(0);
                            let height =
                                (b.size.height * (f32::from(level) / 255.0)).max(size::HAIRLINE);
                            let at = point(b.left() + WAVE_STEP * n as f32, b.bottom() - height);
                            let size = gpui_kit::size(WAVE_STEP - size::HAIRLINE, height);
                            window.paint_quad(fill(Bounds::new(at, size), bar));
                        }
                    },
                )
                .size_full();
                el.child(reveal(
                    div().size_full().child(bars),
                    ("waveform-bars", self.editor_seq as usize),
                    cx,
                ))
            })
            .test_support()
    }

    /// Time labels and ticks over the strip. The ruler is a scrub bar too:
    /// a press or a drag moves the playhead. The playhead knob sits on it.
    fn render_ruler(&self, ready: bool, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let duration = self.duration();
        let secs = duration.as_secs_f32();
        let (major, minor) = tick_steps(duration);
        let ticks: Vec<(f32, Option<String>)> = if secs > 0.0 {
            let count = (secs / minor).floor() as u32;
            (0..=count)
                .map(|n| n as f32 * minor)
                .map(|t| {
                    // `fract` of 2.9999 is 0.9999: compare with the nearest whole step.
                    let r = t / major;
                    let is_major = (r - r.round()).abs() < 1e-3;
                    // A label at the right end would hang out of the strip.
                    let label = (is_major && t / secs < 0.95)
                        .then(|| format_duration(Duration::from_secs_f32(t)));
                    (t / secs, label)
                })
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
            .children(ticks.into_iter().map(|(at, label)| {
                let major = label.is_some();
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(at))
                    .flex()
                    .items_end()
                    .gap(space::XXS)
                    .child(
                        div()
                            .w(size::HAIRLINE)
                            .h(if major {
                                size::TICK_MAJOR
                            } else {
                                size::TICK_MINOR
                            })
                            .bg(look.c(|p| p.tick)),
                    )
                    .children(label.map(|label| {
                        div()
                            .font_features(crate::fonts::tnum())
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(label)
                    }))
            }))
            .children(self.markers().iter().map(|m| {
                div()
                    .absolute()
                    .bottom_0()
                    .left(relative(edit::fraction(*m, duration)))
                    .w(gpui_kit::gpui::px(2.0))
                    .h(size::TICK_MINOR)
                    .rounded_full()
                    .bg(look.accent())
            }))
            // The playhead runs on into the strip below.
            .when(ready, |el| {
                el.child(self.live_view(LivePart::RulerPlayhead))
            })
    }

    /// The markers of the clip (its chapters), in order.
    pub fn markers(&self) -> &[Duration] {
        match self.editor.as_ref().map(|ed| &ed.facts) {
            Some(super::Load::Ready(facts)) => &facts.markers,
            _ => &[],
        }
    }
}

/// The loudness of a clip over its length: `WAVE_VALUES` values, 255 for the
/// loudest. Empty without audio, on an error or on `cancel`. The first time
/// it decodes the whole audio, so it runs off the UI thread; then it comes
/// from the file `cache`.
pub(super) fn waveform(path: &Path, cache: &Path, cancel: &AtomicBool) -> Vec<u8> {
    if let Ok(wave) = std::fs::read(cache)
        && wave.len() == WAVE_VALUES
    {
        return wave;
    }
    let wave = loudness(path, cancel).unwrap_or_else(|e| {
        log::debug!("no waveform: {e}");
        Vec::new()
    });
    if !wave.is_empty() {
        if let Some(dir) = cache.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(cache, &wave);
    }
    wave
}

fn loudness(path: &Path, cancel: &AtomicBool) -> Result<Vec<u8>, ff::Error> {
    crate::media::init();
    let mut ictx = nyxov_encode::open_local(path)?;
    // The container duration is in microseconds.
    let secs = ictx.duration().max(0) as f64 / 1e6;
    // The mix of the tracks when there is one, else all tracks.
    let (streams, titles): (Vec<usize>, Vec<String>) = ictx
        .streams()
        .filter(|s| s.parameters().medium() == ff::media::Type::Audio)
        .map(|s| {
            let title = nyxov_encode::stream_title(&s.metadata());
            (s.index(), title.unwrap_or_default())
        })
        .unzip();
    let mixed = crate::playback::derived_all_tracks(&titles);
    let any_mix = mixed.contains(&true);
    let wanted = |index: usize| {
        let track = streams.iter().position(|s| *s == index);
        track.is_some_and(|n| mixed[n] == any_mix)
    };
    if secs <= 0.0 || streams.is_empty() {
        return Ok(Vec::new());
    }
    // Media time 0 is the start of the video stream, as in the player.
    let origin = (ictx.streams().best(ff::media::Type::Video)).map_or(0.0, |s| {
        s.start_time().max(0) as f64 * f64::from(s.time_base())
    });
    let mut decoders = Vec::new();
    for mut s in ictx.streams_mut() {
        if !wanted(s.index()) {
            // SAFETY: the stream belongs to the open input; `discard` is a
            // plain field. The demuxer can then skip its packets.
            unsafe { (*s.as_mut_ptr()).discard = ff::ffi::AVDiscard::AVDISCARD_ALL };
            continue;
        }
        let dec = ff::codec::context::Context::from_parameters(s.parameters())?
            .decoder()
            .audio()?;
        decoders.push((s.index(), f64::from(s.time_base()), dec));
    }
    let per_sec = WAVE_VALUES as f64 / secs;
    let mut energy = vec![0.0_f64; WAVE_VALUES];
    let mut frame = ff::frame::Audio::empty();
    let mut drain = |tb: f64, dec: &mut ff::decoder::Audio| {
        while dec.receive_frame(&mut frame).is_ok() {
            let Some(ts) = frame.timestamp().or(frame.pts()) else {
                continue;
            };
            let (format, rate) = (frame.format(), f64::from(frame.rate().max(1)));
            let at = ts as f64 * tb - origin;
            let packed = if frame.is_packed() {
                frame.channels()
            } else {
                1
            };
            let bytes = format.bytes() * usize::from(packed);
            // A broken file can give a frame without a format.
            if bytes == 0 {
                continue;
            }
            for plane in 0..frame.planes() {
                let data = frame.data(plane);
                let data = &data[..data.len().min(frame.samples() * bytes)];
                for (n, chunk) in data.chunks(WAVE_CHUNK * bytes).enumerate() {
                    let slot = (at + (n * WAVE_CHUNK) as f64 / rate) * per_sec;
                    if slot >= 0.0
                        && let Some(sum) = energy.get_mut(slot as usize)
                    {
                        *sum += squares(format, chunk) / rate;
                    }
                }
            }
        }
    };
    for (s, packet) in ictx.packets() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        if let Some((_, tb, dec)) = decoders.iter_mut().find(|d| d.0 == s.index())
            && dec.send_packet(&packet).is_ok()
        {
            drain(*tb, dec);
        }
    }
    for (_, tb, dec) in &mut decoders {
        if dec.send_eof().is_ok() {
            drain(*tb, dec);
        }
    }
    let rms = |sum: &f64| (sum * per_sec).sqrt();
    let loudest = energy.iter().map(rms).fold(WAVE_FLOOR, f64::max);
    // The power lifts the quiet parts a little, or only the peaks would show.
    let value = |sum: &f64| ((rms(sum) / loudest).powf(0.7) * 255.0).round() as u8;
    Ok(energy.iter().map(value).collect())
}

/// Sum of the squared samples (-1 to 1) in the raw bytes of one plane.
fn squares(format: ff::format::Sample, data: &[u8]) -> f64 {
    use ff::format::Sample;
    fn sum<const N: usize>(data: &[u8], read: impl Fn([u8; N]) -> f32) -> f64 {
        let (samples, _) = data.as_chunks::<N>();
        f64::from(samples.iter().map(|b| read(*b)).map(|v| v * v).sum::<f32>())
    }
    match format {
        Sample::F32(_) => sum(data, f32::from_ne_bytes),
        Sample::I16(_) => sum(data, |b| f32::from(i16::from_ne_bytes(b)) / 32768.0),
        Sample::I32(_) => sum(data, |b| i32::from_ne_bytes(b) as f32 / 2_147_483_648.0),
        _ => 0.0,
    }
}
