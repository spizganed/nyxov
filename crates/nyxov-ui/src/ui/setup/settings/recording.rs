//! Settings rows for capture, the encoder and the recording.

use std::time::Duration;

use super::super::direct::can_ask;
use super::*;
use crate::library::format_duration;

/// `text` with the command that works for this install: `sudo` does not
/// find the `nyxov` of an AppImage or a tarball.
fn with_program(text: &str) -> String {
    let program = std::env::var_os("APPIMAGE")
        .map(std::path::PathBuf::from)
        .or_else(|| Some(std::env::current_exe().ok()?.with_file_name("nyxov")))
        .filter(|p| !p.starts_with("/usr"));
    match program {
        Some(p) => {
            let p = crate::update::sh_quote(&p.display().to_string());
            text.replace("sudo nyxov", &format!("sudo {p}"))
        }
        None => text.into(),
    }
}

/// The state of direct capture for its settings row.
fn direct_text(state: DirectCapture) -> Option<&'static str> {
    use PortalReason::*;
    Some(match state {
        DirectCapture::Off => return None,
        DirectCapture::Waiting => t("Starts with the next recording."),
        DirectCapture::Active => t("Now: direct capture."),
        DirectCapture::Portal(reason) => match reason {
            NotSetUp => {
                t("Now: screen share. Run this once in a terminal: sudo nyxov setup-direct-capture")
            }
            NotInGroup => t("Now: screen share. Log out and in again to finish the setup."),
            OtherVersion => t(
                "Now: screen share. Nyxov was updated. Run this again in a terminal: sudo nyxov setup-direct-capture",
            ),
            Locked => t("Now: screen share, because the screen is locked."),
            LockUnknown => {
                t("Now: screen share, because the desktop does not report if the screen is locked.")
            }
            OtherSession => t("Now: screen share, because another session is on the screen."),
            Hdr => t("Now: screen share, because the monitor is in HDR mode."),
            Rotated => t("Now: screen share, because the monitor is rotated."),
            NightLight => t("Now: screen share, because Night Light is on."),
            Overlay => t("Now: screen share, because the desktop draws in several layers."),
            SeveralMonitors => t(
                "Now: screen share, because several monitors are on. Set capture.monitor in config.toml to a name such as DP-1.",
            ),
            Unsupported => t(
                "Now: screen share, because this display, GPU or desktop is not supported. The log says why.",
            ),
        },
    })
}

