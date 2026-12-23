//! Live editor UI for VideoEffects: speed/slow-mo playback, timed censor
//! boxes (Blur / Solid / Tape) with drag/resize, and drag-to-crop/zoom.

use std::time::{Duration, Instant};

use crate::ui::button::Button;
use gpui_kit::TestSupportExt;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, Bounds, Context, CursorStyle, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels,
    Point, Role, Size, StatefulInteractiveElement, Styled, Window, canvas, div, px, relative, rems,
};
use nyxov_core::effects::{CensorRegion, CensorStyle, CropRect, DEFAULT_TAPE_RGB};

use super::inspector::section;
use super::{LivePart, Stage, reveal};
use crate::assets::{Lucide, TRASH};
use crate::edit::{
    self, CENSOR_SWATCHES, DEFAULT_CROP, MIN_EFFECT_SIZE, RectHandle, SPEED_PRESETS,
};
use crate::i18n::{t, tf};
use crate::library::format_timecode;
use crate::tokens::{Look, color, on_accent, size, space, text};
use crate::ui::widgets::{Glide, control, enter, note, pick_fill, pick_text};

/// Side of a grip of a box, and the thickness of its lines.
const GRIP: Pixels = px(16.0);
const GRIP_LINE: Pixels = px(3.0);
const SWATCH_PX: Pixels = px(18.0);
/// Height of a crop shape button, and the longer side of its mark.
const SHAPE_H: gpui_kit::Rems = rems(2.75);
const SHAPE_MARK: f32 = 16.0;
const HEX_W: gpui_kit::Rems = rems(5.5);

/// Active drag interaction inside the video preview overlay.
#[derive(Debug, Clone, Copy)]
pub(super) enum EffectsDrag {
    Censor {
        index: usize,
        handle: RectHandle,
        orig: (f32, f32, f32, f32),
        press: Point<Pixels>,
        bounds: Bounds<Pixels>,
    },
    Crop {
        handle: RectHandle,
        orig: CropRect,
        press: Point<Pixels>,
        bounds: Bounds<Pixels>,
    },
}

/// Fitted bounds of the video inside `container`, optionally adjusted for an
/// active crop rectangle (`!crop_editing`).
pub(super) fn fitted_video_bounds(
    container: Bounds<Pixels>,
    video_w: u32,
    video_h: u32,
    crop: Option<CropRect>,
) -> Bounds<Pixels> {
    if video_w == 0 || video_h == 0 {
        return container;
    }
    let size = match crop.filter(|c| !c.is_full_frame()) {
        Some(c) => Size {
            width: gpui_kit::DevicePixels(
                (video_w as f32 * c.w.clamp(0.05, 1.0)).round().max(1.0) as i32
            ),
            height: gpui_kit::DevicePixels(
                (video_h as f32 * c.h.clamp(0.05, 1.0)).round().max(1.0) as i32,
            ),
        },
        None => Size {
            width: gpui_kit::DevicePixels(video_w as i32),
            height: gpui_kit::DevicePixels(video_h as i32),
        },
    };
    let fit = ObjectFit::Contain.get_bounds(container, size);
    // The layout made the room for this shape: no bar from rounding.
    let spare = container.size - fit.size;
    if spare.width.max(spare.height) < px(2.5) {
        container
    } else {
        fit
    }
}

/// Where the shown part of a picture goes, and where the whole picture then
/// lies (the same without a crop).
pub(super) fn placed(
    container: Bounds<Pixels>,
    (video_w, video_h): (u32, u32),
    crop: Option<CropRect>,
) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let fit = fitted_video_bounds(container, video_w, video_h, crop);
    let Some(c) = crop.filter(|c| !c.is_full_frame()) else {
        return (fit, fit);
    };
    let (cw, ch) = (c.w.clamp(0.05, 1.0), c.h.clamp(0.05, 1.0));
    let whole = Bounds {
        origin: Point {
            x: fit.origin.x - fit.size.width * (c.x / cw),
            y: fit.origin.y - fit.size.height * (c.y / ch),
        },
        size: Size {
            width: fit.size.width / cw,
            height: fit.size.height / ch,
        },
    };
    (fit, whole)
}

pub(super) fn ns_to_duration(ns: i64) -> Duration {
    Duration::from_nanos(ns.max(0) as u64)
}

pub(super) fn duration_to_ns(d: Duration) -> i64 {
    i64::try_from(d.as_nanos()).unwrap_or(i64::MAX)
}

fn active_censor_rgb(style: CensorStyle) -> Option<u32> {
    match style {
        CensorStyle::Blur => None,
        CensorStyle::Solid { rgb } | CensorStyle::Tape { rgb } => Some(rgb),
    }
}

/// What the clip shows: the crop, or the whole picture.
fn room_of(crop: Option<CropRect>) -> CropRect {
    crop.filter(|c| !c.is_full_frame()).unwrap_or(CropRect {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    })
}

/// Put a box for the whole picture at the same place of `room`.
fn place(c: &mut CensorRegion, room: CropRect) {
    (c.x, c.y, c.w, c.h) = edit::into_room((c.x, c.y, c.w, c.h), room);
}

/// Nothing of the box is in the crop.
fn is_outside(c: &CensorRegion, room: CropRect) -> bool {
    c.x >= room.x + room.w || c.x + c.w <= room.x || c.y >= room.y + room.h || c.y + c.h <= room.y
}

impl Stage {
    /// Current playback speed multiplier (`1.0` when no editor or default).
    pub fn speed(&self) -> f32 {
        self.editor
            .as_ref()
            .map_or(1.0, |e| e.effects.effective_speed())
    }

