//! Settings rows for the audio tracks and the microphone.

use super::*;

impl Setup {
    pub(in crate::ui::setup) fn audio_preset_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.draft.audio_preset;
        // What each preset records, as icons.
        let icons = |preset| -> &'static [Lucide] {
            match preset {
                AudioPreset::Separate => &[Lucide::AudioLines, Lucide::Mic],
                AudioPreset::GameDiscordMic => &[Lucide::Gamepad2, Lucide::Headset, Lucide::Mic],
                AudioPreset::GameMic => &[Lucide::Gamepad2, Lucide::Mic],
                AudioPreset::GameOnly => &[Lucide::Gamepad2],
                AudioPreset::SingleTrack => &[Lucide::AudioWaveform],
            }
        };
        let presets = [
            (
                AudioPreset::Separate,
                t("Separate tracks"),
                t("Every app and your mic on its own track."),
            ),
            (
                AudioPreset::GameDiscordMic,
                t("Game + Discord + Mic"),
                t("Game, voice chat and mic. Skips browsers and music."),
            ),
            (
                AudioPreset::GameMic,
                t("Game + Mic"),
                t("Game and mic only. Skips Discord, browsers and music."),
            ),
            (
                AudioPreset::GameOnly,
                t("Game only"),
                t("Only game sound. No mic, chat, browser or music."),
            ),
            (
                AudioPreset::SingleTrack,
                t("One track"),
                t("Everything mixed into a single audio track."),
            ),
        ];
        let picked = presets.iter().position(|(p, ..)| *p == current);
        let options = presets
            .into_iter()
            .enumerate()
            .map(|(ix, (preset, title, desc))| {
                let on = current == preset;
                let el = h_flex().id(("audio-preset", ix));
                control(el, Role::RadioButton, title, on, look)
                    .w_full()
                    .gap(space::MD)
                    .px(space::MD)
                    .py(space::SM)
                    .cursor_pointer()
                    .border_1()
                    // The picked row shows the mark behind it.
                    .border_color(if on {
                        transparent_black()
                    } else {
                        look.c(|p| p.border)
                    })
                    .rounded(size::RADIUS_LG)
                    .child(h_flex().w(size::PRESET_ICONS_W).gap(space::XS).children(
                        icons(preset).iter().map(|i| {
                            Icon::new(*i).small().text_color(if on {
                                look.accent()
                            } else {
                                look.c(|p| p.text_muted)
                            })
                        }),
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(text::BODY)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(look.c(|p| p.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(desc),
                    )
                    .hover(|s| {
                        s.bg(if on {
                            transparent_black()
                        } else {
                            look.c(|p| p.hover)
                        })
                    })
                    .tooltip(move |window, cx| Tooltip::new(desc).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |c| {
                            c.audio_preset = preset;
                            let (split, mic) = match preset {
                                AudioPreset::Separate
                                | AudioPreset::GameDiscordMic
                                | AudioPreset::GameMic => (true, true),
                                AudioPreset::GameOnly => (true, false),
                                AudioPreset::SingleTrack => (false, true),
                            };
                            c.audio_split = split;
                            c.record_mic = mic;
                        });
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let mark = div()
            .rounded(size::RADIUS_LG)
            .border_1()
            .border_color(look.accent())
            .bg(look.c(|p| p.canvas));
        marked(
            v_flex().w_full().gap(space::XS),
            "audio-presets",
            picked,
            mark,
            options,
        )
        .into_any_element()
    }

    pub(in crate::ui::setup) fn record_mic_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.draft.record_mic;
        let default = Config::default().record_mic;
        setting_row(
            (Lucide::Mic, t("Record microphone")),
            Some(t("Off: no Mic track and the microphone is not opened.").into()),
            self.with_revert(
                switch("record-mic", t("Record microphone"), on)
                    .tooltip(t("Record the microphone as its own track"))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.record_mic = on);
                    })),
                "record-mic",
                on != default,
                move |this, cx| this.edit(cx, |c| c.record_mic = default),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    pub(in crate::ui::setup) fn mic_noise_suppression_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.draft.mic_noise_suppression;
        let default = Config::default().mic_noise_suppression;
        setting_row(
            (Lucide::AudioWaveform, t("Mic noise suppression")),
            Some(t("Reduce background noise on the microphone (RNNoise).").into()),
            self.with_revert(
                switch("mic-noise-suppression", t("Mic noise suppression"), on)
                    .tooltip(t("Reduce background noise on the microphone (RNNoise)."))
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.mic_noise_suppression = on);
                    })),
                "mic-noise-suppression",
                on != default,
                move |this, cx| this.edit(cx, |c| c.mic_noise_suppression = default),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// "Jarvis, clip that". Nothing where it cannot work.
    pub(in crate::ui::setup) fn voice_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if !crate::voice::offered() {
            return Vec::new();
        }
        let on = self.draft.voice_save;
        let about = tf(
            "Say \"Jarvis, clip that\", or your own English words, and Nyxov saves a clip. It listens on this PC only, nothing is sent anywhere. The first time it downloads {0} MB. While on, it needs about 200 MB of memory.",
            &[&crate::voice::DOWNLOAD_MB],
        );
        let hint = if self.voice_busy {
            Some(t("Downloading the speech recognition"))
        } else {
            (!self.draft.record_mic).then(|| t("Needs \"Record microphone\"."))
        };
        let below = v_flex()
            .w_full()
            .gap(space::XS)
            .children(hint.map(|h| note(h, look)))
            .children((self.inputs.phrase.as_ref().filter(|_| on)).map(Input::new))
            .children(
                (self.voice_error.as_ref()).map(|e| error_line("voice-error", e.clone(), look)),
            );
        let row = setting_row(
            (Lucide::AudioLines, t("Save by voice")),
            Some(about.into()),
            self.with_revert(
                switch("voice-save", t("Save by voice"), on)
                    .on_click(cx.listener(|this, on: &bool, _, cx| this.set_voice(*on, cx))),
                "voice-save",
                on,
                |this, cx| this.set_voice(false, cx),
                cx,
            ),
            look,
        );
        let mut rows = vec![row.into_any_element()];
        if hint.is_some() || on || self.voice_error.is_some() {
            rows.push(below.into_any_element());
        }
        rows
    }

    /// Turn it on when the speech recognition is there: the first time it
    /// comes from the net.
    fn set_voice(&mut self, on: bool, cx: &mut Context<Self>) {
        self.voice_error = None;
        if on && (self.voice_busy || !self.draft.record_mic) {
            return;
        }
        if !on || crate::voice::installed() {
            return self.edit(cx, |c| c.voice_save = on);
        }
        self.voice_busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = (cx.background_executor())
                .spawn(async { crate::voice::install() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.voice_busy = false;
                match done {
                    Ok(()) => this.edit(cx, |c| c.voice_save = true),
                    Err(e) => this.voice_error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::ui::setup) fn mic_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let control: AnyElement = match &self.sources {
            Sources::Loading => h_flex()
                .id("mics-loading")
                .gap(space::SM)
                .child(reveal(
                    div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                    "mics-loading-spin",
                    cx,
                ))
                .child(note(t("Looking for microphones"), look))
                .into_any_element(),
            Sources::Failed(e) => {
                error_line("mics-error", format!("{e}."), look).into_any_element()
            }
            Sources::Ready(sources) if sources.is_empty() => note(
                t("No input microphones found. Nyxov records your system default microphone."),
                look,
            )
            .id("mics-empty")
            .into_any_element(),
            Sources::Ready(sources) => v_flex()
                .id("mic-list")
                .w_full()
                .gap(space::XS)
                .children(sources.iter().enumerate().map(|(ix, source)| {
                    let selected = source.is_default
                        || (self.mic_device.as_deref() == Some(source.name.as_str())
                            && !sources.iter().any(|s| s.is_default));
                    let source_clone = source.clone();
                    Button::new(("mic-source", ix))
                        .ghost()
                        .w_full()
                        .selected(selected)
                        .when(selected, |b| b.bg(look.c(|p| p.selected)))
                        .child(
                            h_flex()
                                .w_full()
                                .gap(space::SM)
                                .child(div().size(size::ICON).flex_shrink_0().when(
                                    selected,
                                    |el| {
                                        el.child(
                                            Icon::new(IconName::Check)
                                                .small()
                                                .text_color(look.c(|p| p.text)),
                                        )
                                    },
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(text::BODY)
                                        .text_color(look.c(|p| p.text))
                                        .child(source.description.clone()),
                                ),
                        )
                        .tooltip(tf("Use {0} as the Mic track input", &[&source.description]))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_mic(source_clone.clone(), cx);
                        }))
                }))
                .when_some(self.mic_error.clone(), |el, e| {
                    el.child(error_line("mic-error", e, look))
                })
                .test_support()
                .into_any_element(),
        };
        setting_block(
            (Lucide::Headset, t("Microphone")),
            // Windows has no public way to switch the default microphone.
            Some(if cfg!(windows) {
                t("The Mic track records the Windows default microphone. Change it in the Windows sound settings.").into()
            } else {
                t("Choose the input device recorded to the Mic track.").into()
            }),
            control,
            look,
        )
        .into_any_element()
    }
}
