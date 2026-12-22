//! The app update: check, install, restart and the update note.

use super::*;

impl NyxovApp {
    fn set_update(&mut self, state: UpdateState, cx: &mut Context<Self>) {
        self.update = state.clone();
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_update(state, cx));
        }
        cx.notify();
    }

    /// Ask GitHub for a newer release. An automatic check (`manual` false)
    /// stays silent when it fails. Both count for the 24 h limit.
    pub(super) fn check_update(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Some(api) = self.opts.update_api.clone() else {
            return;
        };
        if matches!(
            self.update,
            UpdateState::Checking | UpdateState::Installing(_) | UpdateState::Ready(_)
        ) {
            return;
        }
        if manual {
            self.set_update(UpdateState::Checking, cx);
        }
        self.prefs.last_update_check = update::unix_now();
        self.save_prefs();
        self.update_task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { update::check(&api, update::VERSION) })
                .await;
            let _ = this.update(cx, |this, cx| this.on_checked(found, manual, cx));
        }));
    }

    fn on_checked(
        &mut self,
        found: Result<Option<Release>, String>,
        manual: bool,
        cx: &mut Context<Self>,
    ) {
        match found {
            Ok(Some(release)) => {
                // The Windows installer takes over the screen: the user starts it.
                let windows = matches!(self.opts.install, update::InstallKind::WindowsInstaller(_));
                if self.prefs.updates == UpdateMode::Auto
                    && self.opts.install.can_self_update()
                    && !windows
                {
                    self.install_update(Some(release), cx);
                } else {
                    self.set_update(UpdateState::Available(release), cx);
                }
            }
            Ok(None) => self.set_update(UpdateState::UpToDate, cx),
            Err(e) => {
                log::warn!("update check: {e}");
                let state = if manual {
                    UpdateState::Failed(e)
                } else {
                    UpdateState::Idle
                };
                self.set_update(state, cx);
            }
        }
    }

    /// Download and install `release`, or the one that the check found.
    pub(super) fn install_update(&mut self, release: Option<Release>, cx: &mut Context<Self>) {
        let release = release.or_else(|| match &self.update {
            UpdateState::Available(r) => Some(r.clone()),
            _ => None,
        });
        let Some(release) = release else {
            return;
        };
        let kind = self.opts.install.clone();
        let key = self.opts.update_key.clone();
        self.set_update(UpdateState::Installing(release.clone()), cx);
        self.update_task = Some(cx.spawn(async move |this, cx| {
            let version = release.version.clone();
            let done = cx
                .background_executor()
                .spawn(async move { update::install(&kind, &release, &key) })
                .await;
            let _ = this.update(cx, |this, cx| match done {
                Ok(()) => this.set_update(UpdateState::Ready(version), cx),
                Err(e) => {
                    log::warn!("update install: {e}");
                    this.set_update(UpdateState::Failed(e), cx)
                }
            });
        }));
    }

    /// The Restart button: it asks first while a job runs.
    pub(super) fn restart(&mut self, cx: &mut Context<Self>) {
        if self.stage.read(cx).job_source().is_some() {
            self.job_dialog = Some(JobStop::Restart);
            cx.notify();
        } else {
            self.restart_now(cx);
        }
    }

    /// Start the new UI, ask a running daemon to restart (it then runs the
    /// new binary) and close this window.
    pub(super) fn restart_now(&mut self, cx: &mut Context<Self>) {
        let Some(program) = self.opts.install.restart_program() else {
            return;
        };
        // The new app must open its own window, not call this one.
        #[cfg(target_os = "linux")]
        if let Some(calls) = &self.opts.handover {
            calls.close();
        }
        let socket = self.opts.socket.clone();
        let daemon_up = matches!(self.daemon, DaemonState::Running(_));
        let appimage = matches!(self.opts.install, update::InstallKind::AppImage(_));
        self.update_task = Some(cx.spawn(async move |this, cx| {
            let started = cx
                .background_executor()
                .spawn(async move {
                    let mut new_app = std::process::Command::new(&program);
                    if daemon_up && appimage {
                        // The daemon runs from the mount of the old AppImage, so a
                        // Restart runs the old version again. Stop it; the new
                        // app starts the daemon of the new AppImage.
                        if let Err(e) = daemon::request(&socket, &Request::Shutdown) {
                            log::warn!("daemon shutdown: {e}");
                        }
                        // The reply comes before the daemon exits: it ends its
                        // saves first. Wait until the socket is gone, so the new
                        // daemon can bind it.
                        let until = Instant::now() + nyxov_core::ipc::STOP_WAIT;
                        while Instant::now() < until
                            && nyxov_core::ipc::IpcStream::connect(&socket).is_ok()
                        {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        new_app.env(START_DAEMON_ENV, "1");
                    }
                    new_app
                        .spawn()
                        .map_err(|e| tf("Cannot start {0}: {1}", &[&program.display(), &e]))?;
                    if daemon_up
                        && !appimage
                        && let Err(e) = daemon::request(&socket, &Request::Restart)
                    {
                        log::warn!("daemon restart: {e}");
                    }
                    Ok::<(), String>(())
                })
                .await;
            let _ = this.update(cx, |this, cx| match started {
                Ok(()) => {
                    this.force_close = true;
                    cx.quit();
                }
                Err(e) => this.set_update(UpdateState::Failed(e), cx),
            });
        }));
    }

    /// A quiet note above the status footer when a release is out.
    pub(super) fn render_update(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let can = self.opts.install.can_self_update();
        let column = v_flex()
            .id("update-banner")
            .flex_shrink_0()
            .gap(space::XS)
            .px(space::MD)
            .py(space::SM)
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .test_support();
        let line = |text: String| {
            div()
                .id("update-text")
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text))
                .child(text)
                .test_support()
        };
        let column = match &self.update {
            UpdateState::Available(release) => {
                let toggle = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
                    Button::new(id)
                        .ghost()
                        .label(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.update_open = !this.update_open;
                            cx.notify();
                        }))
                };
                let mut buttons = h_flex().gap(space::SM).child(toggle(
                    "update-notes-toggle",
                    t("What's new"),
                    cx,
                ));
                buttons = if can {
                    buttons.child(
                        Button::new("update-install")
                            .outline()
                            .label(t("Install"))
                            .tooltip(t("Download, verify and install this version"))
                            .on_click(cx.listener(|this, _, _, cx| this.install_update(None, cx))),
                    )
                } else {
                    buttons.child(toggle("update-how", t("How to update"), cx))
                };
                // The notes open and close as a drawer, like Advanced in
                // Settings.
                let notes = v_flex()
                    .gap(space::XS)
                    .child(
                        div()
                            .id("update-notes")
                            .max_h(size::UPDATE_NOTES_H)
                            .overflow_y_scroll()
                            .child(note(update::plain_notes(&release.notes, 600), look))
                            .test_support(),
                    )
                    .children(
                        self.opts
                            .install
                            .how_to_update()
                            .map(|how| note(how, look).id("update-how-text").test_support()),
                    )
                    .children(
                        self.opts
                            .install
                            .update_command(release)
                            .map(|cmd| command_box("update-copy-command", cmd, look)),
                    );
                column
                    .child(line(tf("Nyxov {0} is available.", &[&release.version])))
                    .child(
                        Collapsible::new()
                            .motion_id("update-notes-drawer")
                            .open(self.update_open)
                            .content(notes),
                    )
                    .child(buttons)
            }
            UpdateState::Installing(release) => column.child(
                h_flex()
                    .gap(space::SM)
                    .child(super::stage::reveal(
                        div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                        "update-installing-spin",
                        cx,
                    ))
                    .child(line(tf("Installing Nyxov {0}...", &[&release.version]))),
            ),
            UpdateState::Ready(version) => column
                .child(line(tf(
                    "Nyxov {0} is ready. Restart to use it.",
                    &[&version],
                )))
                .child(
                    Button::new("update-restart")
                        .outline()
                        .label(t("Restart"))
                        .tooltip(t("Close Nyxov and open the new version"))
                        .on_click(cx.listener(|this, _, _, cx| this.restart(cx))),
                ),
            UpdateState::Failed(e) => column.child(error_line("update-error", e.clone(), look)),
            _ => return None,
        };
        // The banner rises in once; a state change inside keeps it.
        Some(enter(column, "update-banner-in", cx.reduce_motion()))
    }
}