    /// Active crop rectangle to apply visually in the preview (only when NOT
    /// currently editing the crop box).
    pub(super) fn preview_crop(&self) -> Option<CropRect> {
        let ed = self.editor.as_ref()?;
        if ed.crop_editing && !self.fullscreen {
            return None;
        }
        ed.effects.crop.filter(|c| !c.is_full_frame())
    }

    /// The blur boxes at the playhead.
    pub(super) fn shown_blurs(&self) -> Vec<CensorRegion> {
        let Some(ed) = &self.editor else {
            return Vec::new();
        };
        let now = duration_to_ns(self.position);
        (ed.effects.censors.iter())
            .filter(|c| c.style == CensorStyle::Blur && c.is_active(now))
            .cloned()
            .collect()
    }

    /// Bitmask/hash of which censor boxes are active at the current playhead.
    /// Zero work when no censors exist.
    pub(super) fn active_censor_signature(&self) -> u64 {
        let Some(ed) = self.editor.as_ref() else {
            return 0;
        };
        if ed.effects.censors.is_empty() {
            return 0;
        }
        let pts_ns = duration_to_ns(self.position);
        let mut sig = 0u64;
        for (i, c) in ed.effects.censors.iter().enumerate() {
            if c.is_active(pts_ns) {
                sig |= 1u64 << (i & 63);
            }
        }
        sig
    }

    /// Set playback speed multiplier (`0.25..=2.0`) and sync audio + clock.
    pub fn set_speed(&mut self, speed: f32, cx: &mut Context<Self>) {
        let clamped = edit::clamp_speed(speed);
        let now_media = self.media_now();
        if let Some(ed) = self.editable() {
            let before = ed.state();
            ed.effects.speed = clamped;
            ed.record(before);
        }
        self.apply_speed(now_media);
        cx.notify();
    }

    /// The clock goes on from `now_media`, and the sound takes the speed.
    pub(super) fn apply_speed(&mut self, now_media: Duration) {
        if self.playing {
            self.position = now_media;
            self.clock = Some((Instant::now(), now_media));
        }
        if let Some(audio) = &self.audio {
            audio.set_speed(self.speed());
        }
    }

    /// Append a new default blur censor box starting at the playhead and select it.
    pub fn add_censor(&mut self, cx: &mut Context<Self>) {
        let pos = self.position;
        let dur = self.duration();
        let Some(ed) = self.editable() else {
            return;
        };
        let before = ed.state();
        ed.crop_editing = false;
        let room = room_of(ed.effects.crop);
        let mut region = edit::new_censor_at(pos, dur);
        // Not exactly over the last one.
        let shift = (ed.effects.censors.len() % 5) as f32 * 0.05;
        region.x += shift;
        region.y += shift;
        place(&mut region, room);
        ed.effects.censors.push(region);
        ed.selected_censor = Some(ed.effects.censors.len() - 1);
        ed.record(before);
        self.sync_censor_hex_value = true;
        // The crop shows in the picture again.
        self.notify_part(LivePart::Picture, cx);
        cx.notify();
    }

    /// Bring a box that the crop hides to the middle of what shows.
    fn fetch_censor(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        let before = ed.state();
        let room = room_of(ed.effects.crop);
        let Some(c) = ed.effects.censors.get_mut(ix) else {
            return;
        };
        let (w, h) = (c.w.min(room.w), c.h.min(room.h));
        c.x = room.x + (room.w - w) / 2.0;
        c.y = room.y + (room.h - h) / 2.0;
        (c.w, c.h) = (w, h);
        ed.record(before);
        self.notify_part(LivePart::Picture, cx);
        cx.notify();
    }

    pub fn select_censor(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        if ix < ed.effects.censors.len() {
            ed.selected_censor = Some(ix);
            self.sync_censor_hex_value = true;
            cx.notify();
        }
    }

    /// Pick the box in the inspector: the playhead goes to its time.
    fn show_censor(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.select_censor(ix, cx);
        let now = duration_to_ns(self.position);
        let start = (self.editor.as_ref())
            .and_then(|e| e.effects.censors.get(ix))
            .filter(|c| !c.is_active(now))
            .map(|c| ns_to_duration(c.start_ns));
        if let Some(start) = start {
            self.seek(start, cx);
        }
    }

    /// Put a copy of the box `ix` a little lower, for the same time.
    pub fn duplicate_censor(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        let Some(mut copy) = ed.effects.censors.get(ix).cloned() else {
            return;
        };
        let before = ed.state();
        let from = (copy.x, copy.y, copy.w, copy.h);
        let room = room_of(ed.effects.crop);
        (copy.x, copy.y, copy.w, copy.h) = edit::apply_room_drag(
            from,
            RectHandle::Move,
            0.04 * room.w,
            0.04 * room.h,
            MIN_EFFECT_SIZE,
            room,
        );
        ed.effects.censors.push(copy);
        ed.selected_censor = Some(ed.effects.censors.len() - 1);
        ed.record(before);
        self.sync_censor_hex_value = true;
        self.notify_part(LivePart::Picture, cx);
        cx.notify();
    }

    /// Move the crop to the middle of the picture.
    pub fn center_crop(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        let before = ed.state();
        if let Some(c) = ed.effects.crop.as_mut() {
            c.x = (1.0 - c.w) / 2.0;
            c.y = (1.0 - c.h) / 2.0;
        }
        ed.record(before);
        self.notify_part(LivePart::Picture, cx);
        cx.notify();
    }

    pub fn remove_censor(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        if ix < ed.effects.censors.len() {
            let before = ed.state();
            ed.effects.censors.remove(ix);
            ed.selected_censor = if ed.effects.censors.is_empty() {
                None
            } else {
                Some(ix.min(ed.effects.censors.len() - 1))
            };
            ed.record(before);
            self.sync_censor_hex_value = true;
            self.notify_part(LivePart::Picture, cx);
            cx.notify();
        }
    }

