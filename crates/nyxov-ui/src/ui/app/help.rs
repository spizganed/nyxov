//! The Shortcuts & Help dialog and the crash note.

use super::*;

impl NyxovApp {
    /// The Shortcuts & Help dialog: the keys of the app and the global
    /// hotkeys of the daemon (`config.toml`).
    pub(super) fn render_help(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.help_open {
            return None;
        }
        let row = |keys: &str, label: &str| {
            let caps = keys.split(' ').map(|key| match key {
                "+" | "/" => div()
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(key.to_string())
                    .into_any_element(),
                _ => super::widgets::keycap(key.to_string(), look).into_any_element(),
            });
            // Long keys widen their column and long labels wrap: nothing
            // spills out of the dialog.
            h_flex()
                .gap(space::MD)
                .child(
                    h_flex()
                        // Fits three keycaps (Ctrl + Shift + S), so every
                        // label in a column starts at the same x.
                        .min_w(size::HELP_KEYS_W)
                        .flex_shrink_0()
                        .gap(space::XXS)
                        .children(caps),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(label.to_string()),
                )
        };
        let heading = |title: &str| {
            div()
                .pb(space::XXS)
                .text_size(text::BODY)
                .font_weight(FontWeight::MEDIUM)
                .text_color(look.c(|p| p.text))
                .child(title.to_string())
        };
        let column = |title: &str, rows: &[(&str, &str)]| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(space::XS)
                .child(heading(title))
                .children(rows.iter().map(|&(keys, label)| row(keys, label)))
        };
        // In-app keys: `bind_keys` in `ui/mod.rs`. Rebindable ones show
        // the key the user set.
        let key = |id: &str| {
            SHORTCUTS
                .iter()
                .find(|s| s.id == id)
                .map_or_else(String::new, |s| {
                    crate::setup::shortcut_label(s.key_in(&self.prefs.shortcuts))
                        .replace('+', " + ")
                })
        };
        let pair = |a: &str, b: &str| format!("{} / {}", key(a), key(b));
        let (undo, redo) = (key("undo"), key("redo"));
        let (play, seek, in_out, split) = (
            key("play"),
            pair("seek-back", "seek-forward"),
            pair("set-in", "set-out"),
            key("split"),
        );
        let marker = pair("prev-marker", "next-marker");
        let (save, share, format) = (key("save"), key("share"), key("format"));
        let playback = column(
            t("Playback & Trim"),
            &[
                (&play, t("Play / Pause")),
                (&seek, t("Seek 5 s")),
                (&in_out, t("Set In / Out")),
                (&split, t("Split")),
                ("X", t("Remove part")),
                (", / .", t("Previous / next frame")),
                (&marker, t("Previous / next marker")),
                ("Home / End", t("Jump to start / end")),
                (&undo, t("Undo")),
                (&redo, t("Redo")),
                ("P", t("Save frame as PNG")),
                ("F", t("Full screen")),
                ("M", t("Mute")),
                ("Alt + 1..9", t("Mute track")),
                ("[ / ]", t("Previous / next clip")),
            ],
        );
        let hk = &self.opts.config.hotkey;
        let global: Vec<(String, &str)> = [
            (&hk.save_clip, t("Save replay")),
            (&hk.save_last, t("Save short clip")),
            (&hk.toggle_buffer, t("Pause buffer")),
            (&hk.toggle_recording, t("Full recording")),
            (&hk.marker, t("Set a marker")),
        ]
        .into_iter()
        .filter(|(key, _)| !key.trim().is_empty())
        .map(|(key, label)| (key.split('+').collect::<Vec<_>>().join(" + "), label))
        .collect();
        let global: Vec<(&str, &str)> = global.iter().map(|(k, l)| (k.as_str(), *l)).collect();
        let clips = column(
            t("Clips & Global"),
            &[
                (&save, t("Save clip")),
                (&share, t("Save & Share")),
                ("Ctrl + Shift + S", t("Shrink to Size")),
                (&format, t("Toggle format")),
                ("F2", t("Rename")),
                ("Del", t("Delete")),
                ("Ctrl + F", t("Search clips")),
                ("Ctrl + ,", t("Settings")),
                ("Ctrl + = / - / 0", t("Interface size")),
                ("Esc", t("Cancel or close")),
            ],
        );
        let library = column(
            t("Library"),
            &[
                ("Ctrl + C", t("Copy clip")),
                ("B", t("Favorite")),
                ("Shift + Arrows", t("Extend selection")),
                ("Home / End", t("First / last clip")),
                ("PgUp / PgDn", t("Page up / down")),
            ],
        )
        .when(!global.is_empty(), |el| {
            el.child(div().pt(space::SM).child(heading(t("Global Shortcuts"))))
                .children(global.iter().map(|&(keys, label)| row(keys, label)))
        });
        let body = h_flex()
            .items_start()
            .gap(space::XL)
            .child(playback)
            .child(clips)
            .child(library);
        let footer = h_flex()
            .justify_between()
            .child(
                Button::new("help-rebind")
                    .outline()
                    .label(t("Rebind in Settings"))
                    .icon(Icon::new(Lucide::ArrowRight))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.help_open = false;
                        this.open_settings(Category::Clips, window, cx);
                    })),
            )
            .child(
                h_flex()
                    .gap(space::SM)
                    .child(
                        Button::new("help-site")
                            .outline()
                            .icon(Icon::new(Lucide::Link))
                            .label(t("Website"))
                            .tooltip(crate::ui::SITE)
                            .on_click(cx.listener(|_, _, _, cx| cx.open_url(crate::ui::SITE))),
                    )
                    .child(
                        Button::new("help-faq")
                            .outline()
                            .icon(Icon::new(Lucide::CircleQuestionMark))
                            .label(t("FAQ"))
                            .tooltip(crate::ui::FAQ)
                            .on_click(cx.listener(|_, _, _, cx| cx.open_url(crate::ui::FAQ))),
                    )
                    .child(
                        Button::new("help-done")
                            .track_focus(&dialog_first("help-dialog", cx))
                            .outline()
                            .label(t("Close"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.help_open = false;
                                cx.notify();
                            })),
                    ),
            );
        Some(modal(
            "help-dialog",
            Some(Icon::new(Lucide::CircleQuestionMark)),
            t("Shortcuts & Help"),
            size::HELP_W,
            body,
            Some(footer),
            cx.listener(|this, _, _, cx| {
                this.help_open = false;
                cx.notify();
            }),
            look,
            cx,
        ))
    }

    pub fn set_crash(
        &mut self,
        report: Option<nyxov_core::crash::CrashReport>,
        cx: &mut Context<Self>,
    ) {
        self.crash = report;
        cx.notify();
    }

    /// A note above the update banner after an unexpected exit.
    pub(super) fn render_crash(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let report = self.crash.as_ref()?;
        let text = report.text();
        let column = v_flex()
            .id("crash-banner")
            .flex_shrink_0()
            .gap(space::XS)
            .px(space::MD)
            .py(space::SM)
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .test_support()
            .child(
                div()
                    .text_size(text::BODY)
                    .text_color(look.c(|p| p.text))
                    .child(t("Nyxov closed unexpectedly last time.")),
            )
            .child(
                h_flex()
                    .gap(space::SM)
                    .child(
                        Button::new("crash-copy")
                            .outline()
                            .label(t("Copy report"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            })),
                    )
                    .child(
                        Button::new("crash-logs")
                            .ghost()
                            .label(t("Open logs folder"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                let dir = nyxov_core::config::state_dir();
                                let task = cx
                                    .background_executor()
                                    .spawn(async move { files::open_folder(&dir) });
                                cx.spawn(async move |this, cx| {
                                    if let Err(e) = task.await {
                                        let _ = this.update(cx, |this, cx| {
                                            this.show_toast(true, e, None, cx)
                                        });
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(
                        Button::new("crash-dismiss")
                            .ghost()
                            .label(t("Dismiss"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                nyxov_core::crash::dismiss_last_crash();
                                this.set_crash(None, cx);
                            })),
                    ),
            );
        Some(enter(column, "crash-banner-in", cx.reduce_motion()))
    }
}
