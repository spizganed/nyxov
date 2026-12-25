//! Recording a hotkey or shortcut, and its rows.

use super::*;

impl Setup {
    pub(super) fn start_key_recording(
        &mut self,
        target: KeyTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recording_key = Some(target);
        self.key_error = None;
        // A click elsewhere takes the focus: without it no key would arrive.
        self.key_blur = Some(cx.on_focus_out(&self.key_focus, window, |this, _, _, cx| {
            this.recording_key = None;
            this.key_error = None;
            cx.notify();
        }));
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// The warnings for the key of `field`: id and text. A bare key, a
    /// combo the desktop keeps, a key another app holds.
    pub(super) fn key_warnings(&self, field: HotkeyField) -> Vec<(&'static str, String)> {
        let text = field.key(&self.draft.hotkey);
        let Ok(hotkey) = Hotkey::parse(text) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if self.opts.session == Session::Wayland && hotkey.is_mouse() && !self.draft.hotkey.evdev {
            out.push((
                "wayland-mouse-hotkey",
                t("Wayland does not allow mouse buttons for shortcuts. Pick a keyboard key, or enable Input devices.").to_string(),
            ));
        }
        if hotkey.types_text_bare() {
            out.push((
                "bare-key",
                t("Typing this key in a game or chat also saves a clip.").to_string(),
            ));
        }
        if hotkey.desktop_reserved() {
            out.push((
                "reserved-key",
                tf("Your desktop may keep {0} for itself.", &[&hotkey.label()]),
            ));
        }
        let busy = self.info.as_ref().is_some_and(|i| i.hotkey.busy);
        if busy && field == HotkeyField::Save && *text == self.saved.hotkey.save_clip {
            out.push((
                "busy-key",
                tf(
                    "Another app uses {0} (maybe NVIDIA Instant Replay). Pick another key or turn it off there.",
                    &[&hotkey.label()],
                ),
            ));
        }
        out.retain(|(id, _)| self.notices.shown(id));
        out
    }

    /// The mouse way out of a key recorder.
    pub(super) fn cancel_key_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("cancel-key")
            .ghost()
            .xsmall()
            .icon(IconName::Close)
            .tooltip(t("Cancel"))
            .on_click(cx.listener(|this, _, window, cx| this.stop_key_recording(window, cx)))
    }

    pub(in crate::ui) fn stop_key_recording(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recording_key = None;
        self.key_error = None;
        self.key_blur = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn on_mouse_key(
        &mut self,
        btn: MouseButton,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(KeyTarget::Daemon(field)) = self.recording_key else {
            return;
        };
        let key = match btn {
            MouseButton::Middle => "Mouse3",
            MouseButton::Navigate(NavigationDirection::Back) => "Mouse4",
            MouseButton::Navigate(NavigationDirection::Forward) => "Mouse5",
            _ => return,
        };
        cx.stop_propagation();
        let mods = Mods {
            ctrl: ev.modifiers.control,
            alt: ev.modifiers.alt,
            shift: ev.modifiers.shift,
            logo: ev.modifiers.platform,
        };
        match setup::hotkey_text(mods, key) {
            Ok(text) => {
                *field.key_mut(&mut self.draft.hotkey) = text;
                self.notices.reset_dismissed();
                self.stop_key_recording(window, cx);
            }
            Err(e) => {
                self.key_error = Some(e);
                cx.notify();
            }
        }
    }

    pub(super) fn on_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.recording_key else {
            return;
        };
        cx.stop_propagation();
        let k = &ev.keystroke;
        if k.key == "escape" && !k.modifiers.modified() {
            self.stop_key_recording(window, cx);
            return;
        }
        let mods = Mods {
            ctrl: k.modifiers.control,
            alt: k.modifiers.alt,
            shift: k.modifiers.shift,
            logo: k.modifiers.platform,
        };
        // The desktop owns the keyboard keys here: only a mouse button helps.
        let portal =
            (self.info.as_ref()).is_some_and(|i| i.hotkey.backend == HotkeyBackend::Portal);
        let result = match target {
            KeyTarget::Daemon(HotkeyField::Save)
                if portal && self.opts.session == Session::Wayland =>
            {
                Err(t(
                    "Click Change shortcut to pick a new key in your desktop's shortcut dialog.",
                ))
            }
            KeyTarget::Daemon(field) => setup::hotkey_text(mods, &k.key).map(|text| {
                *field.key_mut(&mut self.draft.hotkey) = text;
            }),
            KeyTarget::App(ix) => match setup::shortcut_text(mods, &k.key) {
                // A bare modifier: wait for the key.
                None => return,
                Some(key) => self.set_shortcut(ix, Some(key), cx),
            },
        };
        match result {
            Ok(()) => {
                // A new pick gets its warnings again.
                self.notices.reset_dismissed();
                self.stop_key_recording(window, cx)
            }
            Err(e) => {
                self.key_error = Some(e);
                cx.notify();
            }
        }
    }

