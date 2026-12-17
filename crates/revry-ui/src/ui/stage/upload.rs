//! The Share step: the file facts, Copy, Upload for a link (popover and
//! upload job), Show in folder and Back to Library. A link pick uploads the
//! open clip, with progress and Cancel in the header; the link goes to the
//! clipboard.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Instant;

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable, Icon, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, ClipboardItem, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Styled, div,
};

use super::jobs::{Job, JobKind};
use super::{Phase, Stage, StageEvent};
use crate::assets::Lucide;
use crate::i18n::{t, tf};
use crate::library::{format_size, format_timecode};
use crate::tokens::{Look, size, space, text};
use crate::ui::widgets::ClipAction;
use crate::ui::widgets::{Segment, note, segmented};
use revry_cloud::{CloudError, Expiry, ShareHost};

impl Stage {
    pub fn upload_open(&self) -> bool {
        self.upload_open
    }

    /// Why Upload cannot run now, or `None`.
    pub fn upload_block(&self) -> Option<&'static str> {
        if self.phase != Phase::Ready {
            Some(t("The clip is still opening."))
        } else if self.job.is_some() {
            Some(t("Wait until the current save, shrink or upload ends."))
        } else {
            None
        }
    }

    pub fn share_expiry(&self) -> Expiry {
        self.share_expiry
    }

    /// Ctrl+U: the Share step with the link popover open.
    pub fn open_upload(&mut self, cx: &mut Context<Self>) {
        if self.upload_block().is_none() {
            self.set_step(super::Step::Share, cx);
            self.set_upload_open(true, cx);
        }
    }

    fn set_upload_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.upload_open = open;
        cx.notify();
    }

    /// The Share step: what the file is and where it can go.
    pub(super) fn render_share(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(clip) = &self.clip else {
            return div().into_any_element();
        };
        let facts = format!(
            "{} · {}",
            format_size(clip.bytes),
            format_timecode(self.duration())
        );
        let action = |id: &'static str, icon: Icon, label: &'static str| {
            Button::new(id).small().outline().icon(icon).label(label)
        };
        v_flex()
            .id("share-panel")
            .bg(look.c(|p| p.panel))
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .child(
                v_flex()
                    .gap(space::MD)
                    .p(space::LG)
                    .child(
                        h_flex()
                            .gap(space::MD)
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(text::TITLE)
                                    .text_color(look.c(|p| p.text))
                                    .child(super::jobs::file_name(&clip.path)),
                            )
                            .child(
                                div()
                                    .id("share-facts")
                                    .flex_shrink_0()
                                    .font_family(look.mono_font())
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text_muted))
                                    .child(facts)
                                    .test_support(),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap(space::SM)
                            .child(
                                action("share-copy", IconName::Copy.into(), t("Copy clip"))
                                    .tooltip(t("Copy clip to clipboard"))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(StageEvent::Clip(ClipAction::CopyFile))
                                    })),
                            )
                            .child(self.render_upload(look, cx))
                            .child(
                                action(
                                    "share-show",
                                    IconName::FolderOpen.into(),
                                    t("Show in folder"),
                                )
                                .tooltip(t("Show in file manager"))
                                .on_click(cx.listener(
                                    |_, _, _, cx| {
                                        cx.emit(StageEvent::Clip(ClipAction::ShowInFileManager))
                                    },
                                )),
                            ),
                    ),
            )
            .child(
                super::jobs::step_footer(
                    Button::new("back-to-export")
                        .small()
                        .ghost()
                        .icon(IconName::ArrowLeft)
                        .label(t("Back to Export"))
                        .on_click(
                            cx.listener(|this, _, _, cx| this.set_step(super::Step::Export, cx)),
                        ),
                    look,
                )
                .child(div().flex_1())
                .child(
                    Button::new("share-library")
                        .small()
                        .primary()
                        .label(t("Back to Library"))
                        .tooltip(t("Back to the library (Esc)"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(StageEvent::Back))),
                ),
            )
            .test_support()
            .into_any_element()
    }

    /// Upload the open clip to a link host. The link goes to the clipboard.
    pub fn start_share(&mut self, host: ShareHost, cx: &mut Context<Self>) {
        if self.upload_block().is_some() {
            return;
        }
        let Some(clip) = &self.clip else {
            return;
        };
        let source = clip.path.clone();
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let task = {
            let (hosts, input) = (self.share_hosts.clone(), source.clone());
            let (progress, cancel) = (progress.clone(), cancel.clone());
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        revry_cloud::share(
                            &hosts,
                            host,
                            &input,
                            &mut |p| {
                                let f = p.percent() as f32 / 100.0;
                                progress.store(f.to_bits(), Ordering::Relaxed);
                            },
                            &cancel,
                        )
                    })
                    .await;
                let _ = this.update(cx, |this, cx| this.on_share(result, host, cx));
            })
        };
        self.job_seq += 1;
        self.job = Some(Job {
            source,
            since: Instant::now(),
            kind: JobKind::Upload {
                label: host.name().into(),
                progress,
                cancel,
            },
            _task: task,
        });
        self.upload_open = false;
        Self::tick_while_busy(cx);
        cx.notify();
    }

    fn on_share(
        &mut self,
        result: Result<String, CloudError>,
        host: ShareHost,
        cx: &mut Context<Self>,
    ) {
        if self.job.take().is_none() {
            return;
        }
        match result {
            Ok(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                self.show_snack(false, tf("Link copied: {0}", &[&url]), cx);
            }
            Err(CloudError::Cancelled) => {
                self.show_snack(false, t("Upload cancelled. No link was made.").into(), cx)
            }
            Err(e) => self.show_snack(
                true,
                tf(
                    "Link upload to {0} failed. {1}",
                    &[&host.name(), &error_text(&e)],
                ),
                cx,
            ),
        }
    }

    pub(super) fn render_upload(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("upload")
            .small()
            .outline()
            .icon(Icon::new(Lucide::Link))
            .label(t("Upload for link"))
            .dropdown_caret(true);
        if let Some(reason) = self.upload_block() {
            return button
                .tooltip(tf("Upload (Ctrl+U). {0}", &[&reason]))
                .disabled(true)
                .into_any_element();
        }
        let stage = cx.entity();
        let entity = stage.clone();
        let look = *look;
        Popover::new("upload-popover")
            .anchor(Anchor::BottomLeft)
            .trigger(
                button
                    .tooltip(tf("Upload (Ctrl+U). {0}", &[&t("Share a link")]))
                    .selected(self.upload_open),
            )
            .open(self.upload_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| this.set_upload_open(*open, cx));
            })
            .content(move |_, _, cx| {
                let this = stage.read(cx);
                let clip_bytes = this.clip.as_ref().map_or(0, |c| c.bytes);
                let trimmed = this.trim().is_some_and(|t| !t.is_full());
                let share = share_section(&stage, this.share_expiry, clip_bytes, &look);
                v_flex()
                    .id("upload-content")
                    .w(size::POPOVER_W)
                    .gap(space::SM)
                    .child(share)
                    .when(trimmed, |el| {
                        el.child(note(
                            t("Upload sends the whole file, not the kept parts. Export first; the new file opens here."),
                            &look,
                        ))
                    })
                    .test_support()
            })
            .into_any_element()
    }
}

