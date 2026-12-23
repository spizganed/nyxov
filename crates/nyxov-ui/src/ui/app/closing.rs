//! Closing the window: the close dialogs and the full quit.

use super::*;

impl NyxovApp {
    /// Handle a window close (`X`) request. Returns `true` to allow the window
    /// to close immediately, or `false` to intercept (asking first or
    /// shutting down the daemon).
    pub fn on_close_requested(&mut self, cx: &mut Context<Self>) -> bool {
        if self.force_close {
            return true;
        }
        if self.stage.read(cx).job_source().is_some() {
            self.job_dialog = Some(JobStop::Close);
            cx.notify();
            return false;
        }
        self.apply_close_action(cx)
    }

    /// Close as the settings say. With no choice saved (Ask), the Close
    /// Nyxov dialog shows only while the buffer or a recording runs.
    fn apply_close_action(&mut self, cx: &mut Context<Self>) -> bool {
        match self.prefs.close_action {
            None if self.capture_label().is_some() => {
                self.close_dialog = true;
                self.close_remember = false;
                cx.notify();
                false
            }
            None | Some(CloseAction::Tray) => true,
            Some(CloseAction::Quit) => {
                self.quit_completely(cx);
                false
            }
        }
    }

    pub fn close_dialog_open(&self) -> bool {
        self.close_dialog
    }

    pub(super) fn hide_job_dialog(&mut self, cx: &mut Context<Self>) {
        self.job_dialog = None;
        cx.notify();
    }

    /// The dialog before a close or a restart that stops a running save, shrink or upload.
    pub(super) fn render_job_dialog(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let stop = self.job_dialog?;
        let footer = h_flex()
            .child(
                Button::new("job-close-cancel")
                    .track_focus(&dialog_first("job-close-dialog", cx))
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.hide_job_dialog(cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("job-close-confirm")
                    .danger()
                    .label(t("Close"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.hide_job_dialog(cx);
                        if stop == JobStop::Restart {
                            this.restart_now(cx);
                        } else if this.apply_close_action(cx) {
                            this.force_close = true;
                            cx.quit();
                        }
                    })),
            );
        Some(modal(
            "job-close-dialog",
            Some(Icon::new(IconName::TriangleAlert)),
            t("Close Nyxov?"),
            size::DIALOG_W,
            div()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
                .child(t(
                    "A save, shrink or upload is still running. Closing cancels it and discards the result.",
                )),
            Some(footer),
            cx.listener(|this, _, _, cx| this.hide_job_dialog(cx)),
            look,
            cx,
        ))
    }

    pub(super) fn hide_close_dialog(&mut self, cx: &mut Context<Self>) {
        if self.close_dialog {
            self.close_dialog = false;
            cx.notify();
        }
    }

    fn choose_close_action(&mut self, action: CloseAction, cx: &mut Context<Self>) {
        if self.close_remember {
            self.prefs.close_action = Some(action);
            self.save_prefs();
        }
        self.hide_close_dialog(cx);
        match action {
            CloseAction::Tray => {
                self.force_close = true;
                cx.quit();
            }
            CloseAction::Quit => self.quit_completely(cx),
        }
    }

    fn quit_completely(&mut self, cx: &mut Context<Self>) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.hide_close_dialog(cx);
        let socket = self.opts.socket.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    if let Err(e) = daemon::request(&socket, &Request::Shutdown) {
                        log::warn!("quit: the daemon did not take the request: {e}");
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.force_close = true;
                cx.quit();
            });
        })
        .detach();
        cx.notify();
    }

    /// The Close Nyxov dialog: keep recording in the tray or quit.
    pub(super) fn render_close_dialog(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.close_dialog {
            return None;
        }
        let running = self.capture_label().unwrap_or_default();
        let body = v_flex()
            .gap(space::MD)
            .child(
                div()
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text_muted))
                    .child(tf(
                        "Nyxov is recording ({0}). Keep recording in the background or quit completely?",
                        &[&running],
                    )),
            )
            .child(
                gpui_kit::component::checkbox::Checkbox::new("close-remember")
                    .label(t("Remember my choice (changeable in Settings)"))
                    .checked(self.close_remember)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.close_remember = *on;
                        cx.notify();
                    })),
            );
        let footer = h_flex()
            .child(
                Button::new("close-choice-cancel")
                    .track_focus(&dialog_first("close-dialog", cx))
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.hide_close_dialog(cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("close-choice-quit")
                    .outline()
                    .label(t("Quit Nyxov"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_close_action(CloseAction::Quit, cx)
                    })),
            )
            .child(
                Button::new("close-choice-tray")
                    .primary()
                    .label(t("Minimize to tray"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choose_close_action(CloseAction::Tray, cx)
                    })),
            );
        Some(modal(
            "close-dialog",
            Some(Icon::new(IconName::TriangleAlert)),
            t("Close Nyxov?"),
            size::DIALOG_W,
            body,
            Some(footer),
            cx.listener(|this, _, _, cx| this.hide_close_dialog(cx)),
            look,
            cx,
        ))
    }
}