    /// Bind in-app shortcut `ix` to `key` (`None`: its default). Another
    /// shortcut on the same key is an error.
    pub(super) fn set_shortcut(
        &mut self,
        ix: usize,
        key: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let shortcut = &crate::ui::SHORTCUTS[ix];
        let key = key.unwrap_or_else(|| shortcut.key.to_string());
        let taken = crate::ui::SHORTCUTS
            .iter()
            .enumerate()
            .any(|(i, s)| i != ix && s.key_in(&self.shortcuts) == key)
            || key != shortcut.key && crate::ui::key_in_use(&key, &*(shortcut.action)(), cx);
        if taken {
            return Err(crate::i18n::t("Another shortcut uses this key."));
        }
        if key == shortcut.key {
            self.shortcuts.remove(shortcut.id);
        } else {
            self.shortcuts.insert(shortcut.id.to_string(), key);
        }
        cx.emit(SetupEvent::Shortcuts(self.shortcuts.clone()));
        cx.notify();
        Ok(())
    }

    pub(super) fn key_row(
        &self,
        field: HotkeyField,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = field.key(&self.draft.hotkey);
        let save = field == HotkeyField::Save;
        let bound = self.info.as_ref().map(|i| &i.hotkey);
        let portal = bound.is_some_and(|b| b.backend == HotkeyBackend::Portal);
        // On Wayland the desktop owns the save key. Once the portal binds
        // the other keys it owns them too: a recorded key only applies
        // to a key the portal does not know yet.
        // evdev reads the key of the config, so it can be recorded here.
        let evdev = bound.is_some_and(|b| b.backend == HotkeyBackend::Evdev);
        let wayland = self.opts.session == Session::Wayland
            && ((save && !evdev) || (portal && !key.is_empty()));
        let trigger = bound.and_then(|b| match field {
            HotkeyField::Save => b.trigger.as_ref(),
            HotkeyField::ToggleBuffer => b.buffer_trigger.as_ref(),
            HotkeyField::ToggleRecording => b.recording_trigger.as_ref(),
            HotkeyField::SaveLast => b.save_last_trigger.as_ref(),
            HotkeyField::Marker => b.marker_trigger.as_ref(),
        });
        let shown = trigger.filter(|_| wayland).unwrap_or(key);
        let caps = h_flex().gap(space::XS).children(
            setup::parse_hotkey(shown)
                .unwrap_or_else(|_| vec![shown.clone()])
                .into_iter()
                .filter(|part| !part.is_empty())
                .map(|part| keycap(part, look)),
        );
        let recording = self.recording_key == Some(KeyTarget::Daemon(field));
        let control: AnyElement = if wayland && !recording {
            let status: SharedString = match (bound.map(|b| b.backend), trigger) {
                (Some(HotkeyBackend::Portal), Some(t)) => {
                    crate::i18n::tf("Your desktop binds it as {0}.", &[t]).into()
                }
                (Some(HotkeyBackend::Evdev), Some(t)) if save => {
                    crate::i18n::tf("Nyxov reads it from the input devices as {0}.", &[t]).into()
                }
                (Some(_), _) if !save => {
                    crate::i18n::t("Your desktop has no key for it yet.").into()
                }
                (Some(_), _) => crate::i18n::t(
                    "Could not bind the key. Bind `nyxov clip` in your desktop's shortcut settings.",
                )
                .into(),
                (None, _) => {
                    crate::i18n::t("The recorder asks your desktop for this key when it starts.")
                        .into()
                }
            };
            let portal_note = save.then(|| {
                let text = if portal {
                    crate::i18n::t(
                        "Click Change shortcut to pick a new key in your desktop's shortcut dialog.",
                    )
                } else {
                    crate::i18n::t(
                        "On Wayland your desktop owns global keys, so Nyxov cannot record one. Change it in the shortcut settings of your desktop (Nyxov, Save a Nyxov clip), or bind `nyxov clip` in Sway, Hyprland or COSMIC.",
                    )
                };
                self.notice_el("wayland-portal-shortcuts", text, look, cx)
            }).flatten();
            let caps_row = h_flex()
                .gap(space::SM)
                .items_center()
                .child(caps)
                .when(portal, |el| {
                    el.child(
                        Button::new(("hotkey-configure", field as usize))
                            .outline()
                            .label(crate::i18n::t("Change shortcut"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(SetupEvent::ConfigureShortcuts);
                            })),
                    )
                })
                // The recorder reads a mouse button itself, next to the keys
                // of the desktop.
                .when(portal && save && self.draft.hotkey.evdev, |el| {
                    el.child(
                        Button::new("mouse-key")
                            .outline()
                            .label(t("Use a mouse button"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_key_recording(KeyTarget::Daemon(field), window, cx)
                            })),
                    )
                })
                .children(portal_note);
            v_flex()
                .id(("hotkey-wayland", field as usize))
                // The long note wraps instead of leaving the card.
                .max_w_full()
                .gap(space::SM)
                .child(caps_row)
                .child(note(status, look))
                .test_support()
                .into_any_element()
        } else if recording {
            v_flex()
                .gap(space::SM)
                .child(
                    h_flex()
                        .id("key-recorder")
                        .track_focus(&self.key_focus)
                        .key_context("KeyRecorder")
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            this.on_key(ev, window, cx)
                        }))
                        .on_mouse_down(
                            MouseButton::Middle,
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                this.on_mouse_key(MouseButton::Middle, ev, window, cx)
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Navigate(NavigationDirection::Back),
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                this.on_mouse_key(
                                    MouseButton::Navigate(NavigationDirection::Back),
                                    ev,
                                    window,
                                    cx,
                                )
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Navigate(NavigationDirection::Forward),
                            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                this.on_mouse_key(
                                    MouseButton::Navigate(NavigationDirection::Forward),
                                    ev,
                                    window,
                                    cx,
                                )
                            }),
                        )
                        .w(size::FIELD_W)
                        .h(size::TARGET)
                        .px(space::MD)
                        .gap(space::SM)
                        .border_2()
                        .border_color(look.c(|p| p.focus))
                        .rounded(size::RADIUS)
                        .bg(look.c(|p| p.canvas))
                        .child(
                            div()
                                .flex_1()
                                .text_size(text::BODY)
                                .text_color(look.c(|p| p.text))
                                .child(crate::i18n::t("Press the new key")),
                        )
                        .child(note(crate::i18n::t("Esc cancels"), look))
                        .child(self.cancel_key_button(cx))
                        .test_support(),
                )
                .when_some(self.key_error, |el, e| {
                    el.child(error_line("key-error", e, look))
                })
                .into_any_element()
        } else {
            h_flex()
                .gap(space::MD)
                .child(caps)
                .child(
                    Button::new(field.change_id())
                        .outline()
                        .label(t("Change"))
                        .tooltip(if save {
                            crate::i18n::t("Record a new save key")
                        } else {
                            crate::i18n::t("Record a new key")
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_key_recording(KeyTarget::Daemon(field), window, cx)
                        })),
                )
                .map(|el| {
                    let clear = Button::new(("clear-key", field as usize))
                        .ghost()
                        .label(t("Clear"));
                    if !save && !key.is_empty() {
                        el.child(clear.tooltip(crate::i18n::t("Remove this key")).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.edit(cx, |c| field.key_mut(&mut c.hotkey).clear())
                            }),
                        ))
                    } else if matches!(self.mode, Mode::Settings(_)) {
                        // An empty slot keeps the Change buttons of the
                        // Hotkeys card in one column.
                        el.child(div().invisible().child(clear))
                    } else {
                        el
                    }
                })
                .into_any_element()
        };
        let (icon, title, desc) = match field {
            HotkeyField::Save => (
                Lucide::Save,
                t("Save key"),
                t("Press it in a game to save the last moments."),
            ),
            HotkeyField::ToggleBuffer => (
                Lucide::Pause,
                t("Pause key"),
                t("Pauses or resumes the replay buffer. Empty: no key."),
            ),
            HotkeyField::ToggleRecording => (
                Lucide::CircleDot,
                t("Recording key"),
                t("Starts or stops a full recording. Empty: no key."),
            ),
            HotkeyField::SaveLast => (
                Lucide::Timer,
                t("Short save key"),
                t("Saves only the last seconds of the replay. Empty: no key."),
            ),
            HotkeyField::Marker => (
                Lucide::Bookmark,
                t("Marker key"),
                t("Marks a moment in a full recording, to find it in the editor. Empty: no key."),
            ),
        };
        let warnings = self.key_warnings(field);
        let control = if warnings.is_empty() {
            control
        } else {
            h_flex()
                .max_w_full()
                .gap(space::XS)
                .children(
                    warnings
                        .into_iter()
                        .filter_map(|(id, text)| self.notice_el(id, text, look, cx)),
                )
                .child(control)
                .into_any_element()
        };
        let default = field
            .key(&nyxov_core::config::HotkeyConfig::default())
            .clone();
        let control = self.with_revert(
            control,
            field.change_id(),
            *key != default,
            move |this, cx| this.edit(cx, |c| *field.key_mut(&mut c.hotkey) = default.clone()),
            cx,
        );
        if wayland {
            setting_block((icon, title), Some(desc.into()), control, look).into_any_element()
        } else {
            setting_row((icon, title), Some(desc.into()), control, look).into_any_element()
        }
    }

    /// Read the save key from `/dev/input`. Linux only.
    pub(super) fn evdev_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let evdev = self.draft.hotkey.evdev;
        let sign = evdev
            .then(|| {
                let text = t("Reading input devices may conflict with some anti-cheat software.");
                self.notice_el("evdev-anticheat", text, look, cx)
            })
            .flatten();
        setting_row_open(
            (Lucide::Keyboard, t("Input devices")),
            t("For desktops without shortcut support. Not for anti-cheat games."),
            h_flex().gap(space::SM).children(sign).child(
                self.with_revert(
                    switch("evdev", t("Input devices"), evdev)
                        .tooltip(t("Read the save key from the input devices"))
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.edit(cx, |c| c.hotkey.evdev = on);
                        })),
                    "evdev",
                    evdev != Config::default().hotkey.evdev,
                    |this, cx| this.edit(cx, |c| c.hotkey.evdev = Config::default().hotkey.evdev),
                    cx,
                ),
            ),
            look,
        )
        .into_any_element()
    }
}
