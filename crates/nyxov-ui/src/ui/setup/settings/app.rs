//! Settings rows for clips, shortcuts, look, language and startup.

use super::*;

impl Setup {
    /// A daemon switch of Clips & Storage with its ↺.
    #[allow(clippy::too_many_arguments)]
    fn clip_switch(
        &self,
        id: &'static str,
        title: &'static str,
        desc: Option<&'static str>,
        get: fn(&mut Config) -> &mut bool,
        on: bool,
        default: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let switch = Switch::new(id)
            .checked(on)
            .label(on_off(on))
            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                let on = *on;
                this.edit(cx, |c| *get(c) = on);
            }));
        setting_row(
            title,
            desc.map(Into::into),
            self.with_revert(
                switch,
                id,
                on != default,
                move |this, cx| this.edit(cx, |c| *get(c) = default),
                cx,
            ),
            look,
        )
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
                t("Sort clips into game folders"),
                Some(t("Each clip goes into a subfolder named after the game.")),
                |c| &mut c.organize_by_game,
                self.draft.organize_by_game,
                d.organize_by_game,
                look,
                cx,
            ));
        }
        rows.extend([
            self.clip_switch(
                "notify",
                t("Desktop notification on save"),
                None,
                |c| &mut c.notify,
                self.draft.notify,
                d.notify,
                look,
                cx,
            ),
            self.clip_switch(
                "notify-warnings",
                t("Desktop notification for warnings"),
                Some(t(
                    "When recording stops by itself, a clip fails or the disk is almost full.",
                )),
                |c| &mut c.notify_warnings,
                self.draft.notify_warnings,
                d.notify_warnings,
                look,
                cx,
            ),
        ]);
        rows
    }

    /// The switch for the sounds of the pause key and the record key.
    pub(super) fn key_cue_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        self.clip_switch(
            "key-cue",
            t("Pause and record key sounds"),
            Some(t(
                "A quiet sound when a key pauses, resumes, or starts or stops a recording.",
            )),
            |c| &mut c.key_cue,
            self.draft.key_cue,
            Config::default().key_cue,
            look,
            cx,
        )
    }

    /// The two columns: global daemon keys and the in-app shortcuts.
    pub(super) fn hotkey_columns(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let heading = |label: &'static str| note(label, look).pb(space::XS);
        let mut global = vec![
            self.key_row(HotkeyField::Save, look, cx),
            self.key_row(HotkeyField::ToggleBuffer, look, cx),
            self.key_row(HotkeyField::ToggleRecording, look, cx),
            self.key_row(HotkeyField::SaveLast, look, cx),
            self.save_last_row(look, cx),
        ];
        if !cfg!(windows) {
            global.push(self.evdev_row(look, cx));
        }
        // A fixed key, never changed: the empty reset slot keeps its keycap
        // on the same right edge as the rebindable ones.
        let mute = self.with_revert(keycap("Alt+1..9", look), "mute-track", false, |_, _| {}, cx);
        let shortcuts: Vec<AnyElement> = (0..SHORTCUTS.len())
            .map(|ix| self.shortcut_row(ix, look, cx))
            .chain([setting_row(t("Mute track"), None, mute, look).into_any_element()])
            .collect();
        // Stacked, not side by side: the global rows get the full width (one
        // line each), and the short in-app rows sit in a two-column grid.
        v_flex()
            .id("hotkey-columns")
            .w_full()
            .gap(space::MD)
            .child(heading(t("Global (Daemon)")))
            .children(global)
            .child(div().w_full().h(size::HAIRLINE).bg(look.c(|p| p.border)))
            .child(heading(t("In-App Shortcuts")))
            .child(
                div()
                    .id("app-shortcuts")
                    .w_full()
                    .grid()
                    .grid_cols(2)
                    .gap_x(space::XL)
                    .gap_y(space::MD)
                    .children(shortcuts)
                    .test_support(),
            )
            .into_any_element()
    }

    /// The clip length of the short save key.
    fn save_last_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let default = Config::default().hotkey.save_last_seconds;
        setting_row(
            t("Short clip length"),
            Some(t("For the short save key. A clip can be a little longer.").into()),
            self.with_revert(
                self.num_input(Num::SaveLast, "s", None, look),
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
        setting_row((shortcut.label)(), None, control, look).into_any_element()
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
                Segment::new(t("Quit"), t("Stop the daemon and quit Nyxov completely")),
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
            t("When closing window"),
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
            title,
            Some(t("Record from login, with no window open.").into()),
            self.with_revert(
                Switch::new("start-with-system")
                    .checked(on)
                    .label(on_off(on))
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

    fn accent_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let current = tokens::parse_hex(&self.accent).unwrap_or(tokens::DEFAULT_ACCENT);
        let dots = ACCENTS.iter().enumerate().map(|(ix, hex)| {
            let rgb = tokens::parse_hex(hex).unwrap_or(tokens::DEFAULT_ACCENT);
            let el = div().id(("accent", ix));
            control(el, Role::RadioButton, *hex, rgb == current, look)
                .size(size::PILL_H)
                .rounded_full()
                .cursor_pointer()
                .bg(tokens::color(rgb))
                .border_2()
                .border_color(if rgb == current {
                    look.c(|p| p.text)
                } else {
                    look.c(|p| p.border)
                })
                .on_click(
                    cx.listener(move |this, _, _, cx| this.set_accent(hex.to_string(), true, cx)),
                )
                .test_support()
        });
        let control = h_flex().gap(space::SM).children(dots).child(
            h_flex()
                .gap(space::XS)
                .child(
                    div()
                        .id("accent-preview")
                        .flex_shrink_0()
                        .size(size::ICON)
                        .rounded_full()
                        .bg(tokens::color(current)),
                )
                .when_some(self.inputs.accent.clone(), |el, input| {
                    el.child(
                        div()
                            .w(size::NUMBER_W)
                            .child(Input::new(&input).id("accent-input")),
                    )
                }),
        );
        let default = Prefs::default().accent;
        let changed = current != tokens::DEFAULT_ACCENT;
        setting_row(
            t("Accent Color"),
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
                t("Theme"),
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
                t("Tint app & tray icons with accent"),
                None,
                self.with_revert(
                    Switch::new("tint-icons")
                        .checked(tint)
                        .label(on_off(tint))
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            this.tint_icons = *on;
                            cx.emit(SetupEvent::TintIcons(*on));
                            cx.notify();
                        })),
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
            setting_row(
                t("Interface size"),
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
                v_flex()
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
                    .test_support()
            });
        setting_row(
            t("Language"),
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
                    t("Custom title bar (Linux)"),
                    Some(
                        t("Use client-side window decorations with integrated capture controls")
                            .into(),
                    ),
                    self.with_revert(
                        Switch::new("custom-titlebar")
                            .checked(on)
                            .label(on_off(on))
                            .on_click(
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
            && self.language == d.language
            && self.start_with_system == d.start_with_system
            && self.close_action == d.close_action
            && self.custom_titlebar == d.custom_titlebar
    }
}
