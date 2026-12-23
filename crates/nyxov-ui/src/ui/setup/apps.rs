//! The app lists (allowlist, exclude) and the picker of running apps.

use super::*;

impl Setup {
    /// Set the running apps of the picker (tests).
    pub fn set_running(&mut self, apps: Vec<RunningApp>, cx: &mut Context<Self>) {
        self.running = Running::Ready(apps);
        cx.notify();
    }

    /// Open the Pick Running App dialog for `target`. While it is open, a
    /// task scans `/proc` at once and every `APPS_POLL`.
    pub fn open_picker(&mut self, target: PickTarget, cx: &mut Context<Self>) {
        self.picker = Some(target);
        self.app_error = None;
        self.running = Running::Loading;
        self.start_scan(cx);
        cx.notify();
    }

    pub fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.picker = None;
        self.scan_task = None;
        self.app_error = None;
        self.clear_app_input = true;
        cx.notify();
    }

    pub(super) fn start_scan(&mut self, cx: &mut Context<Self>) {
        if !self.opts.background {
            return;
        }
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(audio) = this.read_with(cx, |this, _| match &this.apps {
                    Apps::Ready(list) => list.clone(),
                    _ => Vec::new(),
                }) else {
                    return;
                };
                let list = cx
                    .background_executor()
                    .spawn(async move { running::scan(&ScanRoots::system(), &audio) })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    let list = Running::Ready(list);
                    if this.running != list {
                        this.running = list;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
                cx.background_executor().timer(APPS_POLL).await;
            }
        }));
    }

    /// The list the open dialog adds to, else the allowlist.
    pub(super) fn pick_list(c: &mut Config, target: PickTarget) -> Option<&mut Vec<String>> {
        match (target, &mut c.capture) {
            (PickTarget::Exclude, _) => Some(&mut c.audio_exclude),
            (PickTarget::Capture, CaptureMode::Allowlist { apps }) => Some(apps),
            _ => None,
        }
    }

    /// Add the name of the "Add by process name" field.
    pub(super) fn add_app(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.inputs.app.clone() else {
            return;
        };
        let name = input.read(cx).value().to_string();
        let target = self.picker.unwrap_or(PickTarget::Capture);
        let Some(list) = Self::pick_list(&mut self.draft, target) else {
            return;
        };
        match setup::add_app(list, &name) {
            Ok(()) => {
                self.app_error = None;
                self.clear_app_input = true;
            }
            Err(e) => self.app_error = Some(e),
        }
        self.save_error = None;
        cx.notify();
    }

    /// Add an app of the dialog list. The list shows it as added.
    pub(super) fn pick_app(&mut self, target: PickTarget, name: &str, cx: &mut Context<Self>) {
        self.app_error = None;
        self.edit(cx, |c| {
            if let Some(list) = Self::pick_list(c, target) {
                let _ = setup::add_app(list, name);
            }
        });
    }

    pub(super) fn remove_app(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.edit(cx, |c| {
            if let CaptureMode::Allowlist { apps } = &mut c.capture
                && ix < apps.len()
            {
                apps.remove(ix);
            }
        });
    }

    /// The one-click Exclude of a Playing now row.
    pub(super) fn pick_exclude_app(&mut self, name: &str, cx: &mut Context<Self>) {
        self.pick_app(PickTarget::Exclude, name, cx);
    }

    pub(super) fn remove_exclude_app(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.edit(cx, |c| {
            if ix < c.audio_exclude.len() {
                c.audio_exclude.remove(ix);
            }
        });
    }

    /// Removable chips of app names and the button that opens the Pick
    /// Running App dialog for `target`.
    pub(super) fn app_chips(
        &self,
        apps: &[String],
        target: PickTarget,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Div {
        let (chip_id, remove_id, button_id) = match target {
            PickTarget::Capture => ("app-chip", "remove-app", "pick-app"),
            PickTarget::Exclude => ("exclude-chip", "remove-exclude-app", "pick-exclude-app"),
        };
        let chips = apps.iter().enumerate().map(|(ix, app)| {
            h_flex()
                .id((chip_id, ix))
                .gap(space::XS)
                .pl(space::SM)
                .h(size::SEGMENT_H)
                .rounded(size::RADIUS)
                .bg(look.c(|p| p.hover))
                .child(
                    div()
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(app.clone()),
                )
                .child(
                    Button::new((remove_id, ix))
                        .ghost()
                        .small()
                        .icon(Icon::new(IconName::Close).text_color(look.accent()))
                        .tooltip(crate::i18n::tf("Remove {0}", &[app]))
                        .on_click(cx.listener(move |this, _, _, cx| match target {
                            PickTarget::Capture => this.remove_app(ix, cx),
                            PickTarget::Exclude => this.remove_exclude_app(ix, cx),
                        })),
                )
                .test_support()
        });
        h_flex().flex_wrap().gap(space::SM).children(chips).child(
            Button::new(button_id)
                .outline()
                .icon(IconName::Plus)
                .label(crate::i18n::t("Pick running app"))
                .tooltip(crate::i18n::t(
                    "Choose from currently running games and apps",
                ))
                .on_click(cx.listener(move |this, _, _, cx| this.open_picker(target, cx))),
        )
    }

    pub(super) fn allowlist_row(
        &self,
        apps: &[String],
        look: &Look,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let body = v_flex()
            .w_full()
            .gap(space::SM)
            .child(self.app_chips(apps, PickTarget::Capture, look, cx))
            .when(apps.is_empty(), |el| {
                el.child(note(
                    crate::i18n::t("No apps yet. Pick a running app, or type its process name from Task Manager or System Monitor."),
                    look,
                ))
            });
        setting_block(
            (Lucide::AppWindow, crate::i18n::t("Apps")),
            Some(crate::i18n::t("Case does not matter; .exe is ignored.").into()),
            body,
            look,
        )
    }

    /// Excluded audio apps: chips, Pick running app and the inline ↺.
    pub(super) fn exclude_apps_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let chips = self.app_chips(&self.draft.audio_exclude, PickTarget::Exclude, look, cx);
        let body = self.with_revert(
            chips.flex_1(),
            "exclude",
            !self.draft.audio_exclude.is_empty(),
            |this, cx| this.edit(cx, |c| c.audio_exclude.clear()),
            cx,
        );
        setting_block(
            (Lucide::VolumeX, crate::i18n::t("Excluded apps")),
            Some(crate::i18n::t("Apps whose audio is never recorded.").into()),
            div().w_full().child(body),
            look,
        )
        .into_any_element()
    }

    /// The Pick Running App dialog (mockup 07): a filter, the running apps
    /// (refreshed every `APPS_POLL`), "Add by process name" and Done.
    /// `Render for Setup` draws it over the wizard and the settings page.
    pub(super) fn pick_app_modal(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let target = self.picker?;
        let filter = self
            .inputs
            .filter
            .as_ref()
            .map(|f| f.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let added: Vec<String> = match (target, &self.draft.capture) {
            (PickTarget::Exclude, _) => self.draft.audio_exclude.clone(),
            (PickTarget::Capture, CaptureMode::Allowlist { apps }) => apps.clone(),
            _ => Vec::new(),
        };
        let (add_label, added_label) = match target {
            PickTarget::Capture => (crate::i18n::t("Add"), crate::i18n::t("Added")),
            PickTarget::Exclude => (crate::i18n::t("Exclude"), crate::i18n::t("Excluded")),
        };
        let list: AnyElement = match &self.running {
            Running::Loading => h_flex()
                .id("running-loading")
                .gap(space::SM)
                .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                .child(note(crate::i18n::t("Looking for running apps"), look))
                .test_support()
                .into_any_element(),
            Running::Ready(list) => {
                let shown: Vec<(usize, &RunningApp)> = list
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| {
                        filter.is_empty()
                            || a.name.to_lowercase().contains(&filter)
                            || a.title.to_lowercase().contains(&filter)
                    })
                    .collect();
                if shown.is_empty() {
                    note(
                        crate::i18n::t("No apps found. Start your game, then look again."),
                        look,
                    )
                    .id("running-empty")
                    .test_support()
                    .into_any_element()
                } else {
                    v_flex()
                        .id("running-list")
                        .max_h(size::PICKER_H)
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(look.c(|p| p.border))
                        .rounded(size::RADIUS)
                        .children(shown.into_iter().map(|(ix, app)| {
                            let is_added = added.iter().any(|a| a.eq_ignore_ascii_case(&app.name));
                            let name = app.name.clone();
                            let button = Button::new(("pick-running", ix)).small();
                            let button = if is_added {
                                button.primary().label(added_label).icon(IconName::Check)
                            } else {
                                button.outline().icon(IconName::Plus).label(add_label)
                            };
                            running_row(app, ix, is_added, look).child(
                                button.disabled(is_added).on_click(cx.listener(
                                    move |this, _, _, cx| this.pick_app(target, &name, cx),
                                )),
                            )
                        }))
                        .test_support()
                        .into_any_element()
                }
            }
        };
        let body = v_flex()
            .w_full()
            .gap(space::MD)
            .child(
                h_flex()
                    .gap(space::MD)
                    .when_some(self.inputs.filter.clone(), |el, input| {
                        el.child(
                            div()
                                .flex_1()
                                .child(Input::new(&input).id("running-filter")),
                        )
                    })
                    .child(note(crate::i18n::t("Refreshing every 2 s"), look)),
            )
            .child(list)
            .child(
                v_flex()
                    .gap(space::XS)
                    .child(note(crate::i18n::t("Add by process name"), look))
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .when_some(self.inputs.app.clone(), |el, input| {
                                el.child(div().flex_1().child(Input::new(&input).id("app-input")))
                            })
                            .child(
                                Button::new("add-app")
                                    .outline()
                                    .label(crate::i18n::t("Add"))
                                    .tooltip(crate::i18n::t("Add the app to the list (Enter)"))
                                    .on_click(cx.listener(|this, _, _, cx| this.add_app(cx))),
                            ),
                    )
                    .when_some(self.app_error, |el, e| {
                        el.child(error_line("app-error", e, look))
                    }),
            );
        let footer = h_flex().child(div().flex_1()).child(
            Button::new("pick-done")
                .track_focus(&dialog_first("pick-app-dialog", cx))
                .primary()
                .label(crate::i18n::t("Done"))
                .on_click(cx.listener(|this, _, _, cx| this.close_picker(cx))),
        );
        Some(modal(
            "pick-app-dialog",
            Some(Icon::empty().path(crate::assets::MONITOR)),
            match target {
                PickTarget::Capture => crate::i18n::t("Pick running app"),
                PickTarget::Exclude => crate::i18n::t("Exclude a running app"),
            },
            size::DIALOG_W,
            body,
            Some(footer),
            cx.listener(|this, _, _, cx| this.close_picker(cx)),
            look,
            cx,
        ))
    }
}