    pub fn set_censor_style(&mut self, style: CensorStyle, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        let Some(ix) = ed.selected_censor else {
            return;
        };
        let before = ed.state();
        if let Some(c) = ed.effects.censors.get_mut(ix) {
            c.style = style;
            ed.record(before);
            self.sync_censor_hex_value = true;
            self.notify_part(LivePart::Picture, cx);
            cx.notify();
        }
    }

    pub fn set_censor_rgb(&mut self, rgb: u32, cx: &mut Context<Self>) {
        let rgb = rgb & 0xFFFFFF;
        let Some(ed) = self.editable() else {
            return;
        };
        let Some(ix) = ed.selected_censor else {
            return;
        };
        let before = ed.state();
        if let Some(c) = ed.effects.censors.get_mut(ix) {
            c.style = match c.style {
                CensorStyle::Tape { .. } => CensorStyle::Tape { rgb },
                _ => CensorStyle::Solid { rgb },
            };
            ed.record(before);
            self.sync_censor_hex_value = true;
            self.notify_part(LivePart::Picture, cx);
            cx.notify();
        }
    }

    /// The picked box starts (or ends) at the playhead.
    pub fn snap_censor(&mut self, start: bool, cx: &mut Context<Self>) {
        let (now, duration) = (self.position, self.duration());
        let Some(ed) = self.editable() else {
            return;
        };
        let Some(ix) = ed.selected_censor else {
            return;
        };
        let before = ed.state();
        if let Some(c) = ed.effects.censors.get_mut(ix) {
            edit::set_censor_end(c, start, now, duration);
            ed.record(before);
            self.notify_part(LivePart::Picture, cx);
            cx.notify();
        }
    }

    pub fn set_censor_whole_clip(&mut self, cx: &mut Context<Self>) {
        let end = duration_to_ns(self.duration());
        let Some(ed) = self.editable() else {
            return;
        };
        let Some(ix) = ed.selected_censor else {
            return;
        };
        let before = ed.state();
        if let Some(c) = ed.effects.censors.get_mut(ix) {
            c.start_ns = 0;
            c.end_ns = end;
            ed.record(before);
            self.notify_part(LivePart::Picture, cx);
            cx.notify();
        }
    }

    pub(super) fn notify_part(&self, part: LivePart, cx: &mut Context<Self>) {
        if let Some(view) = self.live.get(part as usize) {
            view.update(cx, |_, cx| cx.notify());
        }
    }

    pub fn toggle_crop_editing(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        let before = ed.state();
        ed.crop_editing = !ed.crop_editing;
        if ed.crop_editing && ed.effects.crop.is_none() {
            ed.effects.crop = Some(DEFAULT_CROP);
            ed.crop_shape = None;
        }
        ed.record(before);
        self.notify_part(LivePart::Picture, cx);
        cx.notify();
    }

    /// End the crop frame. False when it was not open.
    pub(super) fn end_crop_editing(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.editor.as_ref().is_some_and(|e| e.crop_editing);
        if open {
            self.toggle_crop_editing(cx);
        }
        open
    }

    fn video_size(&self) -> (u32, u32) {
        self.info.map_or((16, 9), |i| (i.width, i.height))
    }

    /// The shape the crop has and keeps. Undo can bring back another crop.
    fn crop_shape(&self) -> Option<(u32, u32)> {
        let ed = self.editor.as_ref()?;
        let (shape, crop) = (ed.crop_shape?, ed.effects.crop?);
        let want = edit::crop_shape_ratio(shape, self.video_size());
        ((crop.w / crop.h.max(0.01) / want - 1.0).abs() < 0.02).then_some(shape)
    }

    /// Open the crop frame with `shape`, as large as it fits. `None` keeps
    /// the frame and lets every side move alone.
    pub fn set_crop_shape(&mut self, shape: Option<(u32, u32)>, cx: &mut Context<Self>) {
        let video = self.video_size();
        let Some(ed) = self.editable() else {
            return;
        };
        let before = ed.state();
        ed.crop_editing = true;
        ed.crop_shape = shape;
        ed.effects.crop = Some(match shape {
            Some(shape) => {
                edit::largest_crop(edit::crop_shape_ratio(shape, video), ed.effects.crop)
            }
            None => ed.effects.crop.unwrap_or(DEFAULT_CROP),
        });
        ed.record(before);
        self.notify_part(LivePart::Picture, cx);
        cx.notify();
    }

    /// The size in pixels that the crop saves.
    fn crop_pixels(&self) -> Option<String> {
        let crop = self.editor.as_ref()?.effects.crop?;
        let (vw, vh) = self.info.map(|i| (i.width, i.height))?;
        let (_, _, w, h) = crop.to_even_pixels(vw, vh).unwrap_or((0, 0, vw, vh));
        Some(format!("{w} × {h}"))
    }

    pub fn reset_crop(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        let before = ed.state();
        ed.effects.crop = None;
        ed.crop_editing = false;
        ed.crop_shape = None;
        ed.record(before);
        self.notify_part(LivePart::Picture, cx);
        cx.notify();
    }

