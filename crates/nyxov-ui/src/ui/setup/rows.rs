//! Rows that the wizard and the settings share.

use gpui_kit::Anchor;
use gpui_kit::component::Selectable;
use gpui_kit::component::popover::Popover;

use super::*;

impl Setup {
    pub(super) fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(crate::i18n::t("Use this folder").into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = paths.await;
            let _ = this.update(cx, |this, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(dir) = paths.into_iter().next() {
                        this.edit(cx, |c| c.save_dir = dir);
                        this.sync_inputs = true;
                    }
                }
                Ok(Err(e)) => {
                    this.save_error = Some(crate::i18n::tf("Cannot open the folder: {0}.", &[&e]));
                    cx.notify();
                }
                _ => {}
            });
        })
        .detach();
    }

    /// The warning `id` as a red sign for the row it belongs to: the text is
    /// its tooltip, a click asks to hide it for now or for good. `None` when
    /// the user did that. Elements: `notice-<id>`, `notice-<id>-dismiss`,
    /// `notice-<id>-hide`.
    pub(super) fn notice_el(
        &self,
        id: &'static str,
        text: impl Into<SharedString>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.notices.shown(id) {
            return None;
        }
        let text = text.into();
        let look = *look;
        let (setup, open) = (cx.entity(), self.open_notice == Some(id));
        let name = |suffix: &str| SharedString::from(format!("notice-{id}{suffix}"));
        let (dismiss_id, hide_id) = (name("-dismiss"), name("-hide"));
        let this = setup.clone();
        let sign = Popover::new(name("-popover"))
            .rounded(size::RADIUS_LG)
            .anchor(Anchor::TopRight)
            .trigger(
                Button::new(name(""))
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::TriangleAlert))
                    .text_color(look.c(|p| p.danger_text))
                    .selected(open)
                    .accessibility_label(text.clone())
                    .tooltip(text.clone()),
            )
            .open(open)
            .on_open_change(move |open, _, cx| {
                this.update(cx, |this, cx| {
                    this.open_notice = open.then_some(id);
                    cx.notify();
                });
            })
            .content(move |_, _, _| {
                let (later, never) = (setup.clone(), setup.clone());
                v_flex()
                    .w(size::POPOVER_W)
                    .gap(space::MD)
                    .p(space::SM)
                    .child(
                        div()
                            .text_size(text::BODY)
                            .text_color(look.c(|p| p.text))
                            .child(text.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .child(
                                Button::new(dismiss_id.clone())
                                    .outline()
                                    .label(t("Dismiss"))
                                    .on_click(move |_, _, cx| {
                                        later.update(cx, |this, cx| {
                                            this.open_notice = None;
                                            this.notices.dismiss(id);
                                            cx.notify();
                                        })
                                    }),
                            )
                            .child(
                                Button::new(hide_id.clone())
                                    .ghost()
                                    .label(t("Don't show again"))
                                    .on_click(move |_, _, cx| {
                                        never.update(cx, |this, cx| {
                                            this.open_notice = None;
                                            this.notices.hide(id);
                                            let hidden = this.notices.hidden().to_vec();
                                            cx.emit(SetupEvent::HiddenNotices(hidden));
                                            cx.notify();
                                        })
                                    }),
                            ),
                    )
            });
        Some(sign.into_any_element())
    }

    /// Ask the daemon to play `sound` once at `volume` percent.
    pub(super) fn preview_cue(&mut self, sound: CueSound, volume: u8, cx: &mut Context<Self>) {
        self.cue_error = None;
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move {
                    crate::daemon::request(
                        &ipc::socket_path(),
                        &ipc::Request::PreviewCueAt(sound, volume),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.cue_error = match reply {
                    Ok(ipc::Response::Error(e)) => Some(e),
                    Err(e) => Some(e.to_string()),
                    _ => None,
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// The inline ↺ of a Settings row: shown while `changed`, an empty slot
    /// otherwise, so the controls of a card line up. The wizard has none.
    pub(super) fn with_revert(
        &self,
        control: impl IntoElement,
        id: &'static str,
        changed: bool,
        reset: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !matches!(self.mode, Mode::Settings(_)) {
            return control.into_any_element();
        }
        let button = Button::new(SharedString::from(format!("revert-{id}")))
            .ghost()
            .small()
            .icon(Icon::new(Lucide::RotateCcw))
            .tooltip(crate::i18n::t("Back to the default"));
        h_flex()
            // Without it a wide control keeps its full width and leaves the
            // card at a large interface size.
            .max_w_full()
            .gap(space::XS)
            .child(control)
            .child(if changed {
                button
                    .on_click(cx.listener(move |this, _, _, cx| reset(this, cx)))
                    .into_any_element()
            } else {
                div().invisible().child(button).into_any_element()
            })
            .into_any_element()
    }

    pub(super) fn monitor_row(
        &self,
        monitor: &str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let count = cx.displays().len().max(1);
        let wayland = self.opts.session == Session::Wayland;
        let reason = wayland.then_some(crate::i18n::t(
            "On Wayland the screen share dialog picks the monitor",
        ));
        let mut segments = vec![
            Segment::new(
                crate::i18n::t("Active"),
                crate::i18n::t("The monitor with the focused window"),
            )
            .disabled_because(reason),
        ];
        for n in 1..=count {
            segments.push(
                Segment::new(n.to_string(), crate::i18n::tf("Monitor {0}", &[&n]))
                    .disabled_because(reason),
            );
        }
        let selected = if monitor == "active" {
            Some(0)
        } else {
            monitor
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=count).contains(n))
        };
        let entity = cx.entity();
        let picker = segmented(
            "monitor",
            segments,
            selected,
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let value = if ix == 0 {
                    "active".to_string()
                } else {
                    ix.to_string()
                };
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.capture = CaptureMode::Desktop { monitor: value })
                });
            },
        );
        let hint: Option<SharedString> = if wayland {
            None
        } else {
            Some(crate::i18n::t("Active follows the focused window.").into())
        };
        let control = self.with_revert(
            picker,
            "monitor",
            monitor != "active",
            |this, cx| this.edit(cx, |c| c.capture = CaptureMode::default()),
            cx,
        );
        let sign = wayland
            .then(|| {
                let text =
                    t("You pick the monitor in the screen share dialog when recording starts.");
                self.notice_el("wayland-screen-share", text, look, cx)
            })
            .flatten();
        setting_row(
            (Lucide::Monitor, t("Monitor")),
            hint,
            h_flex().gap(space::SM).children(sign).child(control),
            look,
        )
    }

    /// The detected GPU: its name, the encoder and the profile in use.
    pub(super) fn gpu_summary(&self, look: &Look) -> AnyElement {
        let mono = |id: &'static str, text: String| {
            div()
                .id(id)
                .font_features(crate::fonts::tnum())
                .text_size(text::DETAIL)
                .text_color(look.c(|p| p.text_muted))
                .child(text)
                .test_support()
        };
        let details = v_flex().flex_1().min_w_0().gap(space::XXS);
        let details = match &self.gpu {
            Gpu::Unknown => details
                .child(
                    self.gpu_title(
                        nyxov_core::gpu::auto_gpu(&self.gpus, nyxov_core::gpu::display_gpu())
                            .map_or_else(|| t("GPU").into(), |g| setup::gpu_label(g).into()),
                        look,
                    ),
                )
                .child(note(
                    crate::i18n::t("Start the recorder to see the encoder and the profile in use."),
                    look,
                )),
            Gpu::Probing => details.child(
                h_flex()
                    .gap(space::SM)
                    .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                    .child(note(
                        crate::i18n::t("Checking your graphics card (GPU)"),
                        look,
                    )),
            ),
            Gpu::Ready(report) => {
                let title = match (&report.recommended, report.vendor) {
                    (Some(p), Some(v)) => format!(
                        "{} {}",
                        vendor_label(v),
                        generation_label(&p.architecture.generation)
                    ),
                    (Some(p), None) => generation_label(&p.architecture.generation),
                    (None, Some(v)) => crate::i18n::tf("{0} GPU", &[&vendor_label(v)]),
                    (None, None) => crate::i18n::t("No GPU found").into(),
                };
                // The daemon reports the profile with the config applied.
                let active = self
                    .info
                    .as_ref()
                    .and_then(|i| i.active.as_ref())
                    .or(report.recommended.as_ref());
                let encoder = setup::encoder_label(report.vendor, self.draft.encode.software);
                // The id of the card helps in Settings, not in the guide.
                let guide = matches!(self.mode, super::Mode::Wizard(_));
                let gpu = report.gpu.as_deref().filter(|_| !guide);
                let line = [encoder, gpu.unwrap_or_default()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                details
                    .child(self.gpu_title(title.into(), look))
                    .child(mono("gpu-encoder", line))
                    .children(active.map(|p| mono("gpu-summary", setup::profile_summary(p))))
                    .when_some(report.error.clone(), |el, e| {
                        el.child(error_line("gpu-error", e, look))
                    })
            }
        };
        let details = details.when(self.gpus.len() > 1, |el| {
            let list: Vec<String> = self.gpus.iter().map(setup::gpu_label).collect();
            el.child(note(
                crate::i18n::tf("Detected: {0}", &[&list.join(", ")]),
                look,
            ))
        });
        h_flex()
            .id("gpu-panel")
            .w_full()
            .items_start()
            .gap(space::MD)
            .child(
                div()
                    .flex_shrink_0()
                    .size(size::TARGET)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(size::RADIUS)
                    .bg(look.c(|p| p.hover))
                    .child(
                        gpui_kit::component::Icon::new(IconName::Cpu)
                            .small()
                            .text_color(look.c(|p| p.text)),
                    ),
            )
            .child(details)
            .test_support()
            .into_any_element()
    }

    pub(super) fn gpu_title(&self, title: SharedString, look: &Look) -> impl IntoElement {
        div()
            .id("gpu-name")
            .text_size(text::BODY)
            .font_weight(FontWeight::MEDIUM)
            .text_color(look.c(|p| p.text))
            .child(title)
            .test_support()
    }

    pub(super) fn folder_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        // In a narrow card the field gives way, not the button.
        let control = h_flex()
            .gap(space::SM)
            .min_w_0()
            .when_some(self.inputs.dir.clone(), |el, input| {
                el.child(
                    div()
                        .w(size::FIELD_W)
                        .min_w_0()
                        .child(Input::new(&input).id("folder-input")),
                )
            })
            .child(
                Button::new("browse-folder")
                    .outline()
                    .flex_shrink_0()
                    .icon(IconName::FolderOpen)
                    .label(crate::i18n::t("Browse"))
                    .tooltip(crate::i18n::t("Choose the folder for your clips"))
                    .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
            );
        let control = self.with_revert(
            control,
            "folder",
            self.draft.save_dir != Config::default().save_dir,
            |this, cx| {
                this.edit(cx, |c| c.save_dir = Config::default().save_dir);
                this.reset_fields(cx);
            },
            cx,
        );
        setting_block(
            (Lucide::Folder, crate::i18n::t("Clip folder")),
            Some(
                crate::i18n::t("~ means your home folder. Nyxov makes the folder when it saves.")
                    .into(),
            ),
            control,
            look,
        )
        .into_any_element()
    }

    /// The save sound. The Sounds card of Settings holds it.
    pub(super) fn sound_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        // `save_cue = false` (an old config) is the same as Off.
        let sound = if self.draft.save_cue {
            self.draft.cue_sound
        } else {
            CueSound::Off
        };
        let names = [
            t("Chime"),
            t("Soft pop"),
            t("Click"),
            t("Broadcast"),
            t("Retro"),
            t("Off"),
        ];
        let picker = segmented(
            "cue-sound",
            names
                .into_iter()
                .map(|name| Segment::new(name, tf("Use the {0} sound", &[&name])))
                .collect(),
            CueSound::ALL.iter().position(|s| *s == sound),
            // Room for the long names of Polish and Russian.
            gpui_kit::rems(5.2),
            look,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| {
                        c.save_cue = true;
                        c.cue_sound = CueSound::ALL[ix];
                    })
                });
            },
        );
        let volume = self.draft.cue_volume;
        let control = v_flex()
            .max_w_full()
            .items_start()
            .gap(space::SM)
            .child(
                h_flex().max_w_full().gap(space::MD).child(picker).child(
                    Button::new("play-cue")
                        .ghost()
                        .icon(gpui_kit::component::Icon::empty().path(crate::assets::VOLUME_ON))
                        .label(t("Preview"))
                        .tooltip(if self.daemon_running {
                            t("Play the save sound now")
                        } else {
                            t("Start the recorder")
                        })
                        .disabled(!self.daemon_running || sound == CueSound::Off)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.preview_cue(sound, volume, cx)),
                        ),
                ),
            )
            .when_some(self.inputs.cue_volume.as_ref(), |el, slider| {
                el.child(
                    h_flex()
                        .id("cue-volume")
                        .gap(space::MD)
                        .child(note(t("Volume"), look))
                        .child(
                            div().w(crate::tokens::player::VOLUME_W).child(
                                Slider::new(slider)
                                    .horizontal()
                                    .disabled(sound == CueSound::Off && !self.draft.key_cue)
                                    .accessibility_label(t("Volume")),
                            ),
                        )
                        .child(note(format!("{volume}%"), look))
                        .test_support(),
                )
            })
            .when_some(self.cue_error.clone(), |el, e| {
                el.child(error_line("cue-error", e, look))
            });
        let d = Config::default();
        let changed = (
            self.draft.save_cue,
            self.draft.cue_sound,
            self.draft.cue_volume,
        ) != (d.save_cue, d.cue_sound, d.cue_volume);
        let control = self.with_revert(
            control,
            "cue",
            changed,
            |this, cx| {
                let d = Config::default();
                this.draft.save_cue = d.save_cue;
                this.draft.cue_sound = d.cue_sound;
                this.draft.cue_volume = d.cue_volume;
                this.reset_fields(cx);
            },
            cx,
        );
        setting_block((Lucide::Music, t("Save sound")), None, control, look).into_any_element()
    }

    pub(super) fn container_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let selected = match self.draft.container {
            ContainerKind::Mkv => 0,
            ContainerKind::Mp4 => 1,
        };
        let control = segmented(
            "container",
            vec![
                Segment::new(
                    "MKV",
                    crate::i18n::t("Save clips as MKV: safe if the PC crashes"),
                ),
                Segment::new("MP4", crate::i18n::t("Save clips as MP4: plays everywhere")),
            ],
            Some(selected),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                let kind = if ix == 0 {
                    ContainerKind::Mkv
                } else {
                    ContainerKind::Mp4
                };
                entity.update(cx, |this, cx| this.edit(cx, |c| c.container = kind));
            },
        );
        let control = self.with_revert(
            control,
            "container",
            self.draft.container != Config::default().container,
            |this, cx| this.edit(cx, |c| c.container = Config::default().container),
            cx,
        );
        setting_row(
            (Lucide::FilePlay, crate::i18n::t("File type")),
            Some(crate::i18n::t("MP4 plays almost everywhere. MKV survives a crash.").into()),
            h_flex()
                .gap(space::SM)
                .child(self.more_link("format-more", crate::ui::FAQ_FORMAT, cx))
                .child(control),
            look,
        )
        .into_any_element()
    }
}