/// Letter badge shown when an app has no icon or while the icon loads.
pub(super) fn letter_icon(title: &str, look: &Look) -> AnyElement {
    div()
        .size(size::TARGET)
        .flex()
        .items_center()
        .justify_center()
        .rounded(size::RADIUS)
        .bg(look.c(|p| p.hover))
        .text_size(text::BODY)
        .text_color(look.c(|p| p.text_muted))
        .child(
            title
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default(),
        )
        .into_any_element()
}

/// One row of the Pick Running App list without its button: letter badge, title and process
/// name, and a Game tag.
pub(super) fn running_row(app: &RunningApp, ix: usize, added: bool, look: &Look) -> Stateful<Div> {
    let icon = letter_icon(&app.title, look);
    h_flex()
        .id(("running-row", ix))
        .py(space::XS)
        .px(space::SM)
        .gap(space::SM)
        .when(ix > 0, |el| {
            el.border_t_1().border_color(look.c(|p| p.border))
        })
        .child(div().flex_shrink_0().child(icon))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(app.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .font_features(crate::fonts::tnum())
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.text_muted))
                        .child(app.name.clone()),
                ),
        )
        .when(app.game, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .px(space::XS)
                    .border_1()
                    .border_color(look.c(|p| p.border))
                    .rounded(size::RADIUS)
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(crate::i18n::t("Game")),
            )
        })
        .when(added, |el| el.bg(look.c(|p| p.selected)))
}