    pub(super) fn ensure_censor_hex_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want_rgb = self.editor.as_ref().and_then(|ed| {
            let ix = ed.selected_censor?;
            active_censor_rgb(ed.effects.censors.get(ix)?.style)
        });
        let Some(rgb) = want_rgb else {
            return;
        };
        let needs_create = self
            .editor
            .as_ref()
            .is_some_and(|e| e.censor_hex_input.is_none());
        if needs_create {
            let initial = edit::format_hex_rgb(rgb);
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("#RRGGBB")
                    .default_value(initial)
            });
            let sub = cx.subscribe(&input, |this, entity, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change | InputEvent::PressEnter { .. }) {
                    let val = entity.read(cx).value();
                    if let Some(parsed) = edit::parse_hex_rgb(&val) {
                        this.set_hex_rgb(parsed, cx);
                    }
                }
            });
            if let Some(ed) = self.editor.as_mut() {
                ed.censor_hex_input = Some(input);
                ed.censor_hex_sub = Some(sub);
            }
            self.sync_censor_hex_value = false;
        } else if self.sync_censor_hex_value {
            self.sync_censor_hex_value = false;
            if let Some(input) = self
                .editor
                .as_ref()
                .and_then(|e| e.censor_hex_input.clone())
            {
                let formatted = edit::format_hex_rgb(rgb);
                input.update(cx, |state, cx| {
                    state.set_value(formatted, window, cx);
                });
            }
        }
    }

    /// The hex field: like a swatch, but the field keeps its text.
    fn set_hex_rgb(&mut self, rgb: u32, cx: &mut Context<Self>) {
        let sync = self.sync_censor_hex_value;
        self.set_censor_rgb(rgb, cx);
        self.sync_censor_hex_value = sync;
    }

    fn apply_effects_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let video = self.video_size();
        let shape = self.crop_shape().map(|s| edit::crop_shape_ratio(s, video));
        let Some(ed) = self.editable() else {
            return;
        };
        let Some(drag) = ed.effects_drag else {
            return;
        };
        match drag {
            EffectsDrag::Censor {
                index,
                handle,
                orig,
                press,
                bounds,
            } => {
                let w = bounds.size.width.as_f32().max(1.0);
                let h = bounds.size.height.as_f32().max(1.0);
                let dx = (pos.x - press.x).as_f32() / w;
                let dy = (pos.y - press.y).as_f32() / h;
                let room = room_of(ed.effects.crop);
                let (x, y, rw, rh) =
                    edit::apply_room_drag(orig, handle, dx, dy, MIN_EFFECT_SIZE, room);
                if let Some(c) = ed.effects.censors.get_mut(index) {
                    c.x = x;
                    c.y = y;
                    c.w = rw;
                    c.h = rh;
                    self.notify_part(LivePart::Picture, cx);
                    cx.notify();
                }
            }
            EffectsDrag::Crop {
                handle,
                orig,
                press,
                bounds,
            } => {
                let w = bounds.size.width.as_f32().max(1.0);
                let h = bounds.size.height.as_f32().max(1.0);
                let dx = (pos.x - press.x).as_f32() / w;
                let dy = (pos.y - press.y).as_f32() / h;
                let from = (orig.x, orig.y, orig.w, orig.h);
                let (x, y, rw, rh) = match shape {
                    Some(k) => edit::apply_shape_drag(from, handle, dx, dy, MIN_EFFECT_SIZE, k),
                    None => edit::apply_rect_drag(from, handle, dx, dy, MIN_EFFECT_SIZE),
                };
                ed.effects.crop = Some(CropRect { x, y, w: rw, h: rh });
                cx.notify();
            }
        }
    }

    /// The playback speed in the player bar: a button with the speed now, and
    /// a menu with the presets.
    pub(super) fn render_speed(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let speed = self.speed();
        let (open, look) = (self.speed_open, *look);
        let (this, stage) = (cx.entity(), cx.entity());
        Popover::new("speed-menu")
            .rounded(size::RADIUS_LG)
            .anchor(Anchor::BottomRight)
            .trigger(
                Button::new("speed")
                    .ghost()
                    .small()
                    .icon(Icon::new(Lucide::Gauge))
                    .label(edit::format_speed(speed))
                    .tooltip(t("Playback speed"))
                    .disabled(!self.is_ready())
                    .selected(open)
                    // A saved clip gets this speed too, so it stands out.
                    .when(speed != 1.0, |b| b.text_color(look.accent())),
            )
            .open(open)
            .on_open_change(move |open, _, cx| {
                this.update(cx, |this, cx| {
                    this.speed_open = *open;
                    cx.notify();
                });
            })
            .content(move |_, _, cx| {
                let presets = h_flex().id("speed-presets").gap(space::XS).children(
                    SPEED_PRESETS.into_iter().map(|preset| {
                        let is_cur = (preset - speed).abs() < 1e-3;
                        let stage = stage.clone();
                        let id = (preset * 100.0).round() as usize;
                        let button = Button::new(("speed-preset", id))
                            .ghost()
                            .small()
                            .label(edit::format_speed(preset))
                            .selected(is_cur)
                            .on_click(move |_, _, cx| {
                                stage.update(cx, |this, cx| {
                                    this.speed_open = false;
                                    this.set_speed(preset, cx);
                                });
                            });
                        pick_fill(("speed-pick", id), button, is_cur, &look)
                    }),
                );
                enter(presets, "speed-presets-in", cx.reduce_motion())
            })
    }

    /// Crop: a shape opens the frame over the picture with that shape. The
    /// button opens the frame as it is, and while it is open ends it.
    pub(super) fn render_crop(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let ed = self.editor.as_ref();
        let editing = ed.is_some_and(|e| e.crop_editing);
        let cropped = ed.is_some_and(|e| e.effects.crop.is_some_and(|c| !c.is_full_frame()));
        let toggle = Button::new("crop-toggle-btn")
            .xsmall()
            .icon(Icon::new(if editing {
                Lucide::Check
            } else {
                Lucide::Crop
            }))
            .tooltip(t("Crop or zoom the video"))
            .disabled(!editing && !self.can_edit())
            .on_click(cx.listener(|this, _, _, cx| this.toggle_crop_editing(cx)));
        let actions = h_flex()
            .flex_shrink_0()
            .gap(space::XS)
            .when(editing || cropped, |el| {
                let buttons = h_flex()
                    .gap(space::XS)
                    .child(
                        Button::new("crop-center")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::Crosshair))
                            .tooltip(t("Move the crop to the middle"))
                            .on_click(cx.listener(|this, _, _, cx| this.center_crop(cx))),
                    )
                    .child(
                        Button::new("crop-reset")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Lucide::RotateCcw))
                            .tooltip(t("Reset crop"))
                            .on_click(cx.listener(|this, _, _, cx| this.reset_crop(cx))),
                    );
                el.child(reveal(buttons, "crop-buttons-in", cx))
            })
            .child(if editing {
                toggle.primary().label(t("Done"))
            } else {
                toggle.outline().label(t("Adjust"))
            });
        let body = v_flex()
            .gap(space::SM)
            .child(
                h_flex().gap(space::XS).children(
                    std::iter::once(None)
                        .chain(edit::CROP_SHAPES.map(Some))
                        .enumerate()
                        .map(|(ix, choice)| {
                            let on = (editing || cropped) && self.crop_shape() == choice;
                            let (label, tip) = match choice {
                                None => (t("Free").to_string(), t("Any shape")),
                                Some((w, h)) => (
                                    format!("{w}:{h}"),
                                    match (w, h) {
                                        (16, 9) => t("Wide: YouTube, a screen"),
                                        (9, 16) => t("Tall: Shorts, TikTok, Reels"),
                                        (1, 1) => t("Square"),
                                        _ => t("Portrait: a post in a feed"),
                                    },
                                ),
                            };
                            let button = Button::new(("crop-shape", ix))
                                .outline()
                                .xsmall()
                                .flex_1()
                                .px_0()
                                .h(SHAPE_H)
                                .accessibility_label(label.clone())
                                .child(
                                    v_flex()
                                        .items_center()
                                        .gap(space::XXS)
                                        .child(shape_mark(choice, on, look))
                                        .child(label),
                                )
                                .tooltip(tip)
                                .disabled(!self.can_edit())
                                .selected(on)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_crop_shape(choice, cx)
                                }));
                            pick_fill(("crop-shape-pick", ix), button, on, look)
                        }),
                ),
            )
            .children(editing.then(|| {
                let hint = t("Drag the frame to move it, its edges to resize it. Esc closes it.");
                enter(note(hint, look), "crop-hint", cx.reduce_motion())
            }))
            .children(
                (editing || cropped)
                    .then(|| self.crop_pixels())
                    .flatten()
                    .map(|size| {
                        let line = div()
                            .id("crop-size")
                            .font_features(crate::fonts::tnum())
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(tf("Saved picture: {0}", &[&size]))
                            .test_support();
                        reveal(line, "crop-size-in", cx)
                    }),
            );
        section(
            "crop-section",
            Lucide::Crop,
            t("Crop"),
            Some(actions.into_any_element()),
            body,
            look,
        )
    }

    /// Overlay rendered directly over `stage-picture` for censor boxes and
    /// crop editing. Returns an empty element immediately when nothing is active.
    pub(super) fn render_picture_effects(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(ed) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let has_censors = !ed.effects.censors.is_empty();
        let crop_editing = ed.crop_editing && !self.fullscreen;
        if !has_censors && !crop_editing {
            return div().into_any_element();
        }
        let container = self.picture_bounds.get();
        let (vw, vh) = self.info.map_or((16, 9), |i| (i.width, i.height));
        let preview_crop = self.crop_now;
        let (fit, whole) = placed(container, (vw, vh), preview_crop);
        let dragging = ed.effects_drag.is_some();
        let this = cx.entity().downgrade();

        let rel_left = (fit.origin.x - container.origin.x).max(px(0.0));
        let rel_top = (fit.origin.y - container.origin.y).max(px(0.0));
        let fit_w = fit.size.width.max(px(1.0));
        let fit_h = fit.size.height.max(px(1.0));

        let mut overlay = div()
            .id("stage-effects-overlay")
            .absolute()
            .left(rel_left)
            .top(rel_top)
            .w(fit_w)
            .h(fit_h)
            .overflow_hidden()
            .when(dragging, |el| {
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |_, (), window, _| {
                            let moved = this.clone();
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                                if !phase.bubble() {
                                    return;
                                }
                                let _ = moved.update(cx, |s, cx| {
                                    if ev.pressed_button == Some(MouseButton::Left) {
                                        s.apply_effects_drag(ev.position, cx);
                                    } else if let Some(ed) = s.editor.as_mut() {
                                        ed.end_effects_drag();
                                    }
                                });
                            });
                            let released = this.clone();
                            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                                if phase.bubble() {
                                    let _ = released.update(cx, |s, cx| {
                                        if let Some(ed) = s.editor.as_mut() {
                                            ed.end_effects_drag();
                                        }
                                        cx.notify();
                                    });
                                }
                            });
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            });

        // Censor boxes.
        // While the crop frame is open they only show, so the crop can be
        // placed around them.
        if has_censors {
            let pts_ns = duration_to_ns(self.position);
            for (ix, region) in ed.effects.censors.iter().enumerate() {
                let is_sel = ed.selected_censor == Some(ix) && !self.fullscreen && !crop_editing;
                let active = region.is_active(pts_ns);
                if !active && (!is_sel || self.playing) {
                    continue;
                }
                overlay = overlay.child(self.render_censor_box(
                    ix,
                    region,
                    is_sel,
                    active,
                    preview_crop,
                    whole,
                    look,
                    cx,
                ));
            }
        }

        // Crop editing rectangle.
        // First the picture goes back to its whole size.
        if crop_editing && preview_crop.is_none() {
            let crop = ed.effects.crop.unwrap_or(DEFAULT_CROP);
            overlay = overlay.child(reveal(
                div()
                    .absolute()
                    .inset_0()
                    .child(self.render_crop_overlay(crop, fit, cx)),
                "crop-overlay-in",
                cx,
            ));
        }

        overlay.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    /// `whole`: the screen area of the picture without the crop. The box has
    /// its place in that. Not `active`: the playhead is outside its time, so
    /// only its outline shows.
    fn render_censor_box(
        &self,
        ix: usize,
        region: &CensorRegion,
        selected: bool,
        active: bool,
        crop: Option<CropRect>,
        whole: Bounds<Pixels>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (rx, ry, rw, rh) = match crop {
            Some(c) => (
                (region.x - c.x) / c.w.max(0.05),
                (region.y - c.y) / c.h.max(0.05),
                region.w / c.w.max(0.05),
                region.h / c.h.max(0.05),
            ),
            None => (region.x, region.y, region.w, region.h),
        };
        let orig = (region.x, region.y, region.w, region.h);
        let accent = look.accent();
        let cropping = self.editor.as_ref().is_some_and(|e| e.crop_editing);

        let body = div()
            .id(("censor-box", ix))
            .absolute()
            .left(relative(rx))
            .top(relative(ry))
            .w(relative(rw))
            .h(relative(rh))
            // Nearly square: the censored area itself has square corners.
            .rounded(px(2.0))
            .overflow_hidden()
            // Full screen and the crop frame only show the boxes.
            .when(!self.fullscreen && !cropping, |el| {
                el.cursor(CursorStyle::OpenHand).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(ed) = this.editor.as_mut() {
                            ed.selected_censor = Some(ix);
                            ed.begin_gesture();
                            ed.effects_drag = Some(EffectsDrag::Censor {
                                index: ix,
                                handle: RectHandle::Move,
                                orig,
                                press: ev.position,
                                bounds: whole,
                            });
                            this.sync_censor_hex_value = true;
                            cx.notify();
                        }
                    }),
                )
            })
            .when(selected, |el| el.border_2().border_color(accent));

        let styled = match region.style {
            _ if !active => body.border_dashed(),
            // The picture view paints the blur (`Screen::paint_blurs`).
            CensorStyle::Blur => body,
            CensorStyle::Solid { rgb } => body.bg(color(rgb)),
            CensorStyle::Tape { rgb } => {
                let fg = color(on_accent(rgb));
                let bg = color(rgb);
                body.bg(bg)
                    .border_1()
                    .border_color(if selected { accent } else { fg.opacity(0.35) })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_size(text::TITLE)
                            .text_color(fg)
                            .child("CENSORED"),
                    )
            }
        };

        if !selected {
            return styled.test_support().into_any_element();
        }

        let mut wrap = div()
            .absolute()
            .left(relative(rx))
            .top(relative(ry))
            .w(relative(rw))
            .h(relative(rh));
        // Re-anchor inner styled box to fill wrap.
        let inner = styled.left(px(0.0)).top(px(0.0)).w_full().h_full();
        wrap = wrap.child(inner.test_support());
        wrap = wrap.children(grips(
            "censor-handle",
            ix,
            cx,
            move |this, handle, press| {
                let Some(ed) = this.editor.as_mut() else {
                    return;
                };
                ed.selected_censor = Some(ix);
                ed.begin_gesture();
                ed.effects_drag = Some(EffectsDrag::Censor {
                    index: ix,
                    handle,
                    orig,
                    press,
                    bounds: whole,
                });
            },
        ));
        wrap.into_any_element()
    }

    fn render_crop_overlay(
        &self,
        crop: CropRect,
        fit: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Draggable crop rectangle.
        let mut rect = div()
            .id("crop-rect")
            .absolute()
            .border_1()
            .border_color(color(0xFFFFFF).opacity(0.8))
            .cursor(CursorStyle::OpenHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(ed) = this.editor.as_mut() {
                        ed.begin_gesture();
                        ed.effects_drag = Some(EffectsDrag::Crop {
                            handle: RectHandle::Move,
                            orig: crop,
                            press: ev.position,
                            bounds: fit,
                        });
                        cx.notify();
                    }
                }),
            );
        // Thirds, to place what matters.
        let line = || div().absolute().bg(color(0xFFFFFF).opacity(0.35));
        for third in [1.0 / 3.0, 2.0 / 3.0] {
            rect = rect
                .child(
                    line()
                        .top_0()
                        .bottom_0()
                        .left(relative(third))
                        .w(size::HAIRLINE),
                )
                .child(
                    line()
                        .left_0()
                        .right_0()
                        .top(relative(third))
                        .h(size::HAIRLINE),
                );
        }
        rect = rect.children(grips("crop-handle", 0, cx, move |this, handle, press| {
            let Some(ed) = this.editor.as_mut() else {
                return;
            };
            ed.begin_gesture();
            ed.effects_drag = Some(EffectsDrag::Crop {
                handle,
                orig: crop,
                press,
                bounds: fit,
            });
        }));
        let held = (self.editor.as_ref()).is_some_and(|e| e.effects_drag.is_some());
        let to = [crop.x, crop.y, crop.w, crop.h];
        // A new shape glides there from the old one.
        Glide::new("crop-glide", to, held, move |at| {
            let [x, y, w, h] = [at[0], at[1], at[2], at[3]];
            let dim = color(0x000000).opacity(0.6);
            let band = || div().absolute().bg(dim);
            div()
                .id("crop-overlay")
                .absolute()
                .inset_0()
                .child(band().top_0().left_0().right_0().h(relative(y)))
                .child(band().top(relative(y + h)).bottom_0().left_0().right_0())
                .child(
                    band()
                        .top(relative(y))
                        .h(relative(h))
                        .left_0()
                        .w(relative(x)),
                )
                .child(
                    band()
                        .top(relative(y))
                        .h(relative(h))
                        .left(relative(x + w))
                        .right_0(),
                )
                .child(
                    rect.left(relative(x))
                        .top(relative(y))
                        .w(relative(w))
                        .h(relative(h))
                        .test_support(),
                )
                .into_any_element()
        })
        .into_any_element()
    }

    /// Censor: Add puts a box at the playhead; with a box its options show
    /// below.
    pub(super) fn render_censor(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let actions = h_flex().flex_shrink_0().child(
            Button::new("censor-add")
                .outline()
                .xsmall()
                .icon(IconName::Plus)
                .label(t("Add"))
                .tooltip(t("Add a censor box at the playhead"))
                .disabled(!self.can_edit())
                .on_click(cx.listener(|this, _, _, cx| this.add_censor(cx))),
        );
        let body = match self.render_censor_options(look, cx) {
            Some(options) => enter(
                div().child(options),
                "censor-options-in",
                cx.reduce_motion(),
            ),
            None => note(t("Hide a name, a chat or a face."), look).into_any_element(),
        };
        section(
            "censor-section",
            Lucide::EyeOff,
            t("Censor"),
            Some(actions.into_any_element()),
            body,
            look,
        )
    }

    /// The options of the picked censor box.
    fn render_censor_options(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ed = self.editor.as_ref()?;
        if ed.effects.censors.is_empty() {
            return None;
        }
        let sel_ix = ed
            .selected_censor
            .unwrap_or(0)
            .min(ed.effects.censors.len() - 1);
        let region = &ed.effects.censors[sel_ix];
        let is_blur = matches!(region.style, CensorStyle::Blur);
        let is_solid = matches!(region.style, CensorStyle::Solid { .. });
        let is_tape = matches!(region.style, CensorStyle::Tape { .. });
        let cur_rgb = active_censor_rgb(region.style);

        let boxes = ed.effects.censors.iter().enumerate().map(|(ix, c)| {
            let on = ix == sel_ix;
            let hover = look.c(|p| p.hover);
            let name = tf("Box {0}", &[&(ix + 1)]);
            let time = format!(
                "{} – {}",
                format_timecode(ns_to_duration(c.start_ns)),
                format_timecode(ns_to_duration(c.end_ns))
            );
            h_flex()
                .gap(space::XS)
                .child(
                    control(
                        h_flex().id(("censor-tab", ix)),
                        Role::RadioButton,
                        name.clone(),
                        on,
                        look,
                    )
                    .flex_1()
                    .min_w_0()
                    .justify_between()
                    .gap(space::SM)
                    .px(space::SM)
                    .py(space::XS)
                    .rounded(size::RADIUS)
                    .border_1()
                    .border_color(if on {
                        look.accent()
                    } else {
                        look.c(|p| p.border)
                    })
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_size(text::DETAIL)
                    .child(name)
                    .child(
                        div()
                            .font_features(crate::fonts::tnum())
                            .text_color(look.c(|p| p.text_muted))
                            .child(time),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.show_censor(ix, cx)))
                    .test_support(),
                )
                .child(
                    Button::new(("censor-copy", ix))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(Lucide::CopyPlus))
                        .tooltip(t("Duplicate this box"))
                        .on_click(cx.listener(move |this, _, _, cx| this.duplicate_censor(ix, cx))),
                )
                .child(
                    Button::new(("censor-remove", ix))
                        .ghost()
                        .xsmall()
                        .child(Icon::empty().path(TRASH).small())
                        .tooltip(t("Remove censor box"))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_censor(ix, cx))),
                )
        });
        let options = v_flex()
            .gap(space::SM)
            .child(v_flex().gap(space::XS).children(boxes))
            .children(is_outside(region, room_of(ed.effects.crop)).then(|| {
                let line = h_flex()
                    .gap(space::SM)
                    .justify_between()
                    .child(note(t("This box is outside the crop."), look))
                    .child(
                        Button::new("censor-fetch")
                            .outline()
                            .xsmall()
                            .label(t("Move it here"))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.fetch_censor(sel_ix, cx)),
                            ),
                    );
                enter(line, "censor-outside-in", cx.reduce_motion())
            }))
            // Style toggle: Blur / Color / Tape
            .child(
                h_flex()
                    .gap(space::XS)
                    .child(pick_text(
                        "censor-blur-on",
                        Button::new("censor-style-blur")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .icon(Icon::new(Lucide::Droplets))
                            .label(t("Blur"))
                            .selected(is_blur)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_censor_style(CensorStyle::Blur, cx);
                            })),
                        is_blur,
                        look.c(|p| p.text),
                        look,
                    ))
                    .child(pick_text(
                        "censor-solid-on",
                        Button::new("censor-style-solid")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .icon(Icon::new(Lucide::PaintBucket))
                            .label(t("Color"))
                            .selected(is_solid)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let rgb = this
                                    .editor
                                    .as_ref()
                                    .and_then(|e| {
                                        e.selected_censor.and_then(|i| e.effects.censors.get(i))
                                    })
                                    .and_then(|c| active_censor_rgb(c.style))
                                    .unwrap_or(0x000000);
                                this.set_censor_style(CensorStyle::Solid { rgb }, cx);
                            })),
                        is_solid,
                        look.c(|p| p.text),
                        look,
                    ))
                    .child(pick_text(
                        "censor-tape-on",
                        Button::new("censor-style-tape")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .icon(Icon::new(Lucide::RectangleHorizontal))
                            .label(t("Tape"))
                            .selected(is_tape)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let rgb = this
                                    .editor
                                    .as_ref()
                                    .and_then(|e| {
                                        e.selected_censor.and_then(|i| e.effects.censors.get(i))
                                    })
                                    .and_then(|c| active_censor_rgb(c.style))
                                    .unwrap_or(DEFAULT_TAPE_RGB);
                                this.set_censor_style(CensorStyle::Tape { rgb }, cx);
                            })),
                        is_tape,
                        look.c(|p| p.text),
                        look,
                    )),
            )
            // Color row (for Color & Tape)
            .when_some(cur_rgb, |el, rgb| {
                el.child(reveal(
                    h_flex()
                        .gap(space::XS)
                        .items_center()
                        .children(CENSOR_SWATCHES.into_iter().map(|sw| {
                            let is_cur = (sw & 0xFFFFFF) == (rgb & 0xFFFFFF);
                            let el = div().id(("censor-swatch", sw as usize));
                            let name = format!("#{:06X}", sw & 0xFFFFFF);
                            control(el, Role::RadioButton, name, is_cur, look)
                                .size(SWATCH_PX)
                                .rounded(size::RADIUS_SM)
                                .bg(color(sw))
                                .border_1()
                                .border_color(if is_cur {
                                    look.accent()
                                } else {
                                    look.c(|p| p.border)
                                })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_censor_rgb(sw, cx);
                                }))
                                .test_support()
                        }))
                        .when_some(ed.censor_hex_input.as_ref(), |row, input| {
                            row.child(
                                div()
                                    .w(HEX_W)
                                    .ml(space::XS)
                                    .child(Input::new(input).id("censor-hex-input").xsmall()),
                            )
                        }),
                    "censor-colors-in",
                    cx,
                ))
            })
            // Its time. The bar over the timeline changes it too.
            .child(
                h_flex()
                    .gap(space::XS)
                    .children(
                        [(true, "censor-snap-start"), (false, "censor-snap-end")].map(
                            |(start, id)| {
                                Button::new(id)
                                    .outline()
                                    .xsmall()
                                    .flex_1()
                                    .icon(Icon::new(if start {
                                        Lucide::ArrowRightToLine
                                    } else {
                                        Lucide::ArrowLeftToLine
                                    }))
                                    .label(if start {
                                        t("Start here")
                                    } else {
                                        t("End here")
                                    })
                                    .tooltip(if start {
                                        t("Set censor start to playhead")
                                    } else {
                                        t("Set censor end to playhead")
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.snap_censor(start, cx)
                                    }))
                            },
                        ),
                    )
                    .child(
                        Button::new("censor-whole-clip")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .icon(Icon::new(Lucide::UnfoldHorizontal))
                            .label(t("Whole clip"))
                            .on_click(cx.listener(|this, _, _, cx| this.set_censor_whole_clip(cx))),
                    ),
            );

        Some(options.into_any_element())
    }
}

