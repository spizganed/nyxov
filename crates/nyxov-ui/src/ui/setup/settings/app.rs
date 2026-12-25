//! Settings rows for clips, shortcuts, look, language and startup.

use std::path::PathBuf;
use std::time::SystemTime;

use nyxov_core::cleanup::{self, Clip};
use nyxov_core::config::Corner;

use super::*;
use crate::library::format_size;
use crate::update::InstallKind;

fn keyring(done: crate::secret::Result<()>) -> Result<(), String> {
    done.map_err(|e| tf("The keyring of your system does not work: {0}", &[&e]))
}

impl Setup {
    /// A daemon switch with its ↺.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn clip_switch(
        &self,
        id: &'static str,
        (icon, title): (Lucide, &'static str),
        desc: Option<SharedString>,
        get: fn(&mut Config) -> &mut bool,
        on: bool,
        default: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let switch = switch(id, title, on).on_click(cx.listener(move |this, on: &bool, _, cx| {
            let on = *on;
            this.edit(cx, |c| *get(c) = on);
            if on && id == "direct-capture" {
                this.set_up_direct(cx);
            }
        }));
        let revert = self.with_revert(
            switch,
            id,
            on != default,
            move |this, cx| this.edit(cx, |c| *get(c) = default),
            cx,
        );
        match desc {
            // What the user accepts with it, and its state.
            Some(d) if id == "direct-capture" => setting_row_open((icon, title), d, revert, look),
            d => setting_row((icon, title), d, revert, look),
        }
        .into_any_element()
    }

