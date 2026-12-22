//! The timeline under the transport: the time ruler and the filmstrip
//! with the kept parts, the accent In and Out handles, the playhead and
//! the audio waveform along the bottom.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ffmpeg_next as ff;
use gpui_kit::TestSupportExt;
use gpui_kit::component::button::Button;
use gpui_kit::component::{IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, CursorStyle, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, Rems,
    StatefulInteractiveElement, Styled, StyledImage, canvas, div, img, relative, rems,
};

use super::{LivePart, Stage, reveal, tick_steps};
use crate::edit::{self, DragMode, Handle};
use crate::i18n::t;
use crate::library::format_duration;
use crate::tokens::{DIM_OUTSIDE, HANDLE_HOVER, Look, size, space, text};
use crate::ui::widgets::Eased;

/// Pointer travel in pixels before a press on a kept part slides it.
const MOVE_SLOP: f32 = 3.0;
/// Filmstrip height bounds. On tall windows the 16:9 picture cap leaves room
/// below the video, which goes to a taller filmstrip and waveform instead of
/// letterbox bars.
const FILMSTRIP_MIN: Rems = rems(4.5);
const FILMSTRIP_MAX: Rems = rems(9.0);
/// Approximate vertical chrome around the picture and filmstrip (top bar,
/// scrubber, transport row, ruler and timeline padding).
const CHROME_H: Rems = rems(9.5);
/// Bars of the waveform.
pub(super) const WAVE_BARS: usize = 200;
/// Share of the filmstrip height the loudest bar takes.
const WAVE_HEIGHT: f32 = 0.35;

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
        window: &gpui_kit::gpui::Window,
        picture_max_h: Pixels,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rem = window.rem_size().as_f32();
        let avail = window.viewport_size().height.as_f32() - CHROME_H.0 * rem;
        let leftover = avail - picture_max_h.as_f32();
        let strip_h = gpui_kit::px(leftover.clamp(FILMSTRIP_MIN.0 * rem, FILMSTRIP_MAX.0 * rem));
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
        // The waveform: one bar per slice, from the bottom up.
        let wave = (!ed.wave.is_empty()).then(|| {
            let bar = look.c(|p| p.on_stage).opacity(0.45);
            h_flex()
                .id("waveform")
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(relative(WAVE_HEIGHT))
                .items_end()
                .children(
                    ed.wave
                        .iter()
                        .map(move |&v| div().flex_1().h(relative(v.clamp(0.02, 1.0))).bg(bar)),
                )
        });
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
                .left(relative(if left { a } else { b }))
                .w(Pixels::ZERO)
                .child(block)
        };
        // A kept part: its four accent edges (every part shows where it
        // starts and ends), the grab cursor when it can slide, and a
        // delete button on hover when 2+ parts exist.
        let part = |ix: usize, (sa, sb, active, movable): (f32, f32, bool, bool)| {
            let edge = if active { accent } else { accent.opacity(0.7) };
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
                                    .xsmall()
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
                h_flex().size_full().children(frames),
                (
                    "strip-frames",
                    (self.editor_seq * 2 + u64::from(loaded)) as usize,
                ),
                cx,
            ))
            .children(wave)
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
                .child(self.live_view(LivePart::StripPlayhead))
                .child(handle("handle-in", true))
                .child(handle("handle-out", false))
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
            .child(strip)
            .into_any_element()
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
            // Subtle timeline markers: the markers of the clip, or derived
            // audio spikes from the waveform.
            .children(self.timeline_markers().into_iter().map(|at| {
                div()
                    .absolute()
                    .bottom_0()
                    .left(relative(at))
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

    /// Normalized `0.0..=1.0` marker positions for the timeline ruler: the
    /// markers of the clip, otherwise clear audio spikes from `ed.wave`.
    fn timeline_markers(&self) -> Vec<f32> {
        if !self.markers().is_empty() {
            let duration = self.duration();
            return (self.markers().iter())
                .map(|m| edit::fraction(*m, duration))
                .collect();
        }
        self.editor
            .as_ref()
            .map_or_else(Vec::new, |ed| audio_spikes(&ed.wave))
    }
}

/// Find up to 6 clear audio spikes (normalized `0.0..1.0` positions) from a
/// clip's waveform peaks. Ignores flat or quiet audio so the ruler stays clean.
fn audio_spikes(wave: &[f32]) -> Vec<f32> {
    if wave.len() < 10 {
        return Vec::new();
    }
    let mut sorted: Vec<f32> = wave.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return Vec::new();
    }
    sorted.sort_by(f32::total_cmp);
    let median = sorted[sorted.len() / 2];
    let threshold = (median * 2.0).max(0.72);
    let mut peaks: Vec<(usize, f32)> = wave
        .iter()
        .enumerate()
        .filter(|&(i, &v)| {
            v >= threshold
                && (i == 0 || v >= wave[i - 1])
                && (i + 1 == wave.len() || v >= wave[i + 1])
        })
        .map(|(i, &v)| (i, v))
        .collect();
    peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
    let min_gap = (wave.len() / 20).max(1);
    let mut chosen: Vec<usize> = Vec::new();
    for (idx, _) in peaks {
        if chosen.iter().all(|&c| c.abs_diff(idx) >= min_gap) {
            chosen.push(idx);
            if chosen.len() == 6 {
                break;
            }
        }
    }
    chosen.sort_unstable();
    let denom = (wave.len() - 1) as f32;
    chosen.into_iter().map(|i| i as f32 / denom).collect()
}

/// Peak level (0 to 1) of the main audio stream in `buckets` equal slices
/// of the clip, for the waveform. Empty without audio, on an error or on
/// `cancel`. It decodes the whole stream, so it runs off the UI thread.
pub(super) fn peaks(path: &Path, buckets: usize, cancel: &AtomicBool) -> Vec<f32> {
    let read = || -> Result<Vec<f32>, ff::Error> {
        crate::media::init();
        let mut ictx = nyxov_encode::open_local(path)?;
        // The container duration is in microseconds.
        let secs = ictx.duration().max(0) as f64 / 1e6;
        let (index, tb, start, mut dec) = {
            let s = ictx
                .streams()
                .best(ff::media::Type::Audio)
                .ok_or(ff::Error::StreamNotFound)?;
            let dec = ff::codec::context::Context::from_parameters(s.parameters())?
                .decoder()
                .audio()?;
            (
                s.index(),
                f64::from(s.time_base()),
                s.start_time().max(0),
                dec,
            )
        };
        if secs <= 0.0 || buckets == 0 {
            return Ok(Vec::new());
        }
        let mut out = vec![0.0_f32; buckets];
        let mut frame = ff::frame::Audio::empty();
        let mut drain = |dec: &mut ff::decoder::Audio, out: &mut [f32]| {
            while dec.receive_frame(&mut frame).is_ok() {
                // Planar audio has one plane per channel (Opus decodes to FLTP).
                let planes = 0..frame.planes();
                let peak = match frame.format() {
                    ff::format::Sample::F32(_) => planes
                        .flat_map(|p| frame.plane::<f32>(p).iter())
                        .fold(0.0_f32, |m, v| m.max(v.abs())),
                    ff::format::Sample::I16(_) => planes
                        .flat_map(|p| frame.plane::<i16>(p).iter())
                        .fold(0.0_f32, |m, v| m.max(f32::from(*v).abs() / 32768.0)),
                    _ => continue,
                };
                let ts = frame.timestamp().or(frame.pts()).unwrap_or(start);
                let at = ts.saturating_sub(start).max(0) as f64 * tb / secs;
                let slot = ((at * buckets as f64) as usize).min(buckets - 1);
                out[slot] = out[slot].max(peak.min(1.0));
            }
        };
        for (s, packet) in ictx.packets() {
            if cancel.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            if s.index() == index && dec.send_packet(&packet).is_ok() {
                drain(&mut dec, &mut out);
            }
        }
        if dec.send_eof().is_ok() {
            drain(&mut dec, &mut out);
        }
        Ok(out)
    };
    read().unwrap_or_default()
}
