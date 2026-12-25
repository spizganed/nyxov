//! Settings rows for troubleshooting and diagnostics.

use super::*;
use crate::daemon::CheckMark;

impl Setup {
    /// A `[debug]` switch. The default position clears the key.
    #[allow(clippy::too_many_arguments)]
    fn debug_switch(
        &self,
        id: &'static str,
        (icon, title): (Lucide, &'static str),
        desc: &'static str,
        on: bool,
        set: fn(&mut nyxov_core::config::DebugConfig, bool),
        default: bool,
        is_set: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let switch = switch(id, title, on).on_click(cx.listener(move |this, on: &bool, _, cx| {
            let on = *on;
            this.edit(cx, |c| set(&mut c.debug, on));
        }));
        setting_row_open(
            (icon, title),
            desc,
            self.with_revert(
                switch,
                id,
                is_set,
                move |this, cx| this.edit(cx, |c| set(&mut c.debug, default)),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// The error of a free-text `[debug]` key, if it is not `key=value,...`.
    pub(in crate::ui::setup) fn debug_text_error(&self, key: &str) -> Option<&'static str> {
        let text = match key {
            "nvenc" => &self.draft.debug.nvenc,
            "opus" => &self.draft.debug.opus,
            _ => &self.draft.debug.prio,
        };
        let bad = text.as_deref().is_some_and(|t| {
            t.split(',')
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .any(|e| e.split_once('=').is_none_or(|(k, _)| k.trim().is_empty()))
        });
        bad.then_some(t("Use key=value, separated by commas."))
    }

    /// The `[debug]` table.
    pub(super) fn debug_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let d = &self.draft.debug;
        let entity = cx.entity();
        let levels = ["error", "warn", "info", "debug", "trace"];
        let level = segmented(
            "log-level",
            levels
                .iter()
                .map(|l| Segment::new(*l, t("Log detail")))
                .collect(),
            levels
                .iter()
                .position(|l| d.log_level.as_deref().unwrap_or("info") == *l),
            size::SEGMENT_WIDE_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.debug.log_level = Some(levels[ix].into()))
                });
            },
        );
        let level = self.with_revert(
            level,
            "log-level",
            d.log_level.is_some(),
            |this, cx| this.edit(cx, |c| c.debug.log_level = None),
            cx,
        );
        let mut rows = Vec::new();
        rows.push(
            setting_row_open(
                (Lucide::ScrollText, t("Log detail")),
                t("How much Nyxov writes to its log. Info fits normal use. Pick debug before you report a problem; trace writes a lot, so turn it off after."),
                level,
                look,
            )
            .into_any_element(),
        );
        if cfg!(windows) {
            let entity = cx.entity();
            let backends = ["wgc", "dxgi"];
            let capture = segmented(
                "debug-capture",
                vec![
                    Segment::new("WGC", t("Windows Graphics Capture")),
                    Segment::new("DXGI", t("Desktop Duplication")),
                ],
                backends
                    .iter()
                    .position(|b| d.capture.as_deref() == Some(*b)),
                size::SEGMENT_W,
                look,
                move |ix, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.edit(cx, |c| c.debug.capture = Some(backends[ix].into()))
                    });
                },
            );
            let capture = self.with_revert(
                capture,
                "debug-capture",
                d.capture.is_some(),
                |this, cx| this.edit(cx, |c| c.debug.capture = None),
                cx,
            );
            rows.push(
                setting_row_open(
                    (Lucide::Camera, t("Capture method")),
                    t("How Nyxov reads the screen. WGC is the normal way. Try DXGI if the video is black, stutters or shows a yellow frame."),
                    capture,
                    look,
                )
                .into_any_element(),
            );
        }
        rows.push(self.debug_switch(
            "debug-gpu-frames",
            (Lucide::Cpu, t("Keep frames on the GPU")),
            t("Frames go from the game to the encoder inside the graphics card, which costs almost no CPU. Turn it off only if clips come out black, green or broken: every frame then goes through the CPU."),
            d.gpu_frames.unwrap_or(true),
            |d, on| d.gpu_frames = (!on).then_some(false),
            true,
            d.gpu_frames.is_some(),
            look,
            cx,
        ));
        // Only the CUDA path on Linux reads it.
        if cfg!(target_os = "linux") {
            rows.push(self.debug_switch(
                "debug-nv12",
                (Lucide::Repeat, t("Convert to NV12 on the GPU")),
                t("Turns the picture into the format of video encoders before it is encoded. Turn it off if the colours look wrong. It then uses more video memory."),
                d.nv12.unwrap_or(true),
                |d, on| d.nv12 = (!on).then_some(false),
                true,
                d.nv12.is_some(),
                look,
                cx,
            ));
        }
        for (key, title, desc) in [
            (
                "nvenc",
                (Lucide::SlidersHorizontal, t("Encoder options")),
                t(
                    "Extra FFmpeg options for the video encoder, as key=value with commas between them. They win over the video settings, and a wrong one can stop the recording. Leave it empty if you are not sure.",
                ),
            ),
            (
                "opus",
                (Lucide::AudioLines, t("Audio codec options")),
                t(
                    "Extra FFmpeg options for the Opus sound encoder, as key=value with commas between them. Leave it empty if you are not sure.",
                ),
            ),
            (
                "prio",
                (Lucide::ListOrdered, t("Thread priority")),
                t(
                    "How much the system favours each part of Nyxov when the CPU is full. Lower numbers go first, for example capture=-5,encode=-5. Try it if clips stutter while a game uses the whole CPU.",
                ),
            ),
        ] {
            let Some((_, input)) = self.inputs.debug_text.iter().find(|(k, _)| *k == key) else {
                continue;
            };
            let set = match key {
                "nvenc" => d.nvenc.is_some(),
                "opus" => d.opus.is_some(),
                _ => d.prio.is_some(),
            };
            let error = self.debug_text_error(key);
            let control = v_flex()
                .items_end()
                .gap(space::XS)
                .child(
                    div()
                        .w(size::DEBUG_TEXT_W)
                        .child(Input::new(input).id(SharedString::from(format!("debug-{key}")))),
                )
                .when_some(error, |el, e| {
                    el.child(error_line(
                        SharedString::from(format!("debug-{key}-error")),
                        e,
                        look,
                    ))
                });
            let control = self.with_revert(
                control,
                match key {
                    "nvenc" => "debug-nvenc",
                    "opus" => "debug-opus",
                    _ => "debug-prio",
                },
                set,
                move |this, cx| {
                    this.edit(cx, |c| {
                        *crate::ui::setup::debug_text(&mut c.debug, key) = None
                    });
                    this.sync_inputs = true;
                },
                cx,
            );
            rows.push(setting_row_open(title, desc, control, look).into_any_element());
        }
        rows
    }

    /// The self-check: a button, then one line for each check.
    pub(super) fn selfcheck_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let running = self.selfcheck == Diagnostics::Running;
        let start = h_flex()
            .gap(space::MD)
            .child(
                Button::new("run-selfcheck")
                    .primary()
                    .icon(Icon::new(Lucide::HeartPulse))
                    .label(if running {
                        t("Testing…")
                    } else {
                        t("Test everything")
                    })
                    .loading(running)
                    .disabled(running)
                    .on_click(cx.listener(|this, _, _, cx| this.run_selfcheck(cx))),
            )
            .child(
                div().flex_1().min_w_0().child(note(
                    t(
                        "Saves a short test clip and recording, then removes them. You may hear a sound.",
                    ),
                    look,
                )),
            );
        let mut rows = vec![start.into_any_element()];
        match &self.selfcheck {
            Diagnostics::Idle | Diagnostics::Running => {}
            Diagnostics::Failed(e) => {
                rows.push(error_line("selfcheck-error", e.clone(), look).into_any_element())
            }
            Diagnostics::Ready(output) => {
                let lines = crate::daemon::check_lines(output);
                if lines.is_empty() {
                    rows.push(note(output.clone(), look).into_any_element());
                }
                rows.push(
                    v_flex()
                        .id("selfcheck-lines")
                        .w_full()
                        .gap(space::SM)
                        .children(
                            lines
                                .into_iter()
                                .map(|(mark, name, text)| check_line(mark, name, text, look)),
                        )
                        .test_support()
                        .into_any_element(),
                );
                let text = output.clone();
                rows.push(
                    h_flex()
                        .child(
                            Button::new("copy-selfcheck")
                                .outline()
                                .icon(IconName::Copy)
                                .label(t("Copy report"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                        text.clone(),
                                    ))
                                }),
                        )
                        .into_any_element(),
                );
            }
        }
        rows
    }

    /// The setup wizard, the reset and, for an AppImage, the uninstall.
    pub(super) fn maintenance_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        #[allow(unused_mut)]
        let mut maintenance = h_flex()
            .flex_wrap()
            .gap(space::SM)
            .child(
                Button::new("run-wizard")
                    .outline()
                    .icon(Icon::new(Lucide::Rocket))
                    .label(t("Run setup wizard again"))
                    .tooltip(t("Open the first-launch setup with your current settings"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::RunWizard))),
            )
            .child(
                Button::new("reset-all")
                    .outline()
                    .border_color(look.c(|p| p.danger_text))
                    .text_color(look.c(|p| p.danger_text))
                    .icon(Icon::new(Lucide::RotateCcw))
                    .label(t("Reset all settings"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm = Some(Confirm::ResetAll);
                        cx.notify();
                    })),
            );
        #[cfg(not(target_os = "windows"))]
        if let update::InstallKind::AppImage(image) = &self.opts.install {
            let image = image.clone();
            maintenance = maintenance.child(
                Button::new("uninstall")
                    .danger()
                    .label(t("Remove Nyxov from this PC"))
                    .tooltip(t(
                        "Deletes the Nyxov app, menu shortcut and login startup entry. Your clips and \
                         settings stay.",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm = Some(Confirm::Uninstall(image.clone()));
                        cx.notify();
                    })),
            );
        }
        vec![
            maintenance
                .when_some(self.uninstall_error.clone(), |el, e| {
                    el.child(error_line("uninstall-error", e, look))
                })
                .into_any_element(),
        ]
    }

    pub(super) fn diagnostics_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let output: AnyElement = match &self.diagnostics {
            Diagnostics::Idle | Diagnostics::Running => h_flex()
                .id("diagnostics-running")
                .gap(space::SM)
                .child(reveal(
                    div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                    "diagnostics-spin",
                    cx,
                ))
                .child(note(t("Running nyxov doctor..."), look))
                .into_any_element(),
            Diagnostics::Failed(e) => {
                error_line("diagnostics-error", e.clone(), look).into_any_element()
            }
            Diagnostics::Ready(output) => {
                let (checks, facts) = crate::daemon::env_lines(strip_markdown_fences(output));
                v_flex()
                    .w_full()
                    .gap(space::SM)
                    .children(
                        checks
                            .into_iter()
                            .map(|(mark, text)| check_line(mark, String::new(), text, look)),
                    )
                    .children(facts.into_iter().map(|(name, value)| {
                        h_flex()
                            .items_start()
                            .gap(space::MD)
                            .child(
                                div()
                                    .w(size::FACT_NAME_W)
                                    .flex_shrink_0()
                                    .text_color(look.c(|p| p.text_muted))
                                    .child(name),
                            )
                            .child(div().flex_1().min_w_0().child(value))
                    }))
                    .into_any_element()
            }
        };
        let doctor = div()
            .id("diagnostics-output")
            .w_full()
            .p(space::MD)
            .bg(look.c(|p| p.canvas))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS)
            .font_features(crate::fonts::tnum())
            .text_size(text::DETAIL)
            .text_color(look.c(|p| p.text))
            .child(output)
            .test_support();
        let tools = h_flex()
            .flex_wrap()
            .gap(space::SM)
            .child(
                Button::new("run-diagnostics")
                    .outline()
                    .icon(Icon::new(Lucide::RefreshCw))
                    .label(t("Re-run doctor"))
                    .tooltip(t(
                        "Run nyxov doctor to inspect GPU, capture, audio and recorder health",
                    ))
                    .disabled(self.diagnostics == Diagnostics::Running)
                    .on_click(cx.listener(|this, _, _, cx| this.run_diagnostics(cx))),
            )
            .child(
                Button::new("copy-diagnostics")
                    .outline()
                    .icon(IconName::Copy)
                    .label(if self.diagnostics_copied {
                        t("Copied")
                    } else {
                        t("Copy report")
                    })
                    .tooltip(t(
                        "Copy the full report (logs, config, GPU, newest clip) to the clipboard",
                    ))
                    .disabled(self.diagnostics_busy)
                    .on_click(cx.listener(|this, _, _, cx| this.export_report(false, cx))),
            )
            .child(
                Button::new("save-report")
                    .outline()
                    .icon(Icon::new(Lucide::Save))
                    .label(t("Save report"))
                    .tooltip(t("Save the full report as a text file next to your clips"))
                    .disabled(self.diagnostics_busy)
                    .on_click(cx.listener(|this, _, _, cx| this.export_report(true, cx))),
            )
            .child(
                Button::new("open-logs-folder")
                    .outline()
                    .icon(IconName::FolderOpen)
                    .label(t("Open logs folder"))
                    .tooltip(nyxov_core::config::state_dir().display().to_string())
                    .on_click(cx.listener(|this, _, _, cx| this.open_logs_folder(cx))),
            );
        vec![
            doctor.into_any_element(),
            tools
                .when_some(self.diagnostics_error.clone(), |el, e| {
                    el.child(error_line("logs-folder-error", e, look))
                })
                .when_some(self.diagnostics_saved.clone(), |el, m| {
                    el.child(note(m, look))
                })
                .into_any_element(),
        ]
    }
}

/// One result: a mark in its colour, the name and the text.
fn check_line(mark: CheckMark, name: String, text: String, look: &Look) -> impl IntoElement {
    let (icon, color) = match mark {
        CheckMark::Ok => (Lucide::CircleCheck, look.c(|p| p.recommended)),
        CheckMark::Note => (Lucide::Info, look.c(|p| p.warning)),
        CheckMark::Skip => (Lucide::CircleMinus, look.c(|p| p.text_muted)),
        CheckMark::Fail => (Lucide::CircleX, look.c(|p| p.danger_text)),
    };
    h_flex()
        .items_start()
        .gap(space::SM)
        .text_size(text::DETAIL)
        .child(Icon::new(icon).small().text_color(color))
        .when(!name.is_empty(), |el| {
            el.child(
                div()
                    .w(size::CHECK_NAME_W)
                    .flex_shrink_0()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(look.c(|p| p.text))
                    .child(name),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(look.c(|p| p.text_muted))
                .child(text),
        )
}
