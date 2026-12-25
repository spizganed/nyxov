//! The daemon state, its commands and the capture pills.

use super::*;

impl NyxovApp {
    /// Ask the daemon for its facts (GPU profile, bound key).
    pub(super) fn fetch_info(&mut self, cx: &mut Context<Self>) {
        let socket = self.opts.socket.clone();
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move { daemon::request(&socket, &Request::Info) })
                .await;
            if let Ok(Response::Info(info)) = reply {
                let _ = this.update(cx, |this, cx| this.set_info(Some(info), cx));
            }
        })
        .detach();
    }

    /// Set the daemon facts (the poller and tests call it).
    pub fn set_info(&mut self, info: Option<DaemonInfo>, cx: &mut Context<Self>) {
        self.info = info.clone();
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_info(info, cx));
        }
    }

    /// Set the daemon state (the poller and tests call it).
    pub fn on_daemon(&mut self, state: DaemonState, cx: &mut Context<Self>) {
        // The old daemon can take a minute to stop and does not answer then.
        if self.replacing_daemon == Some(true) && !matches!(state, DaemonState::Running(_)) {
            return;
        }
        // A `--bench` run only measures: it never stops or starts a daemon.
        if matches!(state, DaemonState::Outdated(_))
            && self.opts.bench.is_none()
            && self.replacing_daemon.is_none()
        {
            return self.replace_outdated_daemon(cx);
        }
        if matches!(state, DaemonState::Running(_)) {
            self.daemon_was_running = true;
            if std::mem::take(&mut self.toast_when_up) {
                self.show_toast(
                    false,
                    t("Restarted the Nyxov recorder after the update"),
                    None,
                    cx,
                );
            }
        }
        // The first poll starts a daemon that is not running. If the daemon
        // was already running and cleanly exited (e.g. Quit from the tray),
        // never auto-respawn it.
        let first_poll = !std::mem::replace(&mut self.polled, true);
        if first_poll
            && !self.daemon_was_running
            && state == DaemonState::NotRunning
            && self.opts.background
            && !self.opts.first_launch
            && self.opts.bench.is_none()
        {
            self.run_footer_action(FooterAction::StartDaemon, cx);
        }
        let state = match (state, self.start_at) {
            (DaemonState::NotRunning, Some(at)) if at.elapsed() < DAEMON_START_TIMEOUT => {
                DaemonState::Starting
            }
            (DaemonState::NotRunning, Some(_)) => {
                self.start_at = None;
                let e = tf(
                    "The recorder did not start. Run {0} in a terminal to see why.",
                    &[&self.opts.daemon_program.display()],
                );
                self.start_error = Some(e.clone());
                DaemonState::Failed(e)
            }
            (DaemonState::NotRunning, None) if let Some(e) = &self.start_error => {
                DaemonState::Failed(e.clone())
            }
            (state, _) => {
                if matches!(state, DaemonState::Running(_)) {
                    self.start_at = None;
                    self.start_error = None;
                }
                state
            }
        };
        let running = matches!(state, DaemonState::Running(_));
        let was_running = matches!(self.daemon, DaemonState::Running(_));
        // A daemon that restarted between two polls can have the same status.
        if running && (!was_running || self.info.is_none()) && self.opts.background {
            self.fetch_info(cx);
        }
        if self.daemon != state {
            self.stage
                .update(cx, |stage, cx| stage.set_daemon_running(running, cx));
            if let Some(setup) = &self.setup {
                let capped = state.capped_seconds();
                let direct = state.direct_capture();
                setup.update(cx, |s, cx| {
                    s.set_daemon_running(running, cx);
                    s.set_capped_seconds(capped, cx);
                    s.set_direct_capture(direct, cx);
                });
            }
            let recorded = self.recording_file().map(Path::to_path_buf);
            self.daemon = state;
            if self.recording_file() != recorded.as_deref() {
                self.refresh_shown(cx);
                // The finished file has its final size and length now.
                if recorded.is_some() {
                    self.rescan(cx);
                }
            }
            cx.notify();
        }
    }

    /// After an update the old daemon still runs with the old protocol:
    /// stop it and start this version, once. A failure shows as an error.
    fn replace_outdated_daemon(&mut self, cx: &mut Context<Self>) {
        let socket = self.opts.socket.clone();
        self.replacing_daemon = Some(true);
        // This starts the daemon, not the first poll.
        self.polled = true;
        self.daemon = DaemonState::Starting;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_executor()
                .spawn(async move { nyxov_core::ipc::stop_outdated(&socket) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.replacing_daemon = Some(false);
                let failed = match stopped {
                    Ok(true) => {
                        this.start_at = Some(Instant::now());
                        daemon::start(&this.opts.daemon_program)
                            .map(|()| this.toast_when_up = true)
                            .err()
                    }
                    Ok(false) => None,
                    Err(e) => Some(e),
                };
                if let Some(e) = failed {
                    this.start_at = None;
                    let msg = tf("Cannot restart the outdated recorder: {0}", &[&e]);
                    this.start_error = Some(msg.clone());
                    this.on_daemon(DaemonState::Failed(msg), cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn run_footer_action(&mut self, action: FooterAction, cx: &mut Context<Self>) {
        match action {
            FooterAction::StartDaemon => match daemon::start(&self.opts.daemon_program) {
                Ok(()) => {
                    self.start_at = Some(Instant::now());
                    self.start_error = None;
                    self.daemon = DaemonState::Starting;
                }
                Err(e) => {
                    let e = tf(
                        "{0}. Install nyxov-daemon or start it from a terminal.",
                        &[&e],
                    );
                    self.start_at = None;
                    self.start_error = Some(e.clone());
                    self.daemon = DaemonState::Failed(e);
                }
            },
            FooterAction::Pause => {
                self.send_daemon(Request::Pause, t("Cannot stop recording: {0}"), cx)
            }
            FooterAction::Resume => {
                self.send_daemon(Request::Resume, t("Cannot start recording: {0}"), cx)
            }
        }
        cx.notify();
    }

    /// Send `req` to the daemon, then show its new state. `error` is
    /// translated already and has the reason as `{0}`; `tf` only fills it.
    fn send_daemon(&mut self, req: Request, error: &'static str, cx: &mut Context<Self>) {
        let socket = self.opts.socket.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    daemon::request(&socket, &req).map(|reply| (reply, daemon::poll(&socket)))
                })
                .await;
            let _ = this.update(cx, |this, cx| match result {
                Ok((reply, state)) => {
                    if let Response::Error(e) = reply {
                        log::warn!("daemon: {e}");
                        this.show_toast(true, tf(error, &[&e]), None, cx);
                    }
                    this.on_daemon(state, cx)
                }
                Err(e) => {
                    log::warn!("daemon: {e}");
                    // The next status poll replaces the state in the footer.
                    this.show_toast(true, tf(error, &[&e]), None, cx);
                    this.on_daemon(DaemonState::Failed(tf(error, &[&e])), cx)
                }
            });
        })
        .detach();
    }

    /// Start or stop a full recording.
    pub(super) fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        if matches!(self.daemon, DaemonState::Running(_)) {
            let req = Request::Record(RecordAction::Toggle);
            self.send_daemon(req, t("Cannot start or stop the recording: {0}"), cx);
        }
    }

    /// The capture pills of the top bar. With the daemon up: the replay
    /// buffer `[● 28s | ⏸]` and the full recording `[● Rec]`, accent-filled
    /// with its time while it records. Else one status pill that says why
    /// nothing records, with Start when the daemon can start.
    pub(super) fn render_capture_pills(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let view = self.daemon.footer();
        let full: SharedString = match &view.hint {
            Some(hint) => format!("{}. {hint}", view.text).into(),
            None => view.text.clone().into(),
        };
        let muted = look.c(|p| p.text_muted);
        let pill = |id: &'static str| {
            h_flex()
                .id(id)
                .flex_shrink_0()
                .h(size::PILL_H)
                .pl(space::SM)
                .pr(space::XXS)
                .gap(space::XS)
                .items_center()
                .rounded(size::RADIUS)
                .border_1()
                .border_color(look.c(|p| p.border))
                .bg(look.c(|p| p.canvas))
                .text_size(text::DETAIL)
                // A press on a pill must not move the window.
                .occlude()
        };
        let status_text = |mark: AnyElement, label: SharedString, color: gpui_kit::Hsla| {
            let full = full.clone();
            h_flex()
                .id("status-text")
                .min_w_0()
                .gap(space::XS)
                .items_center()
                .child(mark)
                .child(
                    div()
                        .max_w(size::SEARCH_W)
                        .truncate()
                        .font_features(crate::fonts::tnum())
                        .text_color(color)
                        .child(label),
                )
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                })
                .test_support()
        };
        let DaemonState::Running(status) = &self.daemon else {
            let mark = match (&self.daemon, view.tone) {
                (_, Tone::Busy) => Spinner::new().xsmall().color(muted).into_any_element(),
                // `○`: stopped, not broken.
                (DaemonState::NotRunning, _) => div()
                    .flex_shrink_0()
                    .size(size::DOT)
                    .rounded_full()
                    .border_1()
                    .border_color(muted)
                    .into_any_element(),
                _ => dot(look.c(|p| p.danger_text)).into_any_element(),
            };
            let (label, color): (SharedString, _) = match &self.daemon {
                DaemonState::NotRunning => (t("Recorder stopped").into(), muted),
                _ if view.tone == Tone::Error => {
                    (view.text.clone().into(), look.c(|p| p.danger_text))
                }
                _ => (view.text.clone().into(), muted),
            };
            let start = (view.action == Some(FooterAction::StartDaemon)).then(|| {
                Button::new("daemon-start")
                    .ghost()
                    .xsmall()
                    .label(FooterAction::StartDaemon.label())
                    .tooltip(t("Start the recorder"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.run_footer_action(FooterAction::StartDaemon, cx)
                    }))
            });
            return pill("capture-status")
                .when(start.is_none(), |el| el.pr(space::SM))
                .child(status_text(mark, label, color))
                .children(start.map(|b| {
                    h_flex()
                        .gap(space::XS)
                        .child(div().text_color(muted).child("·"))
                        .child(b)
                }))
                .into_any_element();
        };
        let warn_color = look.c(|p| p.warning);
        let (mark_color, text_color) = match view.tone {
            Tone::Live => (look.accent(), look.c(|p| p.text)),
            Tone::Warn => (warn_color, warn_color),
            _ => (muted, muted),
        };
        let toggle = match view.action {
            Some(FooterAction::Pause) => Some((
                FooterAction::Pause,
                Lucide::Pause,
                t("Stop recording the replay buffer"),
            )),
            Some(FooterAction::Resume) => Some((
                FooterAction::Resume,
                Lucide::Play,
                t("Start recording the replay buffer"),
            )),
            _ => None,
        };
        let buffer = pill("capture-buffer")
            .child(status_text(
                // Not a dot: that is the full recording next to it.
                Icon::new(Lucide::RotateCcwClock)
                    .xsmall()
                    .text_color(mark_color)
                    .into_any_element(),
                self.daemon.short().into(),
                text_color,
            ))
            .child(
                div()
                    .w(size::HAIRLINE)
                    .h(space::LG)
                    .bg(look.c(|p| p.border)),
            )
            .child(match toggle {
                Some((action, icon, tip)) => Button::new("daemon-action")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(icon))
                    .tooltip(tip)
                    .accessibility_label(tip)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.run_footer_action(action, cx)),
                    ),
                None => Button::new("daemon-action")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Lucide::Pause))
                    .disabled(true),
            });
        let recording = status.recording;
        let record_tip: SharedString = match (recording, &status.recording_path) {
            (true, Some(path)) => tf("Recording to {0}. Click to stop.", &[&path.display()]).into(),
            (true, None) => t("Recording. Click to stop.").into(),
            (false, _) => t("Start a full recording").into(),
        };
        let record = Button::new("record-toggle")
            .small()
            .h(size::PILL_H)
            .map(|b| match recording {
                true => b.primary().bg(look.rec()).text_color(look.on_rec()),
                false => b.outline(),
            })
            .child(if recording {
                let elapsed = format_duration(std::time::Duration::from_secs(
                    status.recording_seconds.into(),
                ));
                h_flex()
                    .id("recording-time")
                    .gap(space::XS)
                    .items_center()
                    .text_size(text::DETAIL)
                    .child(Icon::new(Lucide::Square).xsmall().text_color(look.on_rec()))
                    .child(div().font_features(crate::fonts::tnum()).child(elapsed))
                    .test_support()
                    .into_any_element()
            } else {
                h_flex()
                    .gap(space::XS)
                    .items_center()
                    .text_size(text::DETAIL)
                    .child(dot(look.rec()))
                    .child(t("Rec"))
                    .into_any_element()
            })
            .tooltip(record_tip.clone())
            .accessibility_label(record_tip)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_recording(cx)));
        h_flex()
            .gap(space::SM)
            .items_center()
            .child(buffer)
            .child(record)
            .into_any_element()
    }

    /// What runs now, for the close dialog: the buffer length or the
    /// recording time. `None` when nothing records.
    pub(super) fn capture_label(&self) -> Option<String> {
        let DaemonState::Running(s) = &self.daemon else {
            return None;
        };
        if s.recording {
            Some(format_duration(std::time::Duration::from_secs(
                s.recording_seconds.into(),
            )))
        } else {
            (s.buffering && !s.paused && !s.halted).then(|| self.daemon.short())
        }
    }
}