/// A small frame with the shape of a crop; free is a dashed one.
fn shape_mark(shape: Option<(u32, u32)>, on: bool, look: &Look) -> impl IntoElement {
    let (w, h) = shape.map_or((1.3, 1.0), |(w, h)| (w as f32, h as f32));
    let scale = SHAPE_MARK / w.max(h);
    let color = if on {
        look.on_accent()
    } else {
        look.c(|p| p.text_muted)
    };
    // The same height for all, so the labels line up.
    div().h(px(SHAPE_MARK)).flex().items_center().child(
        div()
            .w(px(w * scale))
            .h(px(h * scale))
            .rounded(px(2.0))
            .border_1()
            .border_color(color)
            .when(shape.is_none(), |el| el.border_dashed()),
    )
}

/// The grips around a box: a white bracket at each corner and a bar at each
/// side, inside its edge, so a box that fills the picture has them too.
/// `start` begins the drag.
fn grips(
    id: &'static str,
    base: usize,
    cx: &mut Context<Stage>,
    start: impl Fn(&mut Stage, RectHandle, Point<Pixels>) + Copy + 'static,
) -> Vec<AnyElement> {
    let white = color(0xFFFFFF);
    let grip = |(ix, handle): (usize, RectHandle)| {
        let (left, top, right, bottom) = handle.sides();
        let corner = (left || right) && (top || bottom);
        let el = div()
            .id((id, base * RectHandle::GRIPS.len() + ix))
            .absolute()
            .size(GRIP)
            .border_color(white)
            .cursor(match handle {
                RectHandle::TopLeft | RectHandle::BottomRight => CursorStyle::ResizeUpLeftDownRight,
                RectHandle::TopRight | RectHandle::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
                RectHandle::Left | RectHandle::Right => CursorStyle::ResizeLeftRight,
                _ => CursorStyle::ResizeUpDown,
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    start(this, handle, ev.position);
                    cx.notify();
                }),
            );
        // Each side at its edge, or in the middle of it.
        let el = if left {
            el.left_0().border_l(GRIP_LINE)
        } else if right {
            el.right_0().border_r(GRIP_LINE)
        } else {
            el.left(relative(0.5)).ml(-GRIP / 2.0)
        };
        let el = if top {
            el.top_0().border_t(GRIP_LINE)
        } else if bottom {
            el.bottom_0().border_b(GRIP_LINE)
        } else {
            el.top(relative(0.5)).mt(-GRIP / 2.0)
        };
        // The corners are drawn last, so they win in a small box.
        (corner, el.test_support().into_any_element())
    };
    let mut all: Vec<_> = (RectHandle::GRIPS.into_iter().enumerate())
        .map(grip)
        .collect();
    all.sort_by_key(|(corner, _)| *corner);
    all.into_iter().map(|(_, el)| el).collect()
}