impl Setup {
    pub(super) fn capture_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mode_ix = match &self.draft.capture {
            CaptureMode::Desktop { .. } => 0,
            CaptureMode::Allowlist { .. } => 1,
            CaptureMode::Manual => 2,
        };
        let entity = cx.entity();
        let mode = segmented(
            "capture-mode",
            vec![
                Segment::new(t("Desktop"), t("Record the desktop all the time")),
                Segment::new(t("Specific apps"), t("Record only while a listed app runs")),
                Segment::new(
                    t("Manual"),
                    t("Record only after you press Start recording"),
                ),
            ],
            Some(mode_ix),
            size::PROVIDER_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| {
                        c.capture = match (ix, &c.capture) {
                            (0, CaptureMode::Desktop { .. })
                            | (1, CaptureMode::Allowlist { .. }) => c.capture.clone(),
                            (0, _) => CaptureMode::default(),
                            (1, _) => CaptureMode::Allowlist { apps: Vec::new() },
                            _ => CaptureMode::Manual,
                        };
                    });
                });
            },
        );
        let hint = match mode_ix {
            0 => t("Clip Discord jokes and browser moments too, no game needed."),
            1 => t("Records only while one of these apps runs."),
            _ => t(
                "Nothing records until you resume from the tray, the status bar or `nyxov resume`.",
            ),
        };
        let mode = self.with_revert(
            mode,
            "capture-mode",
            mode_ix != 0,
            |this, cx| this.edit(cx, |c| c.capture = CaptureMode::default()),
            cx,
        );
        let mut rows = vec![
            setting_row(
                (Lucide::AppWindow, t("Mode")),
                Some(hint.into()),
                mode,
                look,
            )
            .into_any_element(),
        ];
        match &self.draft.capture {
            CaptureMode::Desktop { monitor } => {
                rows.push(self.monitor_row(monitor, look, cx).into_any_element())
            }
            CaptureMode::Allowlist { apps } => {
                rows.push(self.allowlist_row(apps, look, cx).into_any_element())
            }
            CaptureMode::Manual => {}
        }
        // The helper cannot run inside a Flatpak.
        if cfg!(target_os = "linux") && std::env::var_os("FLATPAK_ID").is_none() {
            rows.push(self.direct_row(look, cx));
        }
        rows
    }

    /// Direct capture is tested on this kind of PC: KDE on Wayland with an
    /// NVIDIA card. Others get no advice to turn it on.
    pub(in crate::ui::setup) fn direct_recommended(&self) -> bool {
        cfg!(target_os = "linux")
            && std::env::var_os("FLATPAK_ID").is_none()
            && self.opts.session == setup::Session::Wayland
            && std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("KDE"))
            && (self.recommended())
                .is_some_and(|p| p.architecture.vendor == nyxov_core::Vendor::Nvidia)
    }

    pub(in crate::ui::setup) fn direct_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut hint = vec![
            t("Direct capture lets programs you run read your screen without asking. It also records windows that hide from screen sharing. Turn it on only if you accept that.")
                .to_string(),
        ];
        if self.direct_recommended() {
            hint.insert(
                0,
                t("Strongly recommended: records without the screen share dialog.").into(),
            );
        }
        let guide = matches!(self.mode, super::super::Mode::Wizard(_));
        hint.extend(match (self.direct_setup.text(), self.direct_capture) {
            (Some(text), _) => Some(text),
            (None, DirectCapture::Off) if can_ask() && !self.draft.direct_capture => {
                Some(t("Turning it on asks for your password once.").into())
            }
            // The guide runs before the recorder can say that the helper is
            // missing.
            (None, DirectCapture::Off) if guide => {
                direct_text(DirectCapture::Portal(PortalReason::NotSetUp)).map(with_program)
            }
            (None, state) => direct_text(state).map(with_program),
        });
        self.clip_switch(
            "direct-capture",
            (Lucide::Zap, t("Direct capture")),
            Some(hint.join("\n").into()),
            |c| &mut c.direct_capture,
            self.draft.direct_capture,
            Config::default().direct_capture,
            look,
            cx,
        )
    }

    pub(super) fn recording_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let profile = self.recommended().map(|p| p.recommended.clone());
        let base_buffer = profile.as_ref().map_or(60, |r| r.buffer_seconds);
        let base_fps = profile.as_ref().map_or(60, |r| r.fps);
        let base_quality = setup::base_quality(self.recommended());
        let buffer = self.draft.buffer_seconds.unwrap_or(base_buffer);
        let fps = self.draft.encode.fps.unwrap_or(base_fps);
        let buffer_custom = self.custom_buffer || !BUFFER_CHOICES.contains(&buffer);
        let fps_custom = self.custom_fps || !FPS_CHOICES.contains(&fps);
        let entity = cx.entity();
        let mut buffer_segments: Vec<Segment> = BUFFER_CHOICES
            .iter()
            .map(|s| {
                Segment::new(
                    seconds_label(*s),
                    tf("Keep the last {0}", &[&seconds_label(*s)]),
                )
            })
            .collect();
        buffer_segments.push(Segment::new(
            t("Custom"),
            t("Type a length from 5 s to 60 min"),
        ));
        let buffer_control = segmented(
            "buffer",
            buffer_segments,
            if buffer_custom {
                Some(BUFFER_CHOICES.len())
            } else {
                BUFFER_CHOICES.iter().position(|s| *s == buffer)
            },
            size::SEGMENT_W,
            look,
            move |ix, window, cx| {
                entity.update(cx, |this, cx| match BUFFER_CHOICES.get(ix) {
                    Some(&s) => {
                        this.leave_custom(Num::Buffer);
                        this.edit(cx, |c| c.buffer_seconds = (s != base_buffer).then_some(s))
                    }
                    None => this.pick_custom(Num::Buffer, buffer, window, cx),
                });
            },
        );
        let entity = cx.entity();
        let mut fps_segments: Vec<Segment> = FPS_CHOICES
            .iter()
            .map(|f| Segment::new(format!("{f}"), tf("Record at {0} frames per second", &[f])))
            .collect();
        fps_segments.push(Segment::new(
            t("Custom"),
            t("Type a rate from 1 to 240 fps"),
        ));
        let fps_control = segmented(
            "fps",
            fps_segments,
            if fps_custom {
                Some(FPS_CHOICES.len())
            } else {
                FPS_CHOICES.iter().position(|f| *f == fps)
            },
            size::SEGMENT_W,
            look,
            move |ix, window, cx| {
                entity.update(cx, |this, cx| match FPS_CHOICES.get(ix) {
                    Some(&f) => {
                        this.leave_custom(Num::Fps);
                        this.edit(cx, |c| c.encode.fps = (f != base_fps).then_some(f))
                    }
                    None => this.pick_custom(Num::Fps, fps, window, cx),
                });
            },
        );
        let entity = cx.entity();
        let buffer_storage = self.draft.buffer_storage.unwrap_or(BufferStorage::Ram);
        let storage_control = segmented(
            "buffer-storage",
            vec![
                Segment::new(
                    t("RAM (recommended)"),
                    t("Keep the replay buffer in memory"),
                ),
                Segment::new(
                    t("Disk"),
                    t("Keep the replay buffer on disk instead of RAM"),
                ),
            ],
            Some(match buffer_storage {
                BufferStorage::Ram => 0,
                BufferStorage::Disk => 1,
            }),
            size::SEGMENT_XWIDE_W,
            look,
            move |ix, _, cx| {
                let value = match ix {
                    1 => Some(BufferStorage::Disk),
                    _ => None,
                };
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.buffer_storage = value);
                });
            },
        );
        let entity = cx.entity();
        let quality = Quality::of(self.draft.encode.quality, base_quality);
        let quality_control = segmented(
            "quality",
            vec![
                Segment::new(t("Tiny"), t("The smallest files, a soft picture")),
                Segment::new(t("Small"), t("Smaller files, softer picture")),
                Segment::new(t("Balanced"), t("Best fit for your GPU")),
                Segment::new(t("High"), t("Better picture, bigger files")),
                Segment::new(t("Best"), t("The best picture, very big files")),
            ],
            quality.map(|q| q as usize),
            size::SEGMENT_MID_W,
            look,
            move |ix, _, cx| {
                let v = Quality::ALL[ix].value(base_quality);
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.encode.quality = v);
                    this.sync_inputs = true;
                });
            },
        );
        let bitrate = setup::video_bitrate_kbps(self.recommended(), &self.draft.encode);
        let buffer_hint: SharedString = match (self.capped_seconds, bitrate) {
            (Some(s), _) => tf(
                "Not enough room for the full length. The replay now holds {0}.",
                &[&format_duration(Duration::from_secs(s.into()))],
            ),
            (None, Some(kbps)) if buffer_storage == BufferStorage::Disk => {
                setup::buffer_ram_text(kbps, buffer)
            }
            (None, Some(kbps)) => tf(
                "Stored in RAM; over 2 GB uses disk. {0}",
                &[&setup::buffer_ram_text(kbps, buffer)],
            ),
            (None, None) => t("Stored in RAM; over 2 GB uses disk. Longer needs more.").to_string(),
        }
        .into();
        let quality_hint: SharedString = match (quality, self.draft.encode.quality) {
            (None, Some(v)) => tf("Now a custom value, {0}. See Advanced.", &[&v]).into(),
            _ => tf(
                "Balanced is {0} for this GPU. Lower is better.",
                &[&base_quality],
            )
            .into(),
        };
        let buffer_control = v_flex()
            .max_w_full()
            .items_end()
            .gap(space::SM)
            .child(buffer_control)
            .when(buffer_custom, |el| {
                let input = self.num_input(Num::Buffer, t("s, or m:ss"), None, look, cx);
                el.child(enter(
                    div().child(input),
                    "buffer-custom-in",
                    cx.reduce_motion(),
                ))
            });
        let fps_control = v_flex()
            .max_w_full()
            .items_end()
            .gap(space::SM)
            .child(fps_control)
            .when(fps_custom, |el| {
                let input = self.num_input(Num::Fps, "fps", None, look, cx);
                el.child(enter(
                    div().child(input),
                    "fps-custom-in",
                    cx.reduce_motion(),
                ))
            });
        let control = self.with_revert(
            buffer_control,
            "buffer",
            self.draft.buffer_seconds.is_some(),
            |this, cx| {
                this.leave_custom(Num::Buffer);
                this.edit(cx, |c| c.buffer_seconds = None);
            },
            cx,
        );
        let title = t("Replay length");
        // A replay that is shorter than asked shows as text.
        let replay_row = if self.capped_seconds.is_some() {
            setting_row_open((Lucide::Rewind, title), buffer_hint, control, look)
        } else {
            setting_row((Lucide::Rewind, title), Some(buffer_hint), control, look)
        }
        .into_any_element();
        vec![
            replay_row,
            setting_row(
                (Lucide::HardDrive, t("Replay buffer storage")),
                Some(
                    t("RAM avoids drive wear. Use Disk only for long replays with low memory.")
                        .into(),
                ),
                self.with_revert(
                    storage_control,
                    "buffer-storage",
                    self.draft.buffer_storage.is_some(),
                    |this, cx| {
                        this.edit(cx, |c| c.buffer_storage = None);
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
            self.clip_switch(
                "pause-when-locked",
                (Lucide::Lock, t("Pause when locked")),
                Some(t("Pauses the replay buffer while the PC is locked. A full recording keeps running.").into()),
                |c| &mut c.pause_when_locked,
                self.draft.pause_when_locked,
                Config::default().pause_when_locked,
                look,
                cx,
            ),
            setting_row(
                (Lucide::Gauge, t("Frame rate (FPS)")),
                Some(t("Match your game or monitor.").into()),
                self.with_revert(
                    fps_control,
                    "fps",
                    self.draft.encode.fps.is_some(),
                    |this, cx| {
                        this.leave_custom(Num::Fps);
                        this.edit(cx, |c| c.encode.fps = None);
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
            setting_row(
                (Lucide::Sparkles, t("Quality")),
                Some(quality_hint),
                self.with_revert(
                    quality_control,
                    "quality",
                    self.draft.encode.quality.is_some(),
                    |this, cx| {
                        this.edit(cx, |c| c.encode.quality = None);
                        this.sync_inputs = true;
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
        ]
    }

    /// The Encoder dropdown: Auto, each GPU, or the CPU.
    fn encoder_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let gpu = self.draft.gpu.clone();
        let software = self.draft.encode.software;
        let choices = setup::encoder_choices(&self.gpus, gpu.as_deref());
        let selected = setup::encoder_index(&choices, gpu.as_deref(), software);
        let label: SharedString = selected
            .map(|ix| choices[ix].1.clone())
            .unwrap_or_default()
            .into();
        let hint = t("Auto picks the GPU that shows your game. CPU can lower game FPS.");
        let setup = cx.entity();
        let entity = setup.clone();
        let look_copy = *look;
        let picker = gpui_kit::component::popover::Popover::new("encoder-popover")
            .rounded(size::RADIUS_LG)
            .anchor(gpui_kit::Anchor::TopRight)
            .trigger(
                Button::new("encoder-picker")
                    .outline()
                    .label(label)
                    .dropdown_caret(true)
                    .tooltip(hint)
                    .selected(self.encoder_picker_open),
            )
            .open(self.encoder_picker_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| this.set_encoder_picker_open(*open, cx));
            })
            .content(move |_, _, cx| {
                let list = v_flex()
                    .id("encoder-list")
                    .w(size::POPOVER_W)
                    .max_h(size::PICKER_H)
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(look_copy.c(|p| p.border))
                    .rounded(size::RADIUS)
                    .children(choices.iter().cloned().enumerate().map(
                        |(ix, ((value, cpu), label))| {
                            let on = Some(ix) == selected;
                            let setup = setup.clone();
                            Button::new(("encoder-option", ix))
                                .ghost()
                                .w_full()
                                .selected(on)
                                .when(on, |b| b.bg(look_copy.c(|p| p.selected)))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap(space::SM)
                                        .child(div().size(size::ICON).flex_shrink_0().when(
                                            on,
                                            |el| {
                                                el.child(
                                                    Icon::new(IconName::Check)
                                                        .small()
                                                        .text_color(look_copy.c(|p| p.text)),
                                                )
                                            },
                                        ))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(text::BODY)
                                                .text_color(look_copy.c(|p| p.text))
                                                .child(label),
                                        ),
                                )
                                .on_click(move |_, _, cx| {
                                    let value = value.clone();
                                    setup.update(cx, |this, cx| {
                                        this.encoder_picker_open = false;
                                        this.edit(cx, |c| setup::set_encoder(c, value, cpu));
                                    });
                                })
                        },
                    ))
                    .test_support();
                enter(list, "encoder-list-in", cx.reduce_motion())
            });
        let control = self.with_revert(
            picker,
            "encoder",
            gpu.is_some() || software,
            |this, cx| this.edit(cx, |c| setup::set_encoder(c, None, false)),
            cx,
        );
        let sign = software
            .then(|| {
                let text = t(
                    "CPU encoding (libx264) can lower game FPS. Switch to Auto or a GPU encoder if games slow down.",
                );
                self.notice_el("cpu-encoder", text, look, cx)
            })
            .flatten();
        setting_row(
            (Lucide::Cpu, t("Encoder")),
            Some(hint.into()),
            h_flex()
                .gap(space::SM)
                .children(sign)
                .child(self.more_link("encoder-more", FAQ_ENCODER, cx))
                .child(control),
            look,
        )
        .into_any_element()
    }

    /// The GPU summary and the Encoder dropdown.
    pub(super) fn gpu_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![self.gpu_summary(look), self.encoder_row(look, cx)];
        if cfg!(target_os = "linux") && self.gpus.iter().any(|g| g.vendor_id == 0x10de) {
            rows.push(self.nvidia_p0_row(look, cx));
        }
        rows
    }

    /// Linux + NVIDIA: the driver app profile that keeps the card in P0
    /// while recording (`[encode] nvidia_keep_p0`).
    fn nvidia_p0_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let on = self.draft.encode.nvidia_keep_p0;
        let default = Config::default().encode.nvidia_keep_p0;
        setting_row(
            (Lucide::Rocket, t("Full GPU speed (NVIDIA)")),
            Some(
                t("Keeps your NVIDIA card at full memory speed while recording, for a few more FPS in games.")
                    .into(),
            ),
            self.with_revert(
                switch("nvidia-keep-p0", t("Full GPU speed (NVIDIA)"), on)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.edit(cx, |c| c.encode.nvidia_keep_p0 = on);
                    })),
                "nvidia-keep-p0",
                on != default,
                move |this, cx| this.edit(cx, |c| c.encode.nvidia_keep_p0 = default),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// A number field with its unit and, after the user left it, its error.
    pub(super) fn num_input(
        &self,
        num: Num,
        unit: &'static str,
        disabled: Option<&'static str>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((_, field)) = self.inputs.nums.iter().find(|(n, _)| *n == num) else {
            return div().into_any_element();
        };
        v_flex()
            .items_end()
            .gap(space::XS)
            .child(
                h_flex()
                    .gap(space::XS)
                    .child(self.step_button(num, false, disabled.is_some(), cx))
                    .child(
                        div().w(size::NUMBER_W).child(
                            Input::new(&field.input)
                                .id(("num-input", num as usize))
                                .disabled(disabled.is_some()),
                        ),
                    )
                    .child(self.step_button(num, true, disabled.is_some(), cx))
                    .when(!unit.is_empty(), |el| el.child(note(unit, look))),
            )
            .when(field.shown, |el| {
                el.children(
                    field
                        .error
                        .clone()
                        .map(|e| error_line(("num-error", num as usize), e, look).test_support()),
                )
            })
            .into_any_element()
    }

    /// The small minus or plus of a number field.
    fn step_button(
        &self,
        num: Num,
        up: bool,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (id, icon, sign) = if up {
            ("num-more", IconName::Plus, "+")
        } else {
            ("num-less", IconName::Minus, "\u{2212}")
        };
        Button::new((id, num as usize))
            .outline()
            .small()
            .icon(icon)
            .tooltip(format!("{sign}{}", num.step()))
            .disabled(disabled)
            .on_click(cx.listener(move |this, _, _, cx| {
                let now = num.get(&this.draft).or_else(|| this.profile_num(num));
                let next = match now {
                    Some(v) => num.stepped(v, up),
                    None => num.range().0,
                };
                this.edit(cx, |c| num.set(c, Some(next)));
                this.reset_fields(cx);
            }))
    }

    /// What an empty number field stands for.
    pub(in crate::ui::setup) fn profile_num(&self, num: Num) -> Option<u32> {
        let r = self.recommended().map(|p| &p.recommended);
        match num {
            Num::Quality => r.and_then(|r| r.quality()),
            Num::Bitrate => r.and_then(|r| r.average_bitrate).filter(|b| *b > 0),
            Num::BFrames => r.map(|r| r.b_frames).or(Some(2)),
            Num::Gop => r.map(|r| r.keyframe_interval_sec).or(Some(2)),
            Num::Buffer | Num::Fps => Some(60),
            Num::DeleteDays => Some(30),
            Num::DeleteGb => Some(50),
            Num::SaveLast => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn num_row(
        &self,
        num: Num,
        title: (Lucide, &'static str),
        unit: &'static str,
        hint: String,
        disabled: Option<&'static str>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hint = match disabled {
            Some(reason) => format!("{hint} {reason}"),
            None => hint,
        };
        let control = self.with_revert(
            self.num_input(num, unit, disabled, look, cx),
            match num {
                Num::Quality => "num-quality",
                Num::Bitrate => "num-bitrate",
                Num::BFrames => "num-bframes",
                _ => "num-gop",
            },
            num.get(&self.draft).is_some(),
            move |this, cx| {
                this.edit(cx, |c| num.set(c, None));
                this.sync_inputs = true;
            },
            cx,
        );
        // Why the field is off shows as text.
        if disabled.is_some() {
            setting_row_open(title, hint, control, look).into_any_element()
        } else {
            setting_row(title, Some(hint.into()), control, look).into_any_element()
        }
    }

    pub(super) fn recording_advanced(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let profile = self.recommended().map(|p| p.recommended.clone());
        let generation = self
            .recommended()
            .map(|p| p.architecture.generation.clone())
            .unwrap_or_default();
        let vendor = match &self.gpu {
            crate::ui::setup::Gpu::Ready(r) => r.vendor,
            _ => None,
        };
        let codec = self
            .draft
            .encode
            .codec
            .clone()
            .or_else(|| profile.as_ref().map(|r| r.codec.clone()))
            // Not known without the recorder: nothing is selected.
            .unwrap_or_default();
        let rc = self
            .draft
            .encode
            .rate_control
            .clone()
            .or_else(|| profile.as_ref().map(|r| r.rate_control.clone()))
            .unwrap_or_default();
        let no_av1 = !generation.is_empty() && !AV1_GENERATIONS.contains(&generation.as_str());
        let entity = cx.entity();
        let profile_codec = profile.as_ref().map(|r| r.codec.clone());
        let codec_control = segmented(
            "codec",
            setup::CODECS
                .iter()
                .map(|(v, l)| {
                    Segment::new(*l, tf("Encode with {0}", &[l])).disabled_because(
                        (*v == "av1" && no_av1).then_some(t(
                            "This GPU has no AV1 encoder; Nyxov would fall back to HEVC",
                        )),
                    )
                })
                .collect(),
            setup::CODECS
                .iter()
                .position(|(v, _)| v.eq_ignore_ascii_case(&codec)),
            size::SEGMENT_WIDE_W,
            look,
            move |ix, _, cx| {
                let v = setup::CODECS[ix].0.to_string();
                let keep = profile_codec.as_deref() == Some(v.as_str());
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.encode.codec = (!keep).then_some(v))
                });
            },
        );
        let entity = cx.entity();
        let profile_rc = profile.as_ref().map(|r| r.rate_control.clone());
        let rc_control = segmented(
            "rate-control",
            vec![
                Segment::new("CQP", t("Constant quality: the size follows the picture")),
                Segment::new("VBR", t("Variable bitrate around a target")),
                Segment::new("CBR", t("Constant bitrate: steady size")),
            ],
            setup::RATE_CONTROLS
                .iter()
                .position(|(v, _)| v.eq_ignore_ascii_case(&rc)),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let v = setup::RATE_CONTROLS[ix].0.to_string();
                let keep = profile_rc.as_deref() == Some(v.as_str());
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.encode.rate_control = (!keep).then_some(v))
                });
            },
        );
        let nvenc = matches!(vendor, Some(Vendor::Nvidia) | None);
        let profile_preset = profile.as_ref().and_then(|r| r.nvenc_preset.clone());
        let preset = (self.draft.encode.preset.clone()).or_else(|| profile_preset.clone());
        let entity = cx.entity();
        let preset_control = segmented(
            "nvenc-preset",
            setup::NVENC_PRESETS
                .iter()
                .map(|p| {
                    Segment::new(
                        *p,
                        tf("NVENC preset {0}: higher is slower and better", &[p]),
                    )
                    .disabled_because((!nvenc).then_some(t("VA-API has no presets")))
                })
                .collect(),
            setup::NVENC_PRESETS
                .iter()
                .position(|p| preset.as_deref() == Some(*p)),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let v = setup::NVENC_PRESETS[ix].to_string();
                let keep = profile_preset.as_deref() == Some(v.as_str());
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.encode.preset = (!keep).then_some(v))
                });
            },
        );
        let e = &self.draft.encode;
        let codec_control = self.with_revert(
            codec_control,
            "codec",
            e.codec.is_some(),
            |this, cx| this.edit(cx, |c| c.encode.codec = None),
            cx,
        );
        let rc_control = self.with_revert(
            rc_control,
            "rate-control",
            e.rate_control.is_some(),
            |this, cx| this.edit(cx, |c| c.encode.rate_control = None),
            cx,
        );
        let preset_control = self.with_revert(
            preset_control,
            "nvenc-preset",
            e.preset.is_some(),
            |this, cx| this.edit(cx, |c| c.encode.preset = None),
            cx,
        );
        let profile_value = |v: Option<u32>| v.map_or(t("no value").to_string(), |v| v.to_string());
        let r = profile.as_ref();
        vec![
            setting_row(
                (Lucide::FilePlay, t("Video format (codec)")),
                Some(t("H.264 plays everywhere. HEVC makes smaller files.").into()),
                codec_control,
                look,
            )
            .into_any_element(),
            setting_row(
                (Lucide::SlidersHorizontal, t("Quality mode (rate control)")),
                Some(t("VBR aims for a quality and stops at a limit. CBR keeps the size steady. CQP has no limit.").into()),
                rc_control,
                look,
            )
            .into_any_element(),
            self.num_row(
                Num::Quality,
                (Lucide::Hash, t("Quality number (QP)")),
                "QP",
                tf(
                    "Lower is better quality. Profile: {0}.",
                    &[&profile_value(r.and_then(|r| r.quality()))],
                ),
                None,
                look,
                cx,
            ),
            self.num_row(
                Num::Bitrate,
                (Lucide::Activity, t("Data rate (bitrate)")),
                "kbit/s",
                tf(
                    "VBR and CBR only. Profile: {0}.",
                    &[&profile_value(
                        r.and_then(|r| r.average_bitrate).filter(|b| *b > 0),
                    )],
                ),
                rc.eq_ignore_ascii_case("cqp")
                    .then_some(t("CQP does not use it.")),
                look,
                cx,
            ),
            setting_row(
                (Lucide::Timer, t("Speed preset (NVENC)")),
                Some(if nvenc {
                    t("p1 is fastest. p7 looks best.").into()
                } else {
                    t("VA-API has no presets.").into()
                }),
                preset_control,
                look,
            )
            .into_any_element(),
            self.num_row(
                Num::BFrames,
                (Lucide::Layers, t("B-frames (smaller files)")),
                t("frames"),
                tf(
                    "Smaller files, a little more load. Profile: {0}.",
                    &[&r.map_or("2".to_string(), |r| r.b_frames.to_string())],
                ),
                None,
                look,
                cx,
            ),
            self.num_row(
                Num::Gop,
                (Lucide::KeyRound, t("Keyframes (jump points)")),
                "s",
                tf(
                    "Shorter: exact trims, bigger files. Profile: {0} s.",
                    &[&r.map_or("2".to_string(), |r| r.keyframe_interval_sec.to_string())],
                ),
                None,
                look,
                cx,
            ),
        ]
    }
}
