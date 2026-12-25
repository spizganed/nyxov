//! The wizard and the settings page, and what a changed setting applies.

use nyxov_core::cleanup::Cleanup;

use super::*;

impl NyxovApp {
    fn setup_options(&self) -> SetupOptions {
        SetupOptions {
            config_path: self.opts.config_path.clone(),
            daemon_program: self.opts.daemon_program.clone(),
            session: self.opts.session,
            background: self.opts.background,
            install: self.opts.install.clone(),
            updates: self.prefs.updates,
            update: self.update.clone(),
            start_with_system: self.prefs.start_with_system,
            close_action: self.prefs.close_action,
            mic_device: self.prefs.mic_device.clone(),
            language: self.prefs.language,
            accent: self.prefs.accent.clone(),
            tint_icons: self.prefs.tint_icons,
            reduce_motion: self.prefs.reduce_motion,
            custom_titlebar: self.prefs.custom_titlebar,
            shortcuts: self.prefs.shortcuts.clone(),
            hidden_notices: self.prefs.hidden_notices.clone(),
            review_clips: self.prefs.reviewed.is_some(),
            streamable: self.prefs.streamable.clone(),
            links: self.prefs.links(),
        }
    }

    fn new_setup(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let opts = self.setup_options();
        let config = self.opts.config.clone();
        let look = self.prefs.theme;
        let info = self.info.clone();
        let running = matches!(self.daemon, DaemonState::Running(_));
        let setup = cx.new(|cx| Setup::new(mode, config, look, opts, info, running, cx));
        let capped = self.daemon.capped_seconds();
        let direct = self.daemon.direct_capture();
        setup.update(cx, |s, cx| {
            s.set_capped_seconds(capped, cx);
            s.set_direct_capture(direct, cx);
        });
        self._setup_events = Some(cx.subscribe_in(
            &setup,
            window,
            |this, _, ev: &SetupEvent, window, cx| this.on_setup(ev.clone(), window, cx),
        ));
        self.setup = Some(setup);
    }