    pub(super) fn clips_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let d = Config::default();
        let mut rows = vec![self.folder_row(look, cx), self.container_row(look, cx)];
        // Hidden until the Library can filter by game; shown while it is on
        // so a user who turned it on earlier can turn it off.
        if self.saved.organize_by_game {
            rows.push(self.clip_switch(
                "organize-by-game",
                (Lucide::FolderTree, t("Sort clips into game folders")),
                Some(t("Each clip goes into a subfolder named after the game.").into()),
                |c| &mut c.organize_by_game,
                self.draft.organize_by_game,
                d.organize_by_game,
                look,
                cx,
            ));
        }
        rows.push(self.review_row(look, cx));
        rows.extend(self.link_rows(look, cx));
        rows
    }

    /// Windows can delete for good on a drive without a Recycle Bin, and the
    /// daemon cannot use the Trash from a Flatpak.
    pub(super) fn can_auto_delete(&self) -> bool {
        cfg!(target_os = "linux") && self.opts.install != InstallKind::Flatpak
    }

    pub(super) fn notify_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let d = Config::default();
        vec![
            self.clip_switch(
                "notify",
                (Lucide::BellRing, t("Desktop notification on save")),
                None,
                |c| &mut c.notify,
                self.draft.notify,
                d.notify,
                look,
                cx,
            ),
            self.clip_switch(
                "notify-warnings",
                (
                    Lucide::TriangleAlert,
                    t("Desktop notification for warnings"),
                ),
                Some(
                    t("When recording stops by itself, a clip fails or the disk is almost full.")
                        .into(),
                ),
                |c| &mut c.notify_warnings,
                self.draft.notify_warnings,
                d.notify_warnings,
                look,
                cx,
            ),
        ]
    }

    pub(super) fn overlay_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let d = Config::default();
        let mut note = t(
            "A small note over the game when a clip is saved, a recording starts or stops, or something fails.",
        )
        .to_string();
        // Windows keeps the note out of every capture.
        if cfg!(target_os = "linux") {
            note = format!("{note} {}", t("On Linux it also shows in the clip."));
        }
        let mut rows = vec![self.clip_switch(
            "overlay",
            (Lucide::PictureInPicture2, t("On-screen note")),
            Some(note.into()),
            |c| &mut c.overlay.enabled,
            self.draft.overlay.enabled,
            d.overlay.enabled,
            look,
            cx,
        )];
        if self.draft.overlay.enabled {
            rows.push(self.overlay_corner_row(look, cx));
        }
        rows
    }

    fn overlay_corner_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let corner = self.draft.overlay.corner;
        let picker = segmented(
            "overlay-corner",
            vec![
                Segment::new("↖", t("Top left")),
                Segment::new("↗", t("Top right")),
                Segment::new("↙", t("Bottom left")),
                Segment::new("↘", t("Bottom right")),
            ],
            Corner::ALL.iter().position(|c| *c == corner),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |this, cx| {
                    this.edit(cx, |c| c.overlay.corner = Corner::ALL[ix]);
                });
            },
        );
        setting_row(
            (Lucide::Move, t("Corner of the note")),
            None,
            self.with_revert(
                picker,
                "overlay-corner",
                corner != Corner::default(),
                |this, cx| this.edit(cx, |c| c.overlay.corner = Corner::default()),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// "Review new clips" is in `ui.toml` and applies at once.
    fn review_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let title = t("Review new clips");
        let toggle = switch("review-clips", title, self.review_clips)
            .on_click(cx.listener(|this, on: &bool, _, cx| this.set_review_clips(*on, cx)));
        setting_row(
            (Lucide::Eye, title),
            Some(t("Go through the clips saved from now on, one by one: keep, star or delete each with one key.").into()),
            self.with_revert(
                toggle,
                "review-clips",
                self.review_clips,
                |this, cx| this.set_review_clips(false, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// The link hosts of the share menus, and the account for Streamable.
    pub(in crate::ui::setup) fn link_rows(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let hosts = crate::ui::all_hosts(nyxov_cloud::Expiry::Hours24);
        let picks =
            h_flex()
                .flex_wrap()
                .gap(space::XS)
                .children(hosts.into_iter().enumerate().map(|(ix, host)| {
                    let on = self.links.has(ix);
                    Button::new(("link-host", ix))
                        .outline()
                        .small()
                        .role(gpui_kit::Role::CheckBox)
                        .toggled(on)
                        .selected(on)
                        .border_color(match on {
                            true => look.accent(),
                            false => look.c(|p| p.border),
                        })
                        .accessibility_label(host.name())
                        .tooltip(crate::ui::stage::host_note(host))
                        .child(
                            h_flex()
                                .gap(space::XS)
                                .when(!on, |el| el.opacity(0.55))
                                .child(crate::ui::host_logo(host))
                                .child(host.name()),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.links = this.links.toggled(ix);
                            cx.emit(SetupEvent::Links(this.links));
                            cx.notify();
                        }))
                }));
        let about =
            t("The sites that the share button offers. With only one, it uploads right away.");
        let mut rows = vec![
            setting_block(
                (Lucide::Share2, t("Link hosts")),
                Some(about.into()),
                picks,
                look,
            )
            .into_any_element(),
        ];
        if self.links.has_streamable() {
            rows.push(self.streamable_row(look, cx));
        }
        rows
    }

    fn streamable_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .outline()
                .label(label)
                .disabled(self.streamable_busy)
        };
        let control = match (&self.streamable, &self.inputs.streamable) {
            (Some(user), _) => h_flex()
                .gap(space::MD)
                .child(note(tf("Connected as {0}.", &[user]), look))
                .child(
                    button("streamable-off", t("Disconnect"))
                        .on_click(cx.listener(|this, _, _, cx| this.disconnect_streamable(cx))),
                )
                .into_any_element(),
            (None, Some([user, password])) => v_flex()
                .gap(space::SM)
                .w(size::FIELD_W)
                .child(Input::new(user))
                .child(Input::new(password))
                .child(
                    button("streamable-on", t("Connect"))
                        .on_click(cx.listener(|this, _, _, cx| this.connect_streamable(cx))),
                )
                .into_any_element(),
            (None, None) => div().into_any_element(),
        };
        let about = t(
            "Adds your Streamable account to the link hosts. Streamable has no official upload for other apps, so it can stop working at any time. The password goes into the keyring of your system.",
        );
        setting_row_open(
            (Lucide::Link, t("Streamable account")),
            about,
            v_flex().gap(space::XS).child(control).children(
                (self.streamable_error.as_ref())
                    .map(|e| error_line("streamable-error", e.clone(), look)),
            ),
            look,
        )
        .into_any_element()
    }

    /// Ask Streamable, then store the account in the keyring.
    pub(in crate::ui::setup) fn connect_streamable(&mut self, cx: &mut Context<Self>) {
        let Some([user, password]) = &self.inputs.streamable else {
            return;
        };
        let login = nyxov_cloud::Login {
            user: user.read(cx).value().trim().to_string(),
            password: password.read(cx).value().to_string(),
        };
        if login.user.is_empty() || login.password.is_empty() || self.streamable_busy {
            return;
        }
        let user = login.user.clone();
        self.streamable_job(Some(user), cx, move || {
            match nyxov_cloud::check_login(&Default::default(), &login) {
                Ok(true) => keyring(crate::secret::save(&login)),
                Ok(false) => {
                    Err(t("Streamable does not accept this e-mail or password.").to_string())
                }
                Err(e) => Err(e.to_string()),
            }
        });
    }

    fn disconnect_streamable(&mut self, cx: &mut Context<Self>) {
        self.streamable_job(None, cx, || keyring(crate::secret::delete()));
    }

    /// Run `job` away from the window. When it worked, `user` is connected.
    fn streamable_job(
        &mut self,
        user: Option<String>,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) {
        self.streamable_busy = true;
        self.streamable_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |this, cx| {
                this.streamable_busy = false;
                match done {
                    Ok(()) => {
                        this.streamable = user.clone();
                        this.links = this.links.with_account(user.is_some());
                        // The next render makes empty fields.
                        this.inputs.streamable = None;
                        cx.emit(SetupEvent::Streamable(user));
                    }
                    Err(e) => this.streamable_error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::ui::setup) fn set_review_clips(&mut self, on: bool, cx: &mut Context<Self>) {
        self.review_clips = on;
        cx.emit(SetupEvent::ReviewClips(on));
        cx.notify();
    }

    pub(super) fn auto_delete_rows(&self, look: &Look, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let title = t("Delete old clips");
        let on = self.draft.auto_delete;
        let toggle =
            switch("auto-delete", title, on).on_click(cx.listener(|this, on: &bool, _, cx| {
                if *on {
                    // A start value: the question shows what it would delete.
                    if this.draft.cleanup_limits() == Default::default() {
                        this.edit(cx, |c| c.auto_delete_days = Some(30));
                        this.reset_fields(cx);
                    }
                    this.ask_auto_delete(cx);
                } else {
                    this.edit(cx, |c| c.auto_delete = false);
                }
            }));
        let off =
            |this: &mut Self, cx: &mut Context<Self>| this.edit(cx, |c| c.auto_delete = false);
        let limit = |num: Num, id, title, desc, unit, cx: &mut Context<Self>| {
            let clear = move |this: &mut Self, cx: &mut Context<Self>| {
                this.edit(cx, |c| num.set(c, None));
                this.reset_fields(cx);
            };
            let input = self.num_input(num, unit, None, look, cx);
            let changed = num.get(&self.draft).is_some();
            let control = self.with_revert(input, id, changed, clear, cx);
            setting_row(title, Some(SharedString::from(desc)), control, look).into_any_element()
        };
        [
            setting_row(
                (Lucide::Trash, title),
                Some(t("After each saved clip, old ones move to the Trash. The Trash still uses disk space until you empty it. Clips with a star, edited or renamed clips, full recordings and clips from the last 24 hours always stay.").into()),
                self.with_revert(toggle, "auto-delete", on, off, cx),
                look,
            )
            .into_any_element(),
            limit(
                Num::DeleteDays,
                "delete-days",
                (Lucide::CalendarDays, t("Older than")),
                t("Set an age, a total size or both, then turn it on. Changing the limits or the clip folder turns it off."),
                t("days"),
                cx,
            ),
            limit(
                Num::DeleteGb,
                "delete-gb",
                (Lucide::Database, t("Total size over")),
                t("The oldest clips go first. Clips with a star and full recordings do not count."),
                "GB",
                cx,
            ),
        ]
    }

    fn ask_auto_delete(&mut self, cx: &mut Context<Self>) {
        self.confirm = Some(Confirm::AutoDelete);
        self.cleanup = None;
        self.cleanup_task = None;
        cx.emit(SetupEvent::AutoDeleteAsked);
        cx.notify();
    }

    /// Look up what the cleanup would delete now, for the confirm. `ui_toml`
    /// holds the stars.
    pub fn look_for_old_clips(&mut self, ui_toml: Result<PathBuf, String>, cx: &mut Context<Self>) {
        let dir = self.draft.resolved_save_dir();
        let (by_game, limits) = (self.draft.organize_by_game, self.draft.cleanup_limits());
        let look = cx.background_executor().spawn(async move {
            let stars = cleanup::read_stars(&ui_toml?)?;
            let mut saved_game = |c: &Clip| nyxov_encode::saved_clip_game(&c.path);
            let now = SystemTime::now();
            let clips = cleanup::plan(
                &dir,
                by_game,
                limits,
                &stars,
                now,
                usize::MAX,
                &mut saved_game,
            )?;
            // A file system that cannot tell about open files never deletes.
            if let Some(c) = clips.first() {
                cleanup::in_use(&c.path).map_err(|e| format!("{}: {e}", c.path.display()))?;
            }
            Ok(clips)
        });
        self.cleanup_task = Some(cx.spawn(async move |this, cx| {
            let found = look.await;
            let _ = this.update(cx, |this, cx| {
                this.cleanup = Some(found);
                cx.notify();
            });
        }));
    }

    /// The body of the confirm: the number, the size and the oldest clips.
    pub(super) fn auto_delete_preview(&self, look: &Look) -> AnyElement {
        const SHOWN: usize = 8;
        let clips = match &self.cleanup {
            None => return note(t("Checking your clips…"), look).into_any_element(),
            Some(Err(e)) => {
                let text = tf("Cannot check the clips: {0}", &[e]);
                return error_line("auto-delete-error", text, look).into_any_element();
            }
            Some(Ok(clips)) if clips.is_empty() => {
                return note(t("No clip is over these limits now."), look).into_any_element();
            }
            Some(Ok(clips)) => clips,
        };
        let size = format_size(clips.iter().map(|c| c.bytes).sum());
        let lines = clips.iter().take(SHOWN).map(|c| {
            let name = c.path.file_name().unwrap_or_default().to_string_lossy();
            note(format!("{name} \u{b7} {}", format_size(c.bytes)), look)
        });
        v_flex()
            .id("auto-delete-list")
            .gap(space::XS)
            .child(tf(
                "Clips that go to the Trash: {0} ({1})",
                &[&clips.len(), &size],
            ))
            .children(lines)
            .when(clips.len() > SHOWN, |el| el.child(note("…", look)))
            .child(tf(
                "The oldest go first, at most {0} after each saved clip.",
                &[&cleanup::MAX_PER_RUN],
            ))
            .test_support()
            .into_any_element()
    }

    /// The switch for the sounds of the pause key and the record key.
    pub(super) fn key_cue_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        self.clip_switch(
            "key-cue",
            (Lucide::Keyboard, t("Pause and record key sounds")),
            Some(
                t("A quiet sound when a key pauses, resumes, or starts or stops a recording.")
                    .into(),
            ),
            |c| &mut c.key_cue,
            self.draft.key_cue,
            Config::default().key_cue,
            look,
            cx,
        )
    }

    /// The two columns: global daemon keys and the in-app shortcuts.
    pub(super) fn global_keys(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut global = vec![
            self.key_row(HotkeyField::Save, look, cx),
            self.key_row(HotkeyField::ToggleBuffer, look, cx),
            self.key_row(HotkeyField::ToggleRecording, look, cx),
            self.key_row(HotkeyField::SaveLast, look, cx),
            self.save_last_row(look, cx),
            self.key_row(HotkeyField::Marker, look, cx),
        ];
        if !cfg!(windows) {
            global.push(self.evdev_row(look, cx));
        }
        global
    }

    /// `columns`: two in a wide card, one when the card has half the page.
    pub(super) fn app_keys(
        &self,
        columns: u16,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        // A fixed key, never changed: the empty reset slot keeps its keycap
        // on the same right edge as the rebindable ones.
        let mute = self.with_revert(keycap("Alt+1..9", look), "mute-track", false, |_, _| {}, cx);
        let shortcuts: Vec<AnyElement> = (0..SHORTCUTS.len())
            .map(|ix| self.shortcut_row(ix, look, cx))
            .chain([
                setting_row((Lucide::VolumeX, t("Mute track")), None, mute, look)
                    .into_any_element(),
            ])
            .collect();
        vec![
            div()
                .id("app-shortcuts")
                .w_full()
                .grid()
                .grid_cols(columns)
                .gap_x(space::MD)
                .gap_y(space::SM)
                .children(shortcuts)
                .test_support()
                .into_any_element(),
        ]
    }

    /// The clip length of the short save key.
    fn save_last_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let default = Config::default().hotkey.save_last_seconds;
        setting_row(
            (Lucide::Clock, t("Short clip length")),
            Some(t("For the short save key. A clip can be a little longer.").into()),
            self.with_revert(
                self.num_input(Num::SaveLast, "", None, look, cx),
                "num-save-last",
                self.draft.hotkey.save_last_seconds != default,
                |this, cx| {
                    this.edit(cx, |c| Num::SaveLast.set(c, None));
                    this.sync_inputs = true;
                },
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// One in-app shortcut: its key cap records a new key on click.
    fn shortcut_row(&self, ix: usize, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let shortcut = &SHORTCUTS[ix];
        let key = shortcut.key_in(&self.shortcuts).to_string();
        let control: AnyElement = if self.recording_key == Some(KeyTarget::App(ix)) {
            v_flex()
                .items_end()
                .gap(space::XS)
                .child(
                    h_flex()
                        .id("shortcut-recorder")
                        .gap(space::SM)
                        .track_focus(&self.key_focus)
                        .key_context("KeyRecorder")
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            this.on_key(ev, window, cx)
                        }))
                        .h(size::SEGMENT_H)
                        .px(space::SM)
                        .border_2()
                        .border_color(look.c(|p| p.focus))
                        .rounded(size::RADIUS)
                        .child(note(t("Press the new key"), look))
                        .child(self.cancel_key_button(cx))
                        .test_support(),
                )
                .when_some(self.key_error, |el, e| {
                    el.child(error_line("shortcut-error", e, look).test_support())
                })
                .into_any_element()
        } else {
            Button::new(("shortcut", ix))
                .outline()
                .small()
                .label(setup::shortcut_label(&key))
                .tooltip(t("Click, then press the new key"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_key_recording(KeyTarget::App(ix), window, cx)
                }))
                .into_any_element()
        };
        let control = self.with_revert(
            control,
            shortcut.id,
            key != shortcut.key,
            move |this, cx| {
                let _ = this.set_shortcut(ix, None, cx);
            },
            cx,
        );
        setting_row((shortcut.icon, (shortcut.label)()), None, control, look).into_any_element()
    }

    pub(in crate::ui::setup) fn close_action_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let close_selected = match self.close_action {
            None => Some(0),
            Some(CloseAction::Tray) => Some(1),
            Some(CloseAction::Quit) => Some(2),
        };
        let entity = cx.entity();
        let close_control = segmented(
            "close-action",
            vec![
                Segment::new(t("Ask"), t("Ask what to do when closing the window")),
                // Short label: the long one spilled out in some languages.
                Segment::new(t("Tray"), t("Minimize to tray and keep recording")),
                Segment::new(t("Quit"), t("Stop the recorder and quit Nyxov completely")),
            ],
            close_selected,
            size::SEGMENT_WIDE_W,
            look,
            move |ix, _, cx| {
                let action = match ix {
                    1 => Some(CloseAction::Tray),
                    2 => Some(CloseAction::Quit),
                    _ => None,
                };
                entity.update(cx, |this, cx| this.set_close_action(action, cx));
            },
        );
        setting_row(
            (Lucide::CircleX, t("When closing window")),
            Some(t("Choose whether clicking X keeps recording in the tray or quits Nyxov.").into()),
            self.with_revert(
                close_control,
                "close-action",
                self.close_action.is_some(),
                |this, cx| this.set_close_action(None, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    fn set_close_action(&mut self, action: Option<CloseAction>, cx: &mut Context<Self>) {
        self.close_action = action;
        cx.emit(SetupEvent::CloseAction(action));
        cx.notify();
    }

    fn set_start_with_system(&mut self, on: bool, cx: &mut Context<Self>) {
        self.start_with_system = on;
        cx.emit(SetupEvent::StartWithSystem(on));
        cx.notify();
    }

    pub(in crate::ui::setup) fn start_with_system_row(
        &self,
        title: &'static str,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.start_with_system;
        let default = Prefs::default().start_with_system;
        setting_row(
            (Lucide::Power, title),
            Some(t("Record from login, with no window open.").into()),
            self.with_revert(
                switch("start-with-system", title, on)
                    .tooltip(t("Start the replay buffer when you log in"))
                    .on_click(
                        cx.listener(|this, on: &bool, _, cx| this.set_start_with_system(*on, cx)),
                    ),
                "start-with-system",
                on != default,
                move |this, cx| this.set_start_with_system(default, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    /// Set the accent and apply it. `sync` writes it into the hex field
    /// (a preset or ↺; not while the user types there).
    pub(in crate::ui::setup) fn set_accent(
        &mut self,
        hex: String,
        sync: bool,
        cx: &mut Context<Self>,
    ) {
        if self.accent.eq_ignore_ascii_case(&hex) {
            return;
        }
        self.accent = hex.clone();
        self.sync_inputs |= sync;
        cx.emit(SetupEvent::Accent(hex));
        cx.notify();
    }

    /// The same row in Settings and in the setup guide.
    pub(in crate::ui::setup) fn motion_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let set = |this: &mut Self, on: bool, cx: &mut Context<Self>| {
            this.reduce_motion = on;
            cx.emit(SetupEvent::ReduceMotion(on));
            cx.notify();
        };
        let title = t("Reduce animations");
        setting_row(
            (Lucide::Sparkles, title),
            Some(t("Pages, menus and switches change at once or with a short fade.").into()),
            self.with_revert(
                switch("reduce-motion", title, self.reduce_motion)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| set(this, *on, cx))),
                "reduce-motion",
                self.reduce_motion,
                move |this, cx| set(this, false, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    fn accent_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let current = tokens::parse_hex(&self.accent).unwrap_or(tokens::DEFAULT_ACCENT);
        let dots = ACCENTS.iter().enumerate().map(|(ix, hex)| {
            let rgb = tokens::parse_hex(hex).unwrap_or(tokens::DEFAULT_ACCENT);
            let (on, look) = (rgb == current, *look);
            let pick = cx.listener(move |this, _: &gpui_kit::ClickEvent, _, cx| {
                this.set_accent(hex.to_string(), true, cx)
            });
            Eased::new(("accent-pick", ix), on, move |t| {
                let el = div().id(("accent", ix));
                control(el, Role::RadioButton, *hex, on, &look)
                    .size(size::PILL_H)
                    .rounded(size::RADIUS)
                    .cursor_pointer()
                    .bg(tokens::color(rgb))
                    .border_2()
                    .border_color(Look::mix(look.c(|p| p.border), look.c(|p| p.text), t))
                    .on_click(pick)
                    .test_support()
                    .into_any_element()
            })
        });
        let control = h_flex().gap(space::SM).children(dots).child(
            h_flex()
                .gap(space::XS)
                .child(
                    div()
                        .id("accent-preview")
                        .flex_shrink_0()
                        .size(size::ICON)
                        .rounded(size::RADIUS_SM)
                        .bg(tokens::color(current)),
                )
                .when_some(self.inputs.accent.clone(), |el, input| {
                    el.child(
                        div()
                            .w(size::HEX_W)
                            .child(Input::new(&input).id("accent-input")),
                    )
                }),
        );
        let default = Prefs::default().accent;
        let changed = current != tokens::DEFAULT_ACCENT;
        setting_row(
            (Lucide::Palette, t("Accent color")),
            None,
            self.with_revert(
                control,
                "accent",
                changed,
                move |this, cx| this.set_accent(default.clone(), true, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    pub(super) fn app_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let entity = cx.entity();
        let themes = segmented(
            "theme",
            ThemeName::ALL
                .iter()
                .map(|th| Segment::new(th.label(), tf("Use the {0} theme", &[&th.label()])))
                .collect(),
            ThemeName::ALL.iter().position(|t| *t == self.look),
            size::THEME_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |_, cx| cx.emit(SetupEvent::Look(ThemeName::ALL[ix])));
            },
        );
        let entity = cx.entity();
        let scales = segmented(
            "ui-scale",
            UiScale::ALL
                .iter()
                .map(|s| {
                    let label = format!("{}%", s.percent());
                    let tip = tf("Show the interface at {0}", &[&label]);
                    Segment::new(label, tip)
                })
                .collect(),
            UiScale::ALL.iter().position(|s| *s == look.scale),
            size::SEGMENT_W,
            look,
            move |ix, _, cx| {
                entity.update(cx, |_, cx| cx.emit(SetupEvent::Scale(UiScale::ALL[ix])));
            },
        );
        let tint = self.tint_icons;
        vec![
            setting_row(
                (Lucide::SunMoon, t("Theme")),
                None,
                self.with_revert(
                    themes,
                    "theme",
                    self.look != ThemeName::default(),
                    |_, cx| cx.emit(SetupEvent::Look(ThemeName::default())),
                    cx,
                ),
                look,
            )
            .into_any_element(),
            self.accent_row(look, cx),
            setting_row(
                (Lucide::Paintbrush, t("Tint app & tray icons with accent")),
                None,
                self.with_revert(
                    switch("tint-icons", t("Tint app & tray icons with accent"), tint).on_click(
                        cx.listener(|this, on: &bool, _, cx| {
                            this.tint_icons = *on;
                            cx.emit(SetupEvent::TintIcons(*on));
                            cx.notify();
                        }),
                    ),
                    "tint-icons",
                    !tint,
                    |this, cx| {
                        this.tint_icons = true;
                        cx.emit(SetupEvent::TintIcons(true));
                        cx.notify();
                    },
                    cx,
                ),
                look,
            )
            .into_any_element(),
            self.motion_row(look, cx),
            setting_row(
                (Lucide::ZoomIn, t("Interface size")),
                None,
                self.with_revert(
                    scales,
                    "ui-scale",
                    look.scale != UiScale::default(),
                    |_, cx| cx.emit(SetupEvent::Scale(UiScale::default())),
                    cx,
                ),
                look,
            )
            .into_any_element(),
            self.language_row(look, cx),
        ]
    }

    fn set_language_pref(&mut self, lang: Language, cx: &mut Context<Self>) {
        self.language = lang;
        self.language_picker_open = false;
        cx.emit(SetupEvent::Language(lang));
        cx.notify();
    }

    fn language_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let setup = cx.entity();
        let entity = setup.clone();
        let look_copy = *look;
        let current_label: SharedString = match self.language {
            Language::Auto => {
                format!("{} ({})", t("Auto"), Language::Auto.resolve().native_name()).into()
            }
            lang => lang.native_name().into(),
        };
        let picker = gpui_kit::component::popover::Popover::new("language-popover")
            .rounded(size::RADIUS_LG)
            .anchor(gpui_kit::Anchor::TopRight)
            .trigger(
                Button::new("language-picker")
                    .outline()
                    .label(current_label)
                    .dropdown_caret(true)
                    .tooltip(t("Display language. Changes take effect immediately."))
                    .selected(self.language_picker_open),
            )
            .open(self.language_picker_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| this.set_language_picker_open(*open, cx));
            })
            .content(move |_, _, cx| {
                let selected_lang = setup.read(cx).language;
                let list = v_flex()
                    .id("language-list")
                    .w(size::POPOVER_W)
                    .max_h(size::PICKER_H)
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(look_copy.c(|p| p.border))
                    .rounded(size::RADIUS)
                    .children(Language::ALL.iter().enumerate().map(|(ix, &lang)| {
                        let selected = lang == selected_lang;
                        let setup = setup.clone();
                        let label: SharedString = if lang == Language::Auto {
                            t("Auto").into()
                        } else {
                            lang.native_name().into()
                        };
                        Button::new(("language-option", ix))
                            .ghost()
                            .w_full()
                            .selected(selected)
                            .when(selected, |b| b.bg(look_copy.c(|p| p.selected)))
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
                                setup.update(cx, |this, cx| this.set_language_pref(lang, cx));
                            })
                    }))
                    .test_support();
                enter(list, "language-list-in", cx.reduce_motion())
            });
        setting_row(
            (Lucide::Languages, t("Language")),
            None,
            self.with_revert(
                picker,
                "language",
                self.language != Language::Auto,
                |this, cx| this.set_language_pref(Language::Auto, cx),
                cx,
            ),
            look,
        )
        .into_any_element()
    }

    pub(super) fn startup_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![
            self.start_with_system_row(t("Start with system"), look, cx),
            self.close_action_row(look, cx),
        ];
        if cfg!(target_os = "linux") {
            let on = self.custom_titlebar;
            let set = |this: &mut Self, on: bool, cx: &mut Context<Self>| {
                this.custom_titlebar = on;
                cx.emit(SetupEvent::CustomTitlebar(on));
                cx.notify();
            };
            rows.push(
                setting_row(
                    (Lucide::PanelTop, t("Custom title bar (Linux)")),
                    Some(t("Use a custom title bar with built-in recording controls").into()),
                    self.with_revert(
                        switch("custom-titlebar", t("Custom title bar (Linux)"), on).on_click(
                            cx.listener(move |this, on: &bool, _, cx| set(this, *on, cx)),
                        ),
                        "custom-titlebar",
                        !on,
                        move |this, cx| set(this, true, cx),
                        cx,
                    ),
                    look,
                )
                .into_any_element(),
            );
        }
        rows
    }

    /// True when App & Appearance shows the defaults (Reset category is off).
    pub(super) fn app_is_default(&self, look: &Look) -> bool {
        let d = Prefs::default();
        self.look == d.theme
            && look.scale == d.ui_scale
            && self.accent.eq_ignore_ascii_case(&d.accent)
            && self.tint_icons == d.tint_icons
            && self.reduce_motion == d.reduce_motion
            && self.language == d.language
            && self.start_with_system == d.start_with_system
            && self.close_action == d.close_action
            && self.custom_titlebar == d.custom_titlebar
    }
}
