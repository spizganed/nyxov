//! Live editor UI for VideoEffects: speed/slow-mo playback, timed censor
//! boxes (Blur / Solid / Tape) with drag/resize, and drag-to-crop/zoom.

use std::time::{Duration, Instant};

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Bounds, Context, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, Point, Role,
    Size, StatefulInteractiveElement, Styled, Window, canvas, div, px, relative, rems,
};
use nyxov_core::effects::{CensorRegion, CensorStyle, CropRect, DEFAULT_TAPE_RGB};

use super::Stage;
use crate::assets::TRASH;
use crate::edit::{
    self, CENSOR_SWATCHES, DEFAULT_CROP, MIN_EFFECT_SIZE, RectHandle, SPEED_PRESETS,
};
use crate::i18n::{t, tf};
use crate::library::format_timecode;
use crate::tokens::{Look, color, on_accent, size, space, text};
use crate::ui::widgets::control;

const HANDLE_PX: Pixels = px(10.0);
const HANDLE_HALF: Pixels = px(-5.0);
const SWATCH_PX: Pixels = px(18.0);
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
    ObjectFit::Contain.get_bounds(container, size)
}

fn ns_to_duration(ns: i64) -> Duration {
    Duration::from_nanos(ns.max(0) as u64)
}

fn duration_to_ns(d: Duration) -> i64 {
    i64::try_from(d.as_nanos()).unwrap_or(i64::MAX)
}