/// The text for a link upload error: what failed and what to do.
fn error_text(e: &CloudError) -> String {
    match e {
        CloudError::Share(m) => {
            let m = m.trim_end_matches('.');
            if e.is_network() {
                tf(
                    "{0}. Check the network, then try again or pick the other host.",
                    &[&m],
                )
            } else {
                tf("{0}. Try again or pick the other host.", &[&m])
            }
        }
        other => tf("{0}. Try again.", &[other]),
    }
}

/// "Share a link": one row for each host, then the privacy note.
fn share_section(
    stage: &Entity<Stage>,
    expiry: Expiry,
    clip_bytes: u64,
    look: &Look,
) -> AnyElement {
    let lit = ShareHost::Litterbox(expiry);
    let host_row = |id: &'static str, host: ShareHost, detail: String| {
        let block = host.block(clip_bytes);
        let stage = stage.clone();
        h_flex()
            .gap(space::SM)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(text::BODY)
                            .text_color(look.c(|p| p.text))
                            .child(host.name()),
                    )
                    .child(note(detail, look)),
            )
            .child(
                Button::new(id)
                    .xsmall()
                    .outline()
                    .label(t("Get link"))
                    .tooltip(block.clone().unwrap_or_else(|| {
                        tf("Upload the clip to {0} and copy the link", &[&host.name()])
                    }))
                    .disabled(block.is_some())
                    .on_click(move |_, _, cx| {
                        stage.update(cx, |this, cx| this.start_share(host, cx));
                    }),
            )
    };
    v_flex()
        .id("share-section")
        .gap(space::SM)
        .child(
            div()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text))
                .child(t("Share a link")),
        )
        .child(host_row(
            "share-litterbox",
            lit,
            tf("Temporary link, gone after {0}.", &[&expiry.label()]),
        ))
        .child({
            let stage = stage.clone();
            segmented(
                "share-time",
                Expiry::ALL
                    .iter()
                    .map(|e| {
                        Segment::new(
                            e.label(),
                            tf("The link stops working after {0}", &[&e.label()]),
                        )
                    })
                    .collect(),
                Expiry::ALL.iter().position(|e| *e == expiry),
                size::SEGMENT_W,
                look,
                move |ix, _, cx| {
                    stage.update(cx, |this, cx| {
                        this.share_expiry = Expiry::ALL[ix];
                        cx.notify();
                    });
                },
            )
        })
        .child(host_row(
            "share-catbox",
            ShareHost::Catbox,
            t("Permanent link, anyone with the link can see it.").into(),
        ))
        .child(note(
            t("The link is public. Anyone who gets it can watch the clip."),
            look,
        ))
        .test_support()
        .into_any_element()
}
