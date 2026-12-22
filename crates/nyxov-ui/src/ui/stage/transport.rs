//! The scrubber (full screen), the transport buttons and the volume control.

use super::*;

impl Stage {
    /// The fraction of the scrubber under `x`, clamped.
    fn scrub_fraction(&self, x: Pixels) -> f32 {
        let b = self.scrub_bounds.get();
        let w = b.size.width.as_f32();
        if w <= 0.0 {
            return 0.0;
        }
        ((x - b.origin.x).as_f32() / w).clamp(0.0, 1.0)
    }

    fn scrub_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let at = self.scrub_fraction(x);
        self.scrub_hover = Some(at);
        let to = self.duration().mul_f32(at);
        if to.abs_diff(self.position) >= Duration::from_millis(16) {
            self.seek_scrub(to, cx);
        } else {
            cx.notify();
        }
    }

    /// Make a bar the seek control of the keyboard and the screen reader.
    pub(super) fn seek_control(
        &self,
        el: Stateful<Div>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ring = focus_ring(false, look);
        let (at, duration) = (self.position, self.duration());
        let step = |back: bool| {
            let this = cx.entity().downgrade();
            move |_: Option<&ActionData>, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |s, cx| s.seek_by(back, SEEK_STEP, cx));
            }
        };
        let this = cx.entity().downgrade();
        el.tab_index(0)
            .role(Role::Slider)
            .aria_label(t("Timeline"))
            .aria_value(format_timecode(at))
            .aria_numeric_value(at.as_secs_f64())
            .aria_min_numeric_value(0.0)
            .aria_max_numeric_value(duration.as_secs_f64())
            .aria_numeric_value_step(SEEK_STEP.as_secs_f64())
            .aria_orientation(Orientation::Horizontal)
            .focus_visible(move |s| s.shadow(vec![ring]))
            .on_a11y_action(AccessibleAction::Increment, step(false))
            .on_a11y_action(AccessibleAction::Decrement, step(true))
            .on_a11y_action(AccessibleAction::SetValue, move |data, _, cx| {
                if let Some(ActionData::NumericValue(secs)) = data
                    && let Ok(to) = Duration::try_from_secs_f64(*secs)
                {
                    let _ = this.update(cx, |s, cx| s.seek(to, cx));
                }
            })
            // The app leaves these keys to a control that has the focus.
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.modifiers.modified() {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "left" | "down" => this.seek_by(true, SEEK_STEP, cx),
                    "right" | "up" => this.seek_by(false, SEEK_STEP, cx),
                    "home" => this.jump(false, cx),
                    "end" => this.jump(true, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
    }

    /// The pointer holds the playhead, a trim handle or a kept part.
    pub(super) fn dragging(&self) -> bool {
        self.scrubbing || self.editor.as_ref().is_some_and(|e| e.drag.is_some())
    }

    /// The time at the pointer (or at the drag) over `bar`, kept inside the
    /// column of the picture.
    pub(super) fn time_tip(
        &self,
        bar: Bounds<Pixels>,
        look: &Look,
        window: &Window,
    ) -> Option<Stateful<Div>> {
        let duration = self.duration();
        let at = if self.dragging() {
            edit::fraction(self.position, duration)
        } else {
            self.scrub_hover?
        };
        let width = TIP_W.to_pixels(window.rem_size());
        let margin = bar.origin.x;
        let left = (bar.size.width * at - width / 2.0)
            .min(bar.size.width + margin - width)
            .max(-margin);
        Some(
            div()
                .id("scrub-tip")
                .absolute()
                .left(left)
                .w(TIP_W)
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(space::XS)
                        .rounded(size::RADIUS)
                        .bg(look.c(|p| p.panel))
                        .border_1()
                        .border_color(look.c(|p| p.border))
                        .font_features(crate::fonts::tnum())
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.text))
                        .whitespace_nowrap()
                        .child(format_timecode(duration.mul_f32(at))),
                ),
        )
    }

    /// The thin accent bar of full screen, where no timeline shows: a press
    /// or a drag seeks; the time under the pointer floats over it.
    pub(super) fn render_scrubber(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.phase == Phase::Ready;
        let bounds = self.scrub_bounds.clone();
        let scrubbing = self.scrubbing;
        let this = cx.entity().downgrade();
        self.seek_control(div().id("scrubber"), look, cx)
            .flex_shrink_0()
            .h(SCRUB_HIT)
            .mx(space::MD)
            .relative()
            .flex()
            .items_center()
            .when(ready, |el| {
                el.cursor_pointer()
                    .on_hover(cx.listener(|this, on: &bool, _, cx| {
                        if !*on && this.scrub_hover.take().is_some() {
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            this.scrubbing = true;
                            this.scrub_to(ev.position.x, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        // A drag is handled by the window listener below.
                        if !this.scrubbing {
                            this.scrub_hover = Some(this.scrub_fraction(ev.position.x));
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.scrubbing {
                                this.scrubbing = false;
                                this.seek(this.position, cx);
                            }
                        }),
                    )
            })
            .child(
                canvas(
                    move |b, _, _| bounds.set(b),
                    move |_, _, window, _| {
                        // While scrubbing, the window gets the pointer, so the
                        // drag goes on outside the thin bar (as in the timeline).
                        if !scrubbing {
                            return;
                        }
                        let moved = this.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if !phase.bubble() {
                                return;
                            }
                            let _ = moved.update(cx, |s, cx| {
                                if ev.pressed_button == Some(MouseButton::Left) {
                                    s.scrub_to(ev.position.x, cx);
                                } else {
                                    // The release happened outside the window.
                                    s.scrubbing = false;
                                    s.scrub_hover = None;
                                    s.seek(s.position, cx);
                                }
                            });
                        });
                        let released = this.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase.bubble() {
                                let _ = released.update(cx, |s, cx| {
                                    if s.scrubbing {
                                        s.scrubbing = false;
                                        // The release may be off the bar: drop the
                                        // time tip; a move over the bar shows it again.
                                        s.scrub_hover = None;
                                        s.seek(s.position, cx);
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .w_full()
                    .h(SCRUB_BAR)
                    .rounded_full()
                    .bg(look.c(|p| p.border)),
            )
            // Taller than the bar, so a marker shows on the played part too.
            .children(self.markers().iter().map(|m| {
                div()
                    .absolute()
                    .left(relative(edit::fraction(*m, self.duration())))
                    .w(gpui_kit::px(2.))
                    .h(SCRUB_THUMB)
                    .rounded_full()
                    .bg(look.accent())
            }))
            .child(self.live_view(LivePart::Scrubber))
            .test_support()
    }

    /// Over the scrubber: the played part, the thumb and the time tip.
    pub(super) fn render_scrub_live(&self, look: &Look, window: &Window) -> AnyElement {
        let ready = self.phase == Phase::Ready;
        let played = edit::fraction(self.position, self.duration());
        let tip = self.time_tip(self.scrub_bounds.get(), look, window);
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .child(
                div().relative().w_full().h(SCRUB_BAR).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(relative(played))
                        .rounded_full()
                        .bg(look.accent()),
                ),
            )
            .when(ready, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(relative(played))
                        .ml(SCRUB_THUMB_SHIFT)
                        .size(SCRUB_THUMB)
                        .rounded_full()
                        .bg(look.accent()),
                )
            })
            .children(tip.filter(|_| ready).map(|tip| tip.bottom(SCRUB_HIT)))
            .into_any_element()
    }

    /// Play, the timecode, the trim tools, the preview volume and full
    /// screen.
    pub(super) fn render_transport(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let duration = self.duration();
        let ready = self.phase == Phase::Ready;
        let (icon, label) = if self.playing {
            (IconName::Pause, t("Pause (Space)"))
        } else {
            (IconName::Play, t("Play (Space)"))
        };
        let trim = self.trim();
        let busy = self.clip_job().is_some();
        let editable = ready && !busy && trim.is_some() && !self.fullscreen;
        let can_split = self.can_split();
        let (can_undo, can_redo) = self
            .editor
            .as_ref()
            .map_or((false, false), |e| (!e.undo.is_empty(), !e.redo.is_empty()));
        let modified = trim.as_ref().is_some_and(|t| !t.is_full());
        let tool = |id: &'static str| Button::new(id).ghost().small();
        let divider = || {
            div()
                .w(size::HAIRLINE)
                .h(space::LG)
                .bg(look.c(|p| p.border))
        };
        h_flex()
            .id("transport")
            .flex_shrink_0()
            // A narrow window or a large interface size takes a second line.
            .flex_wrap()
            .min_h(size::BAR)
            .py(space::XS)
            .px(space::MD)
            .gap(space::XS)
            .child(
                Button::new("play")
                    .ghost()
                    .icon(icon)
                    .tooltip(label)
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            )
            .child(
                h_flex()
                    .id("timecode")
                    .flex_shrink_0()
                    .mr(space::SM)
                    .font_features(crate::fonts::tnum())
                    .text_size(text::BODY)
                    .child(self.live_view(LivePart::Time))
                    .child(
                        div()
                            .text_color(look.c(|p| p.text_muted))
                            .child(format!(" / {}", format_timecode(duration))),
                    ),
            )
            .when(!self.fullscreen, |el| {
                el.child(divider())
                    .child(
                        tool("split-trim")
                            .icon(Icon::new(Lucide::Scissors))
                            .label(t("Split"))
                            .tooltip(if can_split {
                                t("Split the kept part at the playhead (S)")
                            } else {
                                t("Move the playhead inside a kept part to split it")
                            })
                            .disabled(!can_split)
                            .on_click(cx.listener(|this, _, _, cx| this.split_at_playhead(cx))),
                    )
                    .child(
                        tool("undo")
                            .icon(Icon::new(Lucide::Undo2))
                            .tooltip(t("Undo"))
                            .disabled(!editable || !can_undo)
                            .on_click(cx.listener(|this, _, _, cx| this.undo_edit(false, cx))),
                    )
                    .child(
                        tool("redo")
                            .icon(Icon::new(Lucide::Redo2))
                            .tooltip(t("Redo"))
                            .disabled(!editable || !can_redo)
                            .on_click(cx.listener(|this, _, _, cx| this.undo_edit(true, cx))),
                    )
                    .child(
                        tool("mark-in")
                            .icon(Icon::new(IconName::ArrowLeft))
                            .label(t("In"))
                            .tooltip(t("Set In at the playhead (I)"))
                            .disabled(!editable)
                            .on_click(cx.listener(|this, _, _, cx| this.mark_in(cx))),
                    )
                    .child(
                        // The arrow follows the label: `Out →`.
                        tool("mark-out")
                            .child(
                                h_flex()
                                    .gap(space::XS)
                                    .child(t("Out"))
                                    .child(Icon::new(IconName::ArrowRight).small()),
                            )
                            .tooltip(t("Set Out at the playhead (O)"))
                            .disabled(!editable)
                            .on_click(cx.listener(|this, _, _, cx| this.mark_out(cx))),
                    )
                    .child(
                        tool("reset-trim")
                            .icon(Icon::new(Lucide::RotateCcw))
                            .tooltip(t("Reset trim to the full clip"))
                            .disabled(!editable || !modified)
                            .on_click(cx.listener(|this, _, _, cx| this.reset_trim(cx))),
                    )
                    .child(
                        tool("loop")
                            .icon(Icon::new(Lucide::Repeat))
                            .tooltip(t("Loop inside the kept parts"))
                            .selected(self.looping)
                            .when(self.looping, |b| b.text_color(look.accent()))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_loop(cx))),
                    )
                    .child(divider())
                    .child(
                        tool("censor-add-btn")
                            .label(t("Censor"))
                            .tooltip(t("Add a censor box at the playhead"))
                            .disabled(!editable)
                            .selected(
                                self.editor
                                    .as_ref()
                                    .is_some_and(|e| !e.effects.censors.is_empty()),
                            )
                            .when(
                                self.editor
                                    .as_ref()
                                    .is_some_and(|e| !e.effects.censors.is_empty()),
                                |b| b.text_color(look.accent()),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.add_censor(cx))),
                    )
                    .child(
                        tool("crop-toggle-btn")
                            .label(t("Crop"))
                            .tooltip(t("Crop or zoom the video"))
                            .disabled(!editable)
                            .selected(self.editor.as_ref().is_some_and(|e| {
                                e.crop_editing || e.effects.crop.is_some_and(|c| !c.is_full_frame())
                            }))
                            .when(
                                self.editor.as_ref().is_some_and(|e| {
                                    e.crop_editing
                                        || e.effects.crop.is_some_and(|c| !c.is_full_frame())
                                }),
                                |b| b.text_color(look.accent()),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_crop_editing(cx))),
                    )
                    .child(self.render_speed_control(look, cx))
                    .child(
                        tool("save-frame")
                            .icon(Icon::new(Lucide::Camera))
                            .tooltip(t("Save this frame as a PNG, without edits (P)"))
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.save_frame(cx))),
                    )
            })
            .child(
                h_flex()
                    .flex_shrink_0()
                    .ml_auto()
                    .gap(space::XS)
                    .child(self.render_volume(look, cx))
                    .child(self.render_fullscreen_button(cx)),
            )
    }

    fn render_fullscreen_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, tip) = if self.fullscreen {
            (IconName::Minimize, t("Exit full screen (F)"))
        } else {
            (IconName::Maximize, t("Full screen (F)"))
        };
        Button::new("fullscreen")
            .ghost()
            .w(size::TARGET)
            .h(size::TARGET)
            .child(Icon::new(icon).w(size::ICON).h(size::ICON))
            .accessibility_label(t("Full screen"))
            .tooltip(tip)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_fullscreen(window, cx)))
    }

    /// The controls over the picture in full screen. They fade out after
    /// `CONTROLS_HIDE` without pointer movement and back in on movement.
    pub(super) fn render_overlay(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.controls_shown();
        let motion = Motion::Reveal.duration(cx.reduce_motion());
        v_flex()
            .id("fullscreen-controls")
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .bg(look.c(|p| p.panel))
            .child(self.render_scrubber(look, cx))
            .child(self.render_transport(look, cx))
            .with_animation(
                ("fullscreen-controls", usize::from(shown)),
                Animation::new(motion).with_easing(Motion::ease),
                move |el, t| el.opacity(if shown { t } else { 1.0 - t }),
            )
    }

    fn render_volume(&self, look: &Look, cx: &mut Context<Self>) -> impl IntoElement {
        let silent = self.muted || self.volume == 0;
        let (icon, tip) = if self.muted {
            (VOLUME_X, t("Unmute (M)"))
        } else if self.volume == 0 {
            (VOLUME_X, t("Mute (M)"))
        } else {
            (VOLUME_ON, t("Mute (M)"))
        };
        h_flex()
            .id("volume")
            .flex_shrink_0()
            .gap(space::SM)
            .child(
                Button::new("mute")
                    .ghost()
                    .w(size::TARGET)
                    .h(size::TARGET)
                    .child(reveal(
                        Icon::empty().path(icon).w(size::ICON).h(size::ICON),
                        ("volume-icon", usize::from(silent)),
                        cx,
                    ))
                    .accessibility_label(t("Mute"))
                    .tooltip(tip)
                    .selected(self.muted)
                    .toggled(self.muted)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_volume_mute(cx))),
            )
            .when_some(self.volume_slider.as_ref(), |el, slider| {
                el.child(
                    div().w(player::VOLUME_W).child(
                        Slider::new(slider)
                            .horizontal()
                            .text_color(look.c(|p| p.text))
                            .disabled(self.muted)
                            .accessibility_label(t("Volume")),
                    ),
                )
            })
            .text_color(look.c(|p| p.text_muted))
    }
}
