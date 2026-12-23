//! Settings rows for troubleshooting and diagnostics.

use super::*;

impl Setup {
    /// A `[debug]` switch. The default position clears the key.
    #[allow(clippy::too_many_arguments)]
    fn debug_switch(
        &self,
        id: &'static str,
        title: &'static str,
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
        setting_row(
            title,
            Some(desc.into()),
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

    /// The collapsed Troubleshooting group: the `[debug]` table and the
    /// debug report.
    pub(super) fn troubleshooting_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let open = self.troubleshooting;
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
                .position(|l| d.log_level.as_deref() == Some(*l)),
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
        if let Some(n) = self.notice_el(
            "debug-troubleshooting",
            t("For bug reports. Can make recording slower or fail."),
            look,
            cx,
        ) {
            rows.push(n);
        }
        rows.push(
            setting_row(
                t("Log detail"),
                Some(t("More detail fills the log faster.").into()),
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
                setting_row(
                    t("Capture method"),
                    Some(t("Windows only.").into()),
                    capture,
                    look,
                )
                .into_any_element(),
            );
        }
        rows.push(self.debug_switch(
            "debug-gpu-frames",
            t("Keep frames on the GPU"),
            t("Off copies every frame through the CPU."),
            d.gpu_frames.unwrap_or(true),
            |d, on| d.gpu_frames = (!on).then_some(false),
            true,
            d.gpu_frames.is_some(),
            look,
            cx,
        ));
        rows.push(self.debug_switch(
            "debug-nv12",
            t("Convert to NV12 on the GPU"),
            t("Off uses more video memory."),
            d.nv12.unwrap_or(true),
            |d, on| d.nv12 = (!on).then_some(false),
            true,
            d.nv12.is_some(),
            look,
            cx,
        ));
        for (key, title, desc) in [
            (
                "nvenc",
                t("Encoder options"),
                t("key=value list for the encoder."),
            ),
            (
                "opus",
                t("Audio codec options"),
                t("key=value list for Opus."),
            ),
            (
                "prio",
                t("Thread priority"),
                t("For example capture=-5,encode=-5."),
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
                        .w(size::SEGMENT_WIDE_W)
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
            rows.push(setting_row(title, Some(desc.into()), control, look).into_any_element());
        }
        rows.push(
            h_flex()
                .flex_wrap()
                .gap(space::SM)
                .child(
                    Button::new("copy-debug-report")
                        .outline()
                        .icon(IconName::Copy)
                        .label(if self.diagnostics_copied {
                            t("Copied")
                        } else {
                            t("Copy debug report")
                        })
                        .tooltip(t(
                            "Copy the full report (logs, config, GPU, newest clip) to the clipboard",
                        ))
                        .disabled(self.diagnostics_busy)
                        .on_click(cx.listener(|this, _, _, cx| this.export_report(false, cx))),
                )
                .when_some(self.diagnostics_error.clone(), |el, e| {
                    el.child(error_line("debug-report-error", e, look))
                })
                .into_any_element(),
        );
        vec![
            h_flex()
                .child(
                    Button::new("troubleshooting-toggle")
                        .ghost()
                        .small()
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(t("Troubleshooting"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.troubleshooting = !open;
                            cx.notify();
                        })),
                )
                .into_any_element(),
            Collapsible::new()
                .motion_id("troubleshooting-drawer")
                .open(open)
                .content(
                    v_flex()
                        .id("troubleshooting-body")
                        .w_full()
                        .gap(space::MD)
                        .children(rows)
                        .test_support(),
                )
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
            Diagnostics::Ready(output) => v_flex()
                .w_full()
                .child("$ nyxov doctor env")
                .children(strip_markdown_fences(output).lines().map(|line| {
                    div().child(if line.is_empty() {
                        " ".to_string()
                    } else {
                        line.to_string()
                    })
                }))
                .into_any_element(),
        };
        let doctor = div()
            .id("diagnostics-output")
            .w_full()
            .max_h(gpui_kit::rems(12.))
            .overflow_y_scroll()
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
        #[allow(unused_mut)]
        let mut maintenance = h_flex()
            .flex_wrap()
            .gap(space::SM)
            .child(
                Button::new("run-wizard")
                    .outline()
                    .label(t("Run setup wizard again"))
                    .tooltip(t("Open the first-launch setup with your current settings"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::RunWizard))),
            )
            .child(
                Button::new("reset-all")
                    .outline()
                    .border_color(look.c(|p| p.danger_text))
                    .text_color(look.c(|p| p.danger_text))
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
            doctor.into_any_element(),
            tools
                .when_some(self.diagnostics_error.clone(), |el, e| {
                    el.child(error_line("logs-folder-error", e, look))
                })
                .when_some(self.diagnostics_saved.clone(), |el, m| {
                    el.child(note(m, look))
                })
                .into_any_element(),
            div()
                .w_full()
                .h(size::HAIRLINE)
                .bg(look.c(|p| p.border))
                .into_any_element(),
            maintenance
                .when_some(self.uninstall_error.clone(), |el, e| {
                    el.child(error_line("uninstall-error", e, look))
                })
                .into_any_element(),
        ]
    }
}