fn active_censor_rgb(style: CensorStyle) -> Option<u32> {
    match style {
        CensorStyle::Blur => None,
        CensorStyle::Solid { rgb } | CensorStyle::Tape { rgb } => Some(rgb),
    }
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
        if ed.crop_editing {
            return None;
        }
        ed.effects.crop.filter(|c| !c.is_full_frame())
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
        if let Some(ed) = self.editor.as_mut() {
            let before = ed.state();
            ed.effects.speed = clamped;
            ed.record(before);
        }
        self.apply_speed(now_media);
        self.speed_menu_open = false;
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

    pub fn toggle_speed_menu(&mut self, cx: &mut Context<Self>) {
        self.speed_menu_open = !self.speed_menu_open;
        cx.notify();
    }

    /// Append a new default blur censor box starting at the playhead and select it.
    pub fn add_censor(&mut self, cx: &mut Context<Self>) {
        let pos = self.position;
        let dur = self.duration();
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let before = ed.state();
        ed.crop_editing = false;
        let region = edit::new_censor_at(pos, dur);
        ed.effects.censors.push(region);
        ed.selected_censor = Some(ed.effects.censors.len() - 1);
        ed.record(before);
        self.sync_censor_hex_value = true;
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

    pub fn remove_selected_censor(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let Some(ix) = ed.selected_censor else {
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
            cx.notify();
        }
    }

    pub fn set_censor_style(&mut self, style: CensorStyle, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.as_mut() else {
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
            cx.notify();
        }
    }

    pub fn set_censor_rgb(&mut self, rgb: u32, cx: &mut Context<Self>) {
        let rgb = rgb & 0xFFFFFF;
        let Some(ed) = self.editor.as_mut() else {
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
            cx.notify();
        }
    }

    pub fn snap_censor_start(&mut self, cx: &mut Context<Self>) {
        let ns = duration_to_ns(self.position.min(self.duration()));
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let Some(ix) = ed.selected_censor else {
            return;
        };
        let before = ed.state();
        if let Some(c) = ed.effects.censors.get_mut(ix) {
            c.start_ns = ns.min(c.end_ns);
            ed.record(before);
            cx.notify();
        }
    }

    pub fn snap_censor_end(&mut self, cx: &mut Context<Self>) {
        let ns = duration_to_ns(self.position.min(self.duration()));
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let Some(ix) = ed.selected_censor else {
            return;
        };
        let before = ed.state();
        if let Some(c) = ed.effects.censors.get_mut(ix) {
            c.end_ns = ns.max(c.start_ns);
            ed.record(before);
            cx.notify();
        }
    }

    pub fn set_censor_whole_clip(&mut self, cx: &mut Context<Self>) {
        let end = duration_to_ns(self.duration());
        let Some(ed) = self.editor.as_mut() else {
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
            cx.notify();
        }
    }

    pub(super) fn notify_picture(&self, cx: &mut Context<Self>) {
        if let Some(view) = self.live.get(super::LivePart::Picture as usize) {
            view.update(cx, |_, cx| cx.notify());
        }
    }

    pub fn toggle_crop_editing(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let before = ed.state();
        ed.crop_editing = !ed.crop_editing;
        if ed.crop_editing && ed.effects.crop.is_none() {
            ed.effects.crop = Some(DEFAULT_CROP);
        }
        ed.record(before);
        self.notify_picture(cx);
        cx.notify();
    }

    pub fn reset_crop(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let before = ed.state();
        ed.effects.crop = None;
        ed.crop_editing = false;
        ed.record(before);
        self.notify_picture(cx);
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
        let Some(ed) = self.editor.as_mut() else {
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
                let (x, y, rw, rh) = edit::apply_rect_drag(orig, handle, dx, dy, MIN_EFFECT_SIZE);
                if let Some(c) = ed.effects.censors.get_mut(index) {
                    c.x = x;
                    c.y = y;
                    c.w = rw;
                    c.h = rh;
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
                let (x, y, rw, rh) = edit::apply_rect_drag(
                    (orig.x, orig.y, orig.w, orig.h),
                    handle,
                    dx,
                    dy,
                    MIN_EFFECT_SIZE,
                );
                ed.effects.crop = Some(CropRect { x, y, w: rw, h: rh });
                cx.notify();
            }
        }
    }

    /// Compact speed selector button + floating pill row on the transport bar.
    pub(super) fn render_speed_control(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let speed = self.speed();
        let active = (speed - 1.0).abs() > 1e-3;
        let ready = self.phase == super::Phase::Ready;
        let open = self.speed_menu_open && self.modal.is_none();
        div()
            .relative()
            .flex_shrink_0()
            .child(
                Button::new("speed-toggle")
                    .ghost()
                    .small()
                    .label(edit::format_speed(speed))
                    .tooltip(t("Playback speed"))
                    .disabled(!ready)
                    .selected(active || open)
                    .when(active, |b| b.text_color(look.accent()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_speed_menu(cx))),
            )
            .when(open, |el| {
                // Over the inspector: the button can sit at its edge.
                el.child(gpui_kit::deferred(
                    h_flex()
                        .id("speed-pills")
                        .absolute()
                        .bottom(size::BAR)
                        .left_0()
                        .p(space::XS)
                        .gap(space::XS)
                        .rounded(size::RADIUS)
                        .border_1()
                        .border_color(look.c(|p| p.border))
                        .bg(look.c(|p| p.panel))
                        .shadow_md()
                        .children(SPEED_PRESETS.into_iter().map(|preset| {
                            let is_cur = (preset - speed).abs() < 1e-3;
                            Button::new(("speed-preset", (preset * 100.0).round() as usize))
                                .ghost()
                                .xsmall()
                                .label(edit::format_speed(preset))
                                .selected(is_cur)
                                .when(is_cur, |b| b.text_color(look.accent()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_speed(preset, cx);
                                }))
                        })),
                ))
            })
            .into_any_element()
    }

    /// Overlay rendered directly over `stage-picture` for censor boxes and
    /// crop editing. Returns an empty element immediately when nothing is active.
    pub(super) fn render_picture_effects(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(ed) = self.editor.as_ref() else {
            return div().into_any_element();
        };
        let has_censors = !ed.effects.censors.is_empty();
        let crop_editing = ed.crop_editing;
        if !has_censors && !crop_editing {
            return div().into_any_element();
        }
        let container = self.picture_bounds.get();
        let (vw, vh) = self.info.map_or((16, 9), |i| (i.width, i.height));
        let preview_crop = self.preview_crop();
        let fit = fitted_video_bounds(container, vw, vh, preview_crop);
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
        if has_censors && !crop_editing {
            let pts_ns = duration_to_ns(self.position);
            for (ix, region) in ed.effects.censors.iter().enumerate() {
                let is_sel = ed.selected_censor == Some(ix);
                let visible = region.is_active(pts_ns) || (is_sel && !self.playing);
                if !visible {
                    continue;
                }
                overlay = overlay.child(self.render_censor_box(
                    ix,
                    region,
                    is_sel,
                    preview_crop,
                    fit,
                    look,
                    cx,
                ));
            }
        }

        // Crop editing rectangle.
        if crop_editing {
            let crop = ed.effects.crop.unwrap_or(DEFAULT_CROP);
            overlay = overlay.child(self.render_crop_overlay(crop, fit, look, cx));
        }

        overlay.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_censor_box(
        &self,
        ix: usize,
        region: &CensorRegion,
        selected: bool,
        crop: Option<CropRect>,
        fit: Bounds<Pixels>,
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

        let body = div()
            .id(("censor-box", ix))
            .absolute()
            .left(relative(rx))
            .top(relative(ry))
            .w(relative(rw))
            .h(relative(rh))
            .rounded(size::RADIUS)
            .overflow_hidden()
            .cursor_pointer()
            .on_mouse_down(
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
                            bounds: fit,
                        });
                        this.sync_censor_hex_value = true;
                        cx.notify();
                    }
                }),
            )
            .when(selected, |el| el.border_2().border_color(accent));

        let styled = match region.style {
            CensorStyle::Blur => body
                .bg(color(0xFFFFFF).opacity(0.28))
                .border_1()
                .border_color(if selected {
                    accent
                } else {
                    color(0xFFFFFF).opacity(0.45)
                })
                .child(
                    div()
                        .size_full()
                        .bg(color(0x111111).opacity(0.22))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(text::DETAIL)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color(0xFFFFFF).opacity(0.72))
                        .child(t("Blur")),
                ),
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
        for (hi, handle) in [
            RectHandle::TopLeft,
            RectHandle::TopRight,
            RectHandle::BottomLeft,
            RectHandle::BottomRight,
        ]
        .into_iter()
        .enumerate()
        {
            let h_el = div()
                .id(("censor-handle", ix * 4 + hi))
                .absolute()
                .size(HANDLE_PX)
                .rounded_full()
                .bg(accent)
                .border_1()
                .border_color(color(0xFFFFFF))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(ed) = this.editor.as_mut() {
                            ed.selected_censor = Some(ix);
                            ed.begin_gesture();
                            ed.effects_drag = Some(EffectsDrag::Censor {
                                index: ix,
                                handle,
                                orig,
                                press: ev.position,
                                bounds: fit,
                            });
                            cx.notify();
                        }
                    }),
                );
            let h_el = match handle {
                RectHandle::TopLeft => h_el.left(HANDLE_HALF).top(HANDLE_HALF),
                RectHandle::TopRight => h_el.right(HANDLE_HALF).top(HANDLE_HALF),
                RectHandle::BottomLeft => h_el.left(HANDLE_HALF).bottom(HANDLE_HALF),
                RectHandle::BottomRight => h_el.right(HANDLE_HALF).bottom(HANDLE_HALF),
                RectHandle::Move => h_el,
            };
            wrap = wrap.child(h_el);
        }
        wrap.into_any_element()
    }

    fn render_crop_overlay(
        &self,
        crop: CropRect,
        fit: Bounds<Pixels>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dim = color(0x000000).opacity(0.55);
        let accent = look.accent();
        let right_x = (crop.x + crop.w).clamp(0.0, 1.0);
        let bottom_y = (crop.y + crop.h).clamp(0.0, 1.0);

        let mut layer = div()
            .id("crop-overlay")
            .absolute()
            .inset_0()
            // Top dimmed band.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(relative(crop.y))
                    .bg(dim),
            )
            // Bottom dimmed band.
            .child(
                div()
                    .absolute()
                    .top(relative(bottom_y))
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .bg(dim),
            )
            // Left dimmed band.
            .child(
                div()
                    .absolute()
                    .top(relative(crop.y))
                    .h(relative(crop.h))
                    .left_0()
                    .w(relative(crop.x))
                    .bg(dim),
            )
            // Right dimmed band.
            .child(
                div()
                    .absolute()
                    .top(relative(crop.y))
                    .h(relative(crop.h))
                    .left(relative(right_x))
                    .right_0()
                    .bg(dim),
            );

        // Draggable crop rectangle.
        let mut rect = div()
            .id("crop-rect")
            .absolute()
            .left(relative(crop.x))
            .top(relative(crop.y))
            .w(relative(crop.w))
            .h(relative(crop.h))
            .border_2()
            .border_color(accent)
            .cursor_pointer()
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
        for (hi, handle) in [
            RectHandle::TopLeft,
            RectHandle::TopRight,
            RectHandle::BottomLeft,
            RectHandle::BottomRight,
        ]
        .into_iter()
        .enumerate()
        {
            let h_el = div()
                .id(("crop-handle", hi))
                .absolute()
                .size(HANDLE_PX)
                .rounded_full()
                .bg(accent)
                .border_1()
                .border_color(color(0xFFFFFF))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(ed) = this.editor.as_mut() {
                            ed.begin_gesture();
                            ed.effects_drag = Some(EffectsDrag::Crop {
                                handle,
                                orig: crop,
                                press: ev.position,
                                bounds: fit,
                            });
                            cx.notify();
                        }
                    }),
                );
            let h_el = match handle {
                RectHandle::TopLeft => h_el.left(HANDLE_HALF).top(HANDLE_HALF),
                RectHandle::TopRight => h_el.right(HANDLE_HALF).top(HANDLE_HALF),
                RectHandle::BottomLeft => h_el.left(HANDLE_HALF).bottom(HANDLE_HALF),
                RectHandle::BottomRight => h_el.right(HANDLE_HALF).bottom(HANDLE_HALF),
                RectHandle::Move => h_el,
            };
            rect = rect.child(h_el);
        }
        layer = layer.child(rect.test_support());

        // Floating Done / Reset crop bar at bottom center of video area.
        layer = layer.child(
            h_flex()
                .id("crop-actions")
                .absolute()
                .bottom(space::SM)
                .left_0()
                .right_0()
                .justify_center()
                .child(
                    h_flex()
                        .p(space::XS)
                        .gap(space::XS)
                        .rounded(size::RADIUS)
                        .border_1()
                        .border_color(look.c(|p| p.border))
                        .bg(look.c(|p| p.panel))
                        .child(
                            Button::new("crop-reset")
                                .outline()
                                .xsmall()
                                .label(t("Reset crop"))
                                .on_click(cx.listener(|this, _, _, cx| this.reset_crop(cx))),
                        )
                        .child(
                            Button::new("crop-done")
                                .primary()
                                .xsmall()
                                .label(t("Done"))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.toggle_crop_editing(cx)),
                                ),
                        ),
                ),
        );

        layer.into_any_element()
    }

    /// Inspector "Censor" card, shown whenever at least one censor box exists.
    pub(super) fn render_censor_card(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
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

        let card = v_flex()
            .id("censor-card")
            .flex_shrink_0()
            .mx(space::LG)
            .mt(space::MD)
            .p(space::MD)
            .gap(space::SM)
            .rounded(size::RADIUS_LG)
            .border_1()
            .border_color(look.c(|p| p.border))
            .bg(look.c(|p| p.canvas))
            // Header row: title + Add + Remove
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_size(text::BODY)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(look.c(|p| p.text))
                            .child(t("Censor")),
                    )
                    .child(
                        h_flex()
                            .gap(space::XS)
                            .child(
                                Button::new("censor-add")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .tooltip(t("Add censor box"))
                                    .on_click(cx.listener(|this, _, _, cx| this.add_censor(cx))),
                            )
                            .child(
                                Button::new("censor-remove")
                                    .ghost()
                                    .xsmall()
                                    .child(Icon::empty().path(TRASH).small())
                                    .tooltip(t("Remove censor box"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.remove_selected_censor(cx)
                                    })),
                            ),
                    ),
            )
            // Box switcher: Box 1, Box 2, ...
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(space::XS)
                    .children((0..ed.effects.censors.len()).map(|ix| {
                        let selected = ix == sel_ix;
                        Button::new(("censor-tab", ix))
                            .outline()
                            .xsmall()
                            .label(tf("Box {0}", &[&(ix + 1)]))
                            .selected(selected)
                            .when(selected, |b| b.text_color(look.accent()))
                            .on_click(cx.listener(move |this, _, _, cx| this.select_censor(ix, cx)))
                    })),
            )
            // Style toggle: Blur / Color / Tape
            .child(
                h_flex()
                    .gap(space::XS)
                    .child(
                        Button::new("censor-style-blur")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .label(t("Blur"))
                            .selected(is_blur)
                            .when(is_blur, |b| b.text_color(look.accent()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_censor_style(CensorStyle::Blur, cx);
                            })),
                    )
                    .child(
                        Button::new("censor-style-solid")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .label(t("Color"))
                            .selected(is_solid)
                            .when(is_solid, |b| b.text_color(look.accent()))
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
                    )
                    .child(
                        Button::new("censor-style-tape")
                            .outline()
                            .xsmall()
                            .flex_1()
                            .label(t("Tape"))
                            .selected(is_tape)
                            .when(is_tape, |b| b.text_color(look.accent()))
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
                    ),
            )
            // Color row (for Color & Tape)
            .when_some(cur_rgb, |el, rgb| {
                el.child(
                    h_flex()
                        .gap(space::XS)
                        .items_center()
                        .children(CENSOR_SWATCHES.into_iter().map(|sw| {
                            let is_cur = (sw & 0xFFFFFF) == (rgb & 0xFFFFFF);
                            let el = div().id(("censor-swatch", sw as usize));
                            let name = format!("#{:06X}", sw & 0xFFFFFF);
                            control(el, Role::RadioButton, name, is_cur, look)
                                .size(SWATCH_PX)
                                .rounded_full()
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
                )
            })
            // Time range row
            .child(
                v_flex()
                    .gap(space::XS)
                    .child(
                        h_flex()
                            .justify_between()
                            .font_features(crate::fonts::tnum())
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(format_timecode(ns_to_duration(region.start_ns)))
                            .child("–")
                            .child(format_timecode(ns_to_duration(region.end_ns))),
                    )
                    .child(
                        h_flex()
                            .gap(space::XS)
                            .child(
                                Button::new("censor-snap-start")
                                    .outline()
                                    .xsmall()
                                    .flex_1()
                                    .label(t("Snap start"))
                                    .tooltip(t("Set censor start to playhead"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.snap_censor_start(cx)),
                                    ),
                            )
                            .child(
                                Button::new("censor-snap-end")
                                    .outline()
                                    .xsmall()
                                    .flex_1()
                                    .label(t("Snap end"))
                                    .tooltip(t("Set censor end to playhead"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.snap_censor_end(cx)),
                                    ),
                            )
                            .child(
                                Button::new("censor-whole-clip")
                                    .outline()
                                    .xsmall()
                                    .label(t("Whole clip"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.set_censor_whole_clip(cx)
                                        }),
                                    ),
                            ),
                    ),
            );

        Some(card.into_any_element())
    }
}
