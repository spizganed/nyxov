//! The text and number fields and their state.

use super::*;

impl Setup {
    pub(super) fn field_mut(&mut self, num: Num) -> Option<&mut NumField> {
        self.inputs
            .nums
            .iter_mut()
            .find(|(n, _)| *n == num)
            .map(|(_, f)| f)
    }

    /// Show the field of Custom, filled with `current`, and focus it.
    pub(super) fn pick_custom(
        &mut self,
        num: Num,
        current: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match num {
            Num::Buffer => self.custom_buffer = true,
            Num::Fps => self.custom_fps = true,
            _ => {}
        }
        if let Some(field) = self.field_mut(num) {
            field.error = None;
            field.shown = false;
            let input = field.input.clone();
            input.update(cx, |s, cx| {
                s.set_value(current.to_string(), window, cx);
                s.select_all(window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// A preset replaces the custom field: drop its error and text.
    pub(super) fn leave_custom(&mut self, num: Num) {
        match num {
            Num::Buffer => self.custom_buffer = false,
            Num::Fps => self.custom_fps = false,
            _ => {}
        }
        if let Some(field) = self.field_mut(num) {
            field.error = None;
            field.shown = false;
        }
        self.sync_inputs = true;
    }

    /// The draft changed under the fields: drop their errors and write the
    /// draft into them.
    pub(super) fn reset_fields(&mut self, cx: &mut Context<Self>) {
        self.custom_buffer = false;
        self.custom_fps = false;
        for (_, f) in &mut self.inputs.nums {
            f.error = None;
            f.shown = false;
        }
        self.sync_inputs = true;
        self.save_error = None;
        cx.notify();
    }

    /// Make the text fields. They need a window, so the first render
    /// makes them.
    pub(super) fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inputs.app.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(crate::i18n::t("Process name, e.g. cs2"))
            });
            self._subs.push(
                cx.subscribe(&input, |this, _, ev: &InputEvent, cx| match ev {
                    InputEvent::PressEnter { .. } => this.add_app(cx),
                    InputEvent::Change if this.app_error.take().is_some() => cx.notify(),
                    _ => {}
                }),
            );
            self.inputs.app = Some(input);
        }
        if self.inputs.filter.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(crate::i18n::t("Filter running apps"))
            });
            self._subs
                .push(cx.subscribe(&input, |_, _, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        cx.notify();
                    }
                }));
            self.inputs.filter = Some(input);
        }
        if self.inputs.accent.is_none() {
            let value = self.accent.clone();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(nyxov_core::i18n::DEFAULT_ACCENT)
                    .default_value(value)
            });
            self._subs
                .push(cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        let text = input.read(cx).value().trim().to_string();
                        // A half-typed colour waits; a valid one applies at once.
                        if let Some(rgb) = crate::tokens::parse_hex(&text) {
                            this.set_accent(format!("#{rgb:06X}"), false, cx);
                        }
                    }
                }));
            self.inputs.accent = Some(input);
        }
        if self.inputs.streamable.is_none() {
            let user = cx.new(|cx| InputState::new(window, cx).placeholder(t("E-mail")));
            let password = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("Password"))
                    .masked(true)
            });
            self._subs
                .push(cx.subscribe(&password, |this, _, ev: &InputEvent, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.connect_streamable(cx);
                    }
                }));
            self.inputs.streamable = Some([user, password]);
        }
        if self.inputs.dir.is_none() {
            let value = self.draft.save_dir.display().to_string();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("~/Videos/Nyxov")
                    .default_value(value)
            });
            self._subs
                .push(cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        let text = input.read(cx).value().trim().to_string();
                        this.edit(cx, |c| c.save_dir = PathBuf::from(text));
                    }
                }));
            self.inputs.dir = Some(input);
        }
        if self.inputs.phrase.is_none() {
            let value = self.draft.voice_phrase.clone();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(Config::default().voice_phrase)
                    .default_value(value)
            });
            self._subs
                .push(cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        let text = input.read(cx).value().trim().to_string();
                        this.edit(cx, |c| {
                            c.voice_phrase = match text.is_empty() {
                                true => Config::default().voice_phrase,
                                false => text,
                            }
                        });
                    }
                }));
            self.inputs.phrase = Some(input);
        }
        if self.inputs.debug_text.is_empty() {
            for key in DEBUG_TEXT {
                let value = debug_text(&mut self.draft.debug, key)
                    .clone()
                    .unwrap_or_default();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("key=value,key=value")
                        .default_value(value)
                });
                self._subs.push(
                    cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                        if let InputEvent::Change = ev {
                            let text = input.read(cx).value().trim().to_string();
                            this.edit(cx, |c| {
                                *debug_text(&mut c.debug, key) = (!text.is_empty()).then_some(text)
                            });
                        }
                    }),
                );
                self.inputs.debug_text.push((key, input));
            }
        }
        if self.inputs.cue_volume.is_none() {
            let volume = f32::from(self.draft.cue_volume);
            let slider = cx.new(|_| {
                SliderState::new()
                    .min(0.0)
                    .max(100.0)
                    .step(1.0)
                    .default_value(volume)
            });
            self._subs
                .push(cx.subscribe(&slider, |this, _, ev: &SliderEvent, cx| {
                    let (SliderEvent::Change(v) | SliderEvent::Release(v)) = ev;
                    let volume = v.start().round() as u8;
                    this.edit(cx, |c| c.cue_volume = volume);
                }));
            self.inputs.cue_volume = Some(slider);
        }
        if self.inputs.nums.is_empty() {
            for num in Num::ALL {
                let value = num
                    .get(&self.draft)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                self._subs.push(
                    cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                        let text = input.read(cx).value().to_string();
                        let parsed = num.parse(&text);
                        let Some((_, field)) = this.inputs.nums.iter_mut().find(|(n, _)| *n == num)
                        else {
                            return;
                        };
                        match ev {
                            InputEvent::Change => match parsed {
                                Ok(v) => {
                                    field.error = None;
                                    field.shown = false;
                                    this.edit(cx, |c| num.set(c, v));
                                }
                                Err(e) => {
                                    field.error = Some(e);
                                    cx.notify();
                                }
                            },
                            InputEvent::Blur => {
                                field.shown = field.error.is_some();
                                cx.notify();
                            }
                            _ => {}
                        }
                    }),
                );
                self.inputs.nums.push((
                    num,
                    NumField {
                        input,
                        placeholder: None,
                        error: None,
                        shown: false,
                    },
                ));
            }
        }
        // An empty field shows the value of the profile that is in use.
        for num in [Num::Quality, Num::Bitrate, Num::BFrames, Num::Gop] {
            let value = self.profile_num(num);
            if let Some((_, field)) = self.inputs.nums.iter_mut().find(|(n, _)| *n == num)
                && field.placeholder != value
            {
                field.placeholder = value;
                let text = value.map(|v| v.to_string()).unwrap_or_default();
                field
                    .input
                    .update(cx, |s, cx| s.set_placeholder(text, window, cx));
            }
        }
        if std::mem::take(&mut self.clear_app_input)
            && let Some(app) = &self.inputs.app
        {
            app.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if std::mem::take(&mut self.sync_inputs) {
            if let Some(accent) = &self.inputs.accent {
                let value = self.accent.clone();
                accent.update(cx, |s, cx| s.set_value(value, window, cx));
            }
            if let Some(dir) = &self.inputs.dir {
                let value = self.draft.save_dir.display().to_string();
                dir.update(cx, |s, cx| s.set_value(value, window, cx));
            }
            if let Some(phrase) = &self.inputs.phrase {
                let value = self.draft.voice_phrase.clone();
                phrase.update(cx, |s, cx| s.set_value(value, window, cx));
            }
            if let Some(slider) = &self.inputs.cue_volume {
                let volume = f32::from(self.draft.cue_volume);
                slider.update(cx, |s, cx| s.set_value(volume, window, cx));
            }
            for (key, input) in &self.inputs.debug_text {
                let value = debug_text(&mut self.draft.debug, key)
                    .clone()
                    .unwrap_or_default();
                input.update(cx, |s, cx| s.set_value(value, window, cx));
            }
            for (num, field) in &self.inputs.nums {
                let value = num
                    .get(&self.draft)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                field
                    .input
                    .update(cx, |s, cx| s.set_value(value, window, cx));
            }
        }
    }
}
