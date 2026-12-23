//! Settings rows for updates and the About card.

use super::*;

impl Setup {
    /// The check result, the release notes and the update buttons.
    pub(super) fn update_status(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let check = |busy: bool, cx: &mut Context<Self>| {
            Button::new("check-update")
                .outline()
                .label(t("Check for updates"))
                .tooltip(t("Ask GitHub for the latest release"))
                .disabled(busy)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::CheckUpdate)))
        };
        let line = |text: String| {
            div()
                .id("update-status")
                .flex_1()
                .min_w_0()
                .font_features(crate::fonts::tnum())
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text))
                .child(text)
                .test_support()
        };
        let version = |state: &str| format!("Nyxov v{} · {state}", update::VERSION);
        let row = || h_flex().w_full().gap(space::MD);
        let busy = |text: String, cx: &mut Context<Self>| {
            row()
                .child(reveal(
                    div().child(Spinner::new().xsmall().color(look.c(|p| p.text_muted))),
                    "update-spin",
                    cx,
                ))
                .child(line(text))
                .child(check(true, cx))
                .into_any_element()
        };
        match &self.update {
            UpdateState::Idle => row()
                .child(line(version(t("Not checked yet."))))
                .child(check(false, cx))
                .into_any_element(),
            UpdateState::Checking => busy(version(t("Checking for updates...")), cx),
            UpdateState::UpToDate => row()
                .child(line(version(t("Up to date"))))
                .child(check(false, cx))
                .into_any_element(),
            UpdateState::Available(release) => {
                let can = self.opts.install.can_self_update();
                let page = release.page.clone();
                v_flex()
                    .w_full()
                    .gap(space::SM)
                    .child(
                        row()
                            .child(line(tf(
                                "Update available — Nyxov {0}.",
                                &[&release.version],
                            )))
                            .when(can, |el| {
                                el.child(
                                    Button::new("install-update")
                                        .primary()
                                        .label(t("Install"))
                                        .tooltip(t("Download, verify and install this version"))
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(SetupEvent::InstallUpdate)
                                        })),
                                )
                            })
                            .when(!page.is_empty(), |el| {
                                el.child(
                                    Button::new("release-page")
                                        .outline()
                                        .label(t("Release page"))
                                        .tooltip(page.clone())
                                        .on_click(
                                            cx.listener(move |_, _, _, cx| cx.open_url(&page)),
                                        ),
                                )
                            })
                            .child(check(false, cx)),
                    )
                    .child(
                        note(update::plain_notes(&release.notes, NOTES_MAX), look)
                            .id("update-notes"),
                    )
                    .children(self.opts.install.how_to_update().map(|how| note(how, look)))
                    .children(
                        self.opts
                            .install
                            .update_command(release)
                            .map(|cmd| command_box("about-copy-command", cmd, look)),
                    )
                    .into_any_element()
            }
            UpdateState::Installing(release) => {
                busy(tf("Installing Nyxov {0}...", &[&release.version]), cx)
            }
            UpdateState::Ready(version) => row()
                .child(line(tf(
                    "Nyxov {0} is ready. Restart to use it.",
                    &[version],
                )))
                .child(
                    Button::new("restart-update")
                        .primary()
                        .label(t("Restart"))
                        .tooltip(t("Close Nyxov and open the new version"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Restart))),
                )
                .into_any_element(),
            UpdateState::Failed(e) => row()
                .child(
                    div()
                        .flex_1()
                        .child(error_line("update-status", e.clone(), look)),
                )
                .child(check(false, cx))
                .into_any_element(),
        }
    }

    /// Auto, Notify, Off (also in the wizard). Auto is off when this install cannot replace
    /// itself.
    pub(in crate::ui::setup) fn update_mode_row(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocked = (!self.opts.install.can_self_update()).then(|| {
            self.opts
                .install
                .how_to_update()
                .unwrap_or(t("This install cannot update itself."))
        });
        let tips = [
            t("Download and install new releases automatically. Restart to apply."),
            t("Check once a day and show a note when a release is out."),
            t("Do not check automatically. You can still use Check for updates."),
        ];
        let entity = cx.entity();
        let control = segmented(
            "update-mode",
            UpdateMode::ALL
                .into_iter()
                .zip(tips)
                .map(|(mode, tip)| {
                    Segment::new(mode.label(), tip)
                        .disabled_because(blocked.filter(|_| mode == UpdateMode::Auto))
                })
                .collect(),
            UpdateMode::ALL.iter().position(|m| *m == self.updates),
            gpui_kit::rems(5.),
            look,
            move |ix, _, cx| {
                let mode = UpdateMode::ALL[ix];
                entity.update(cx, |this, cx| {
                    this.updates = mode;
                    cx.emit(SetupEvent::Updates(mode));
                    cx.notify();
                });
            },
        );
        setting_row(
            (Lucide::RefreshCw, t("Update mode")),
            None,
            control.test_support(),
            look,
        )
        .into_any_element()
    }

    pub(super) fn about_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let link = |id: &'static str, icon: Icon, label: &'static str, url: &'static str| {
            Button::new(id)
                .outline()
                .icon(icon)
                .label(label)
                .tooltip(url)
                .on_click(cx.listener(move |_, _, _, cx| cx.open_url(url)))
        };
        let identity = h_flex()
            .id("about-identity")
            .gap(space::MD)
            .child(crate::ui::app::brand_mark(look).size(size::TARGET))
            .child(
                v_flex()
                    .child(
                        div()
                            .id("about-version")
                            .font_features(crate::fonts::tnum())
                            .text_size(text::BODY)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(look.c(|p| p.text))
                            .child(tf(
                                "Nyxov v{0} — Lightweight native game clip recorder",
                                &[&update::VERSION],
                            ))
                            .test_support(),
                    )
                    .child(note(t("MIT License"), look)),
            );
        vec![
            identity.into_any_element(),
            h_flex()
                .flex_wrap()
                .gap(space::SM)
                .child(link(
                    "about-source",
                    Icon::empty().path(BRAND_GITHUB),
                    t("Source code"),
                    SOURCE,
                ))
                .child(link(
                    "about-releases",
                    Icon::new(Lucide::Download),
                    t("Latest release"),
                    LATEST,
                ))
                .child(link(
                    "about-kofi",
                    Icon::empty().path(BRAND_KOFI),
                    t("Support on Ko-fi"),
                    KOFI,
                ))
                .child(link(
                    "about-site",
                    Icon::new(Lucide::Link),
                    t("Website"),
                    SITE,
                ))
                .child(link(
                    "about-faq",
                    Icon::new(Lucide::CircleQuestionMark),
                    t("FAQ"),
                    FAQ,
                ))
                .into_any_element(),
            note(
                tf("Powered by {0}", &[&"FFmpeg · PipeWire · GPUI · gpui-kit"]),
                look,
            )
            .into_any_element(),
        ]
    }
}