    /// Show the first-launch wizard with the current config.
    pub fn open_wizard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_setup(Mode::Wizard(Step::Welcome), window, cx);
        self.screen = Screen::Wizard;
        self.focus_setup(window, cx);
        cx.notify();
    }

    /// Show the settings page at `category`.
    pub fn open_settings(
        &mut self,
        category: Category,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screen == Screen::Wizard {
            return;
        }
        let reuse = self
            .setup
            .as_ref()
            .is_some_and(|s| matches!(s.read(cx).mode(), Mode::Settings(_)));
        if !reuse {
            self.new_setup(Mode::Settings(category), window, cx);
        } else if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| {
                s.set_shown(true, cx);
                s.set_mode(Mode::Settings(category), cx);
            });
        }
        self.screen = Screen::Settings;
        self.focus_setup(window, cx);
        cx.notify();
    }

    pub(super) fn focus_setup(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(setup) = &self.setup {
            let handle = gpui_kit::Focusable::focus_handle(setup.read(cx), cx);
            window.focus(&handle, cx);
        }
    }

    pub(super) fn close_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.screen = Screen::Main;
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_shown(false, cx));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn on_setup(&mut self, ev: SetupEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            SetupEvent::Saved { config, finish } => {
                self.apply_config(*config, finish, cx);
                if finish {
                    if self.opts.background {
                        self.apply_autostart(cx);
                    }
                    self.setup = None;
                    self._setup_events = None;
                    self.close_setup(window, cx);
                }
            }
            SetupEvent::Close => {
                // A cancelled wizard is gone; Settings stays alive.
                if self.screen == Screen::Wizard {
                    self.setup = None;
                    self._setup_events = None;
                }
                self.close_setup(window, cx)
            }
            SetupEvent::Look(theme) => self.set_look(theme, window, cx),
            SetupEvent::Scale(scale) => self.set_scale(scale, window, cx),
            SetupEvent::Language(lang) => self.set_language(lang, window, cx),
            SetupEvent::RunWizard => self.open_wizard(window, cx),
            SetupEvent::Updates(mode) => {
                self.prefs.updates = mode;
                self.save_prefs();
            }
            SetupEvent::StartWithSystem(on) => {
                self.prefs.start_with_system = on;
                self.save_prefs();
                self.apply_autostart(cx);
            }
            SetupEvent::CloseAction(action) => {
                self.prefs.close_action = action;
                self.save_prefs();
            }
            SetupEvent::HiddenNotices(ids) => {
                self.prefs.hidden_notices = ids;
                self.save_prefs();
            }
            SetupEvent::ReviewClips(on) => self.set_review_clips(on),
            SetupEvent::Links(links) => {
                self.prefs.link_hosts = Some(links.names());
                self.save_prefs();
                self.apply_links(cx);
            }
            SetupEvent::Streamable(user) => {
                self.prefs.streamable = user;
                self.save_prefs();
                self.apply_links(cx);
            }
            SetupEvent::MicDevice(device) => {
                self.prefs.mic_device = device;
                self.save_prefs();
            }
            SetupEvent::AutoDeleteAsked => {
                // The daemon reads the stars from this file.
                let ui_toml = match (self.try_save_prefs(), &self.opts.prefs_path) {
                    (Ok(()), Some(path)) => Ok(path.clone()),
                    (Ok(()), None) => Err("no star list".to_string()),
                    (Err(e), _) => Err(e.to_string()),
                };
                if let Some(setup) = &self.setup {
                    setup.update(cx, |s, cx| s.look_for_old_clips(ui_toml, cx));
                }
            }
            SetupEvent::ConfigureShortcuts => {
                let socket = self.opts.socket.clone();
                cx.spawn(async move |this, cx| {
                    let reply = cx
                        .background_executor()
                        .spawn(
                            async move { daemon::request(&socket, &Request::ConfigureShortcuts) },
                        )
                        .await;
                    let _ = this.update(cx, |this, cx| match reply {
                        Ok(Response::Ok) => this.fetch_info(cx),
                        Ok(Response::Error(e)) => this.change_refused(&e, cx),
                        Err(e) => this.change_refused(&e, cx),
                        _ => {}
                    });
                })
                .detach();
            }
            SetupEvent::CheckUpdate => self.check_update(true, cx),
            SetupEvent::InstallUpdate => self.install_update(None, cx),
            SetupEvent::Restart => self.restart(cx),
            SetupEvent::Accent(hex) => {
                self.prefs.accent = hex;
                self.apply_look(window, cx);
            }
            SetupEvent::TintIcons(on) => {
                self.prefs.tint_icons = on;
                self.apply_look(window, cx);
            }
            SetupEvent::ReduceMotion(on) => {
                self.prefs.reduce_motion = on;
                cx.set_reduce_motion(on);
                self.save_prefs();
            }
            SetupEvent::CustomTitlebar(on) => {
                self.prefs.custom_titlebar = on;
                self.save_prefs();
                if cfg!(target_os = "linux") {
                    window.request_decorations(if on {
                        gpui_kit::WindowDecorations::Client
                    } else {
                        gpui_kit::WindowDecorations::Server
                    });
                }
                cx.notify();
            }
            SetupEvent::Shortcuts(keys) => {
                super::rebind_keys(&keys, cx);
                self.prefs.shortcuts = keys;
                self.save_prefs();
            }
            SetupEvent::ResetApp => self.reset_prefs(false, window, cx),
            SetupEvent::ResetAll => self.reset_prefs(true, window, cx),
        }
    }

    /// The share menus show the hosts of the prefs.
    pub(super) fn apply_links(&mut self, cx: &mut Context<Self>) {
        let links = self.prefs.links();
        self.stage.update(cx, |s, cx| s.set_links(links, cx));
        cx.notify();
    }

    /// Sets the login entry as the prefs say, and shows a failure.
    fn apply_autostart(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = autostart::apply(self.prefs.start_with_system) {
            let text = format!("{}: {e}", crate::i18n::t("Start with system"));
            self.show_toast(true, text, None, cx);
        }
    }

    /// Settings reset `ui.toml`: App & Appearance, or (`all`) every
    /// setting. Clip data (stars, volumes) stays.
    fn reset_prefs(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let titlebar = self.prefs.custom_titlebar;
        self.prefs.reset_app();
        if all {
            self.prefs.updates = Default::default();
            self.prefs.shortcuts.clear();
            self.set_review_clips(false);
            super::rebind_keys(&self.prefs.shortcuts, cx);
        }
        if self.opts.background {
            self.apply_autostart(cx);
        }
        if titlebar != self.prefs.custom_titlebar && cfg!(target_os = "linux") {
            window.request_decorations(gpui_kit::WindowDecorations::Client);
        }
        self.set_language(self.prefs.language, window, cx);
        self.apply_look(window, cx);
        if let Some(setup) = &self.setup {
            let prefs = self.prefs.clone();
            setup.update(cx, |s, cx| s.set_prefs(&prefs, cx));
        }
    }

    /// Use a config that Settings or the wizard wrote. The daemon reads
    /// `config.toml` only at start, so a running daemon restarts. The
    /// wizard also starts a daemon that does not run yet.
    fn apply_config(&mut self, config: Config, finish: bool, cx: &mut Context<Self>) {
        self.opts.save_dir = config.resolved_save_dir();
        self.opts.hotkey = config.hotkey.save_clip.clone();
        // A config that failed to load says nothing about what the daemon runs.
        let restart = self.opts.config_error.is_some() || self.opts.config.restart_needed(&config);
        let mut live = config.live();
        live.cleanup = live.cleanup.and_then(|c| {
            let ui_toml = self.opts.prefs_path.clone()?;
            Some(Cleanup { ui_toml, ..c })
        });
        let live = Request::SetLive(live);
        self.opts.config = config;
        self.opts.config_error = None;
        self.rescan(cx);
        match &self.daemon {
            DaemonState::Running(_) => {
                if restart {
                    self.start_at = Some(Instant::now());
                }
                let socket = self.opts.socket.clone();
                let req = if restart { Request::Restart } else { live };
                cx.spawn(async move |this, cx| {
                    let reply = cx
                        .background_executor()
                        .spawn(async move { daemon::request(&socket, &req) })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match reply {
                            Ok(Response::Error(e)) => this.change_refused(&e, cx),
                            Err(e) => this.change_refused(&e, cx),
                            Ok(_) => {}
                        }
                        // The next `Running` asks the new daemon.
                        if restart {
                            this.info = None;
                        }
                    });
                })
                .detach();
            }
            _ if finish && self.opts.background => {
                self.run_footer_action(FooterAction::StartDaemon, cx)
            }
            _ => {}
        }
    }

    fn change_refused(&mut self, why: &dyn std::fmt::Display, cx: &mut Context<Self>) {
        log::warn!("daemon config: {why}");
        let text = tf(
            "Could not apply the change: {0}. Try restarting Nyxov.",
            &[&why],
        );
        self.show_toast(true, text, None, cx);
    }

    pub(super) fn set_look(
        &mut self,
        theme: ThemeName,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.theme = theme;
        self.apply_look(window, cx);
    }

    pub(super) fn set_scale(
        &mut self,
        scale: UiScale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.ui_scale = scale;
        self.apply_look(window, cx);
    }

    /// Install the look of the prefs (theme, size, accent, icon tint) and
    /// save `ui.toml`. The tray reads the accent from the file.
    pub fn apply_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let p = &self.prefs;
        Look::new(p.theme, p.ui_scale, p.accent_rgb(), p.tint_icons).apply(Some(window), cx);
        self.save_prefs();
        cx.notify();
        self.stage.update(cx, |_, cx| cx.notify());
        let theme = self.prefs.theme;
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_look(theme, cx));
        }
    }

    pub(super) fn set_language(
        &mut self,
        language: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.language = language;
        i18n::set_language(language);
        self.save_prefs();
        self.search.update(cx, |s, cx| {
            s.set_placeholder(t("Search clips (Ctrl+F)"), window, cx);
        });
        cx.notify();
        self.stage.update(cx, |_, cx| cx.notify());
        if let Some(setup) = &self.setup {
            setup.update(cx, |s, cx| s.set_language(language, window, cx));
        }
    }
}
