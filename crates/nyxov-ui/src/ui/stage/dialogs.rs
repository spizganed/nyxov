//! The dialogs of the editor: Save & Share (Original Quality or Shrink to
//! Size, the format, the clipboard copy and the link upload), Replace
//! Original and Delete Clip. Each is a `widgets::modal`; Esc closes it.

use gpui_kit::TestSupportExt;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::NumberInput;
use gpui_kit::component::{Disableable, Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled,
    Task, div, rems,
};
use nyxov_cloud::{Expiry, ShareHost};
use nyxov_encode::{GifOptions, VideoPlan};

use super::jobs::{file_name, target_label};
use super::{Phase, Stage, StageEvent};
use crate::assets::{BRAND_DISCORD, Lucide};
use crate::edit::{self, DISCORD_MB, Format, SHRINK_PRESETS, SaveBlock};
use crate::i18n::{t, tf};
use crate::library::{format_size, format_timecode};
use crate::tokens::{Look, size, space, text};
use crate::ui::widgets::{ClipAction, Segment, dialog_first, modal, note, segmented};

/// The open dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Modal {
    Share,
    Replace,
    Delete,
}

/// The formats of Save & Share, in the order of the pills.
const FORMATS: [Format; 4] = [Format::Mp4, Format::Mkv, Format::WebM, Format::Gif];
/// The sizes of a GIF: its width in pixels and its frame rate.
const GIF_WIDTHS: [u32; 3] = [320, 480, 640];
const GIF_RATES: [u32; 3] = [10, 15, 25];

/// The link hosts of Save & Share, after Off.
fn hosts(expiry: Expiry) -> [ShareHost; 3] {
    [
        ShareHost::Litterbox(expiry),
        ShareHost::Catbox,
        ShareHost::Gofile,
    ]
}

/// What runs on the file of Save & Share once it is ready.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Then {
    pub(super) copy: bool,
    pub(super) host: Option<ShareHost>,
}

/// The choices of Save & Share. They stay for the next clip.
pub(super) struct ShareOpts {
    /// Shrink to Size, else Original Quality.
    pub(super) shrink: bool,
    /// The target in MB; `None` is the custom size field.
    target: Option<u32>,
    pub(super) format: Format,
    pub(super) gif: GifOptions,
    copy: bool,
    /// Index into `hosts`; `None` is Off.
    host: Option<usize>,
    expiry: Expiry,
    /// Stream copy or re-encode for the current cut and format; `None`
    /// while it is read.
    plan: Option<VideoPlan>,
    _plan_task: Option<Task<()>>,
}

impl Default for ShareOpts {
    fn default() -> Self {
        Self {
            shrink: false,
            target: Some(DISCORD_MB),
            format: Format::Mp4,
            gif: GifOptions::default(),
            copy: true,
            host: None,
            expiry: Expiry::Hours24,
            plan: None,
            _plan_task: None,
        }
    }
}

impl ShareOpts {
    fn share_host(&self) -> Option<ShareHost> {
        self.host.map(|ix| hosts(self.expiry)[ix])
    }
}

impl Stage {
    /// Save & Share is open.
    pub fn share_open(&self) -> bool {
        self.modal == Some(Modal::Share)
    }

    pub fn share_expiry(&self) -> Expiry {
        self.share.expiry
    }

    /// The open dialog, by its element id.
    pub fn dialog(&self) -> Option<&'static str> {
        self.modal.map(|m| match m {
            Modal::Share => "share-dialog",
            Modal::Replace => "replace-dialog",
            Modal::Delete => "delete-clip-dialog",
        })
    }

    /// The format of Save & Share (Shift+F cycles it).
    pub fn share_format(&self) -> Format {
        self.share.format
    }

    /// Open Save & Share; `shrink` picks the top switch.
    fn open_share(&mut self, shrink: Option<bool>, cx: &mut Context<Self>) {
        if self.clip.is_none() || matches!(self.phase, Phase::Failed(_)) || self.job.is_some() {
            return;
        }
        if let Some(on) = shrink {
            self.set_shrink(on, cx);
        }
        self.shrink_error = None;
        self.modal = Some(Modal::Share);
        self.refresh_plan(cx);
        cx.notify();
    }

    /// Ctrl+U and the Save & Share button.
    pub fn open_upload(&mut self, cx: &mut Context<Self>) {
        self.open_share(None, cx);
    }

    /// Ctrl+Shift+S: Save & Share on Shrink to Size.
    pub fn open_shrink(&mut self, cx: &mut Context<Self>) {
        self.open_share(Some(true), cx);
    }

    /// The chevron of Save: ask before Replace Original.
    pub(super) fn ask_replace(&mut self, cx: &mut Context<Self>) {
        if self.save_block().is_none() {
            self.modal = Some(Modal::Replace);
            cx.notify();
        }
    }

    /// The Delete tile and the Delete key: ask before the clip goes to the Trash.
    pub fn ask_delete(&mut self, cx: &mut Context<Self>) {
        if self.clip.is_some() {
            self.modal = Some(Modal::Delete);
            cx.notify();
        }
    }

    fn close_modal(&mut self, cx: &mut Context<Self>) {
        self.modal = None;
        cx.notify();
    }

    /// The top switch. Shrink writes MP4 unless another format is picked.
    /// Both halves leave GIF.
    fn set_shrink(&mut self, on: bool, cx: &mut Context<Self>) {
        let gif = self.share.format == Format::Gif;
        if self.share.shrink != on || gif {
            self.share.shrink = on;
            if on || gif {
                self.share.format = Format::Mp4;
            }
            self.refresh_plan(cx);
        }
    }

    pub(super) fn set_format(&mut self, format: Format, cx: &mut Context<Self>) {
        self.share.format = format;
        if format == Format::Gif {
            self.share.shrink = false;
        }
        self.refresh_plan(cx);
        cx.notify();
    }

    /// A link host plays MP4 in the browser and needs no small file:
    /// picking one goes to Original Quality and MP4. A browser shows a GIF
    /// too, so it stays.
    fn set_host(&mut self, host: Option<usize>, cx: &mut Context<Self>) {
        self.share.host = host;
        if host.is_some() {
            // The link goes to the clipboard: a file copy would race it.
            self.share.copy = false;
            if self.share.format != Format::Gif {
                self.share.shrink = false;
                self.share.format = Format::Mp4;
                self.refresh_plan(cx);
            }
        }
        cx.notify();
    }

    /// Read off the UI thread whether Original Quality copies the video.
    fn refresh_plan(&mut self, cx: &mut Context<Self>) {
        self.share.plan = None;
        let (Some(clip), Some(opts), Some(container)) = (
            &self.clip,
            self.export_options(),
            self.share.format.container(),
        ) else {
            self.share._plan_task = None;
            return;
        };
        let input = clip.path.clone();
        self.share._plan_task = Some(cx.spawn(async move |this, cx| {
            let plan = cx
                .background_executor()
                .spawn(async move { nyxov_encode::video_plan(&input, container, &opts).ok() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.share.plan = plan;
                cx.notify();
            });
        }));
    }

    /// The Shrink target: the picked size unless the clip already fits
    /// under it (then the next preset that it does not fit), or the
    /// custom field.
    fn shrink_choice(&self, estimate: Option<u64>) -> Option<u32> {
        let fits = |mb: u32| estimate.is_some_and(|e| edit::fits_under(e, mb));
        match self.share.target {
            Some(mb) if !fits(mb) => Some(mb),
            Some(_) => SHRINK_PRESETS.into_iter().find(|mb| !fits(*mb)),
            None => None,
        }
    }

    /// Why the Export button of the dialog cannot run, or `None`.
    fn share_block(&self) -> Option<gpui_kit::SharedString> {
        let edit = if self.share.shrink {
            self.shrink_block()
        } else {
            self.save_block()
                .filter(|b| *b != SaveBlock::NoChange)
                .map(SaveBlock::reason)
                .or_else(|| self.gif_block())
        };
        edit.map(Into::into).or_else(|| {
            let host = self.share.share_host()?;
            host.block(self.upload_bytes()).map(Into::into)
        })
    }

    /// About how big the shared file gets. 0 when unknown, and for a GIF:
    /// it is far below every limit.
    fn upload_bytes(&self) -> u64 {
        let estimate = self.editor.as_ref().and_then(super::Editor::estimate);
        if self.share.shrink {
            let mb = self.shrink_choice(estimate).unwrap_or(0);
            u64::from(mb) * 1_000_000
        } else if self.share.format == Format::Gif {
            0
        } else {
            estimate.unwrap_or(0)
        }
    }

    /// The cut is too long for the picked GIF.
    fn gif_block(&self) -> Option<&'static str> {
        let ed = self.editor.as_ref()?;
        let length = ed.trim.as_ref()?.length();
        (self.share.format == Format::Gif)
            .then(|| edit::gif_block(length, ed.effects.effective_speed()))
            .flatten()
    }

    /// The Export button of Save & Share: shrink or export when needed,
    /// then copy and upload the result. Without edits in the same format,
    /// the clip itself is shared.
    pub(super) fn run_share(&mut self, cx: &mut Context<Self>) {
        if self.modal != Some(Modal::Share) || self.share_block().is_some() {
            return;
        }
        let then = Then {
            copy: self.share.copy,
            host: self.share.share_host(),
        };
        if self.share.shrink {
            let estimate = self.editor.as_ref().and_then(super::Editor::estimate);
            let mb = match self.shrink_choice(estimate) {
                Some(mb) => mb,
                None => match self.custom_mb(cx) {
                    Ok(mb) => mb,
                    Err(e) => {
                        self.shrink_error = Some(e);
                        cx.notify();
                        return;
                    }
                },
            };
            self.modal = None;
            self.start_shrink_with(mb, then, cx);
        } else if self.has_edits() || self.share.format != self.source_format() {
            self.modal = None;
            self.start_export(self.share.format, false, then, cx);
        } else if let Some(path) = self.clip.as_ref().map(|c| c.path.clone()) {
            self.modal = None;
            self.after(&path, &path, then, cx);
        }
        cx.notify();
    }

    pub(super) fn render_modal(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let close = cx.listener(|this, _, _, cx| this.close_modal(cx));
        Some(match self.modal? {
            Modal::Share => modal(
                "share-dialog",
                Some(Icon::new(Lucide::Save)),
                t("Save & Share"),
                rems(28.),
                self.render_share_body(look, cx),
                Some(self.render_share_footer(look, cx)),
                close,
                look,
                cx,
            ),
            Modal::Replace => self.render_replace(look, cx),
            Modal::Delete => {
                let name = self.clip.as_ref().map(|c| file_name(&c.path));
                let body = warning(
                    tf("{0} moves to the Trash.", &[&name.unwrap_or_default()]),
                    look,
                );
                let footer = h_flex()
                    .child(div().flex_1())
                    .child(
                        Button::new("clip-delete-cancel")
                            .track_focus(&dialog_first("delete-clip-dialog", cx))
                            .outline()
                            .label(t("Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                    )
                    .child(
                        Button::new("clip-delete-confirm")
                            .danger()
                            .label(t("Delete"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_modal(cx);
                                cx.emit(StageEvent::Clip(ClipAction::Delete));
                            })),
                    );
                modal(
                    "delete-clip-dialog",
                    None,
                    t("Delete clip?"),
                    size::DIALOG_W,
                    body,
                    Some(footer),
                    close,
                    look,
                    cx,
                )
            }
        })
    }

    /// Mockup 05: what Replace Original overwrites, and the safe write.
    fn render_replace(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let name = self.clip.as_ref().map(|c| file_name(&c.path));
        let (full, kept) = self.trim().map_or((String::new(), String::new()), |t| {
            (format_timecode(t.duration()), format_timecode(t.length()))
        });
        let body = v_flex()
            .gap(space::MD)
            .child(warning(
                tf(
                    "This will overwrite {0} with your current cuts (keeps {2} of {1}) and audio mix. The original file cannot be recovered.",
                    &[&name.unwrap_or_default(), &full, &kept],
                ),
                look,
            ))
            .child(
                h_flex()
                    .gap(space::SM)
                    .px(space::MD)
                    .py(space::SM)
                    .rounded(size::RADIUS)
                    .border_1()
                    .border_color(look.c(|p| p.border))
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(Icon::new(Lucide::Info).small())
                    .child(t("Writes safely to a temporary file before replacing")),
            );
        let footer = h_flex()
            .child(
                Button::new("replace-cancel")
                    .track_focus(&dialog_first("replace-dialog", cx))
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
            )
            .child(
                Button::new("replace-new")
                    .outline()
                    .label(t("Save as New Instead"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_modal(cx);
                        this.save(cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                Button::new("replace-confirm")
                    .primary()
                    .label(t("Replace Original"))
                    .on_click(cx.listener(|this, _, _, cx| this.replace_original(cx))),
            );
        modal(
            "replace-dialog",
            None,
            t("Replace Original?"),
            size::DIALOG_W,
            body,
            Some(footer),
            cx.listener(|this, _, _, cx| this.close_modal(cx)),
            look,
            cx,
        )
    }

    fn render_share_body(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let opts = &self.share;
        let estimate = self.editor.as_ref().and_then(super::Editor::estimate);
        let gif = opts.format == Format::Gif;
        // The top switch: the picked half takes the accent fill.
        let mode = |id: &'static str, label: &'static str, on: bool| {
            Button::new(id)
                .ghost()
                .small()
                .h_full()
                .label(label)
                .role(gpui_kit::Role::RadioButton)
                .toggled(on)
                .selected(on)
                .map(|b| {
                    if on {
                        b.bg(look.accent()).text_color(look.on_accent())
                    } else {
                        b.text_color(look.c(|p| p.text_muted))
                    }
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_shrink(id == "mode-shrink", cx);
                    cx.notify();
                }))
        };
        let switch = div()
            .grid()
            .grid_cols(2)
            .h(size::SEGMENT_H)
            .p(space::XXS)
            .bg(look.c(|p| p.canvas))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS)
            .child(mode(
                "mode-original",
                t("Original Quality"),
                !opts.shrink && !gif,
            ))
            .child(mode("mode-shrink", t("Shrink to Size"), opts.shrink));
        let stage = cx.entity();
        let format = {
            let stage = stage.clone();
            segmented(
                "format",
                FORMATS
                    .iter()
                    .map(|f| {
                        Segment::new(
                            f.label(),
                            tf("Save as {0} (Shift+F switches)", &[&f.label()]),
                        )
                    })
                    .collect(),
                FORMATS.iter().position(|f| *f == opts.format),
                size::SEGMENT_MID_W,
                look,
                move |ix, _, cx| stage.update(cx, |this, cx| this.set_format(FORMATS[ix], cx)),
            )
            .w_full()
            .grid_cols(FORMATS.len() as u16)
        };
        let upload_bytes = self.upload_bytes();
        let host_pills = {
            let stage = stage.clone();
            let mut pills = vec![Segment::new(t("Off"), t("No link"))];
            pills.extend(hosts(opts.expiry).into_iter().map(|h| {
                Segment::new(
                    h.name(),
                    tf("Upload the clip to {0} and copy the link", &[&h.name()]),
                )
                .disabled_because(h.block(upload_bytes))
            }));
            segmented(
                "share-host",
                pills,
                Some(opts.host.map_or(0, |ix| ix + 1)),
                size::SEGMENT_MID_W,
                look,
                move |ix, _, cx| stage.update(cx, |this, cx| this.set_host(ix.checked_sub(1), cx)),
            )
        };
        let expiry = (opts.host == Some(0)).then(|| {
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
                Expiry::ALL.iter().position(|e| *e == opts.expiry),
                size::SEGMENT_W,
                look,
                move |ix, _, cx| {
                    stage.update(cx, |this, cx| {
                        this.share.expiry = Expiry::ALL[ix];
                        cx.notify();
                    })
                },
            )
            .w_full()
            .grid_cols(Expiry::ALL.len() as u16)
        });
        let mixes_tracks = self.track_mix().len() > 1;
        let mode_body = if opts.shrink {
            self.render_shrink_options(estimate, look, cx)
        } else if gif {
            self.render_gif_options(look, cx)
        } else {
            let (badge, tip) = match opts.plan {
                Some(VideoPlan::Copy) => (
                    t("Direct copy (lossless)"),
                    t("The video is copied as it is: no quality loss."),
                ),
                Some(VideoPlan::Reencode) => (
                    t("Re-encode"),
                    t("This cut or format requires re-encoding."),
                ),
                None => ("…", ""),
            };
            v_flex()
                .gap(space::XS)
                .child(
                    h_flex()
                        .gap(space::SM)
                        .child(
                            div()
                                .id("plan-badge")
                                .px(space::SM)
                                .rounded(size::RADIUS)
                                .border_1()
                                .border_color(look.accent())
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text))
                                .child(badge)
                                .test_support(),
                        )
                        .child(note(tip, look)),
                )
                .when(mixes_tracks, |v| {
                    v.child(note(
                        if opts.format == Format::Mp4 {
                            t("The audio tracks are mixed into one AAC track.")
                        } else {
                            t("The audio tracks are mixed into one Opus track.")
                        },
                        look,
                    ))
                })
                .into_any_element()
        };
        v_flex()
            .id("share-body")
            .gap(space::MD)
            .pt(space::SM)
            .child(switch)
            .child(mode_body)
            .child(
                v_flex()
                    .gap(space::XS)
                    .child(label(t("Format"), look))
                    .child(format),
            )
            .child(
                v_flex()
                    .id("share-section")
                    .gap(space::SM)
                    .child(label(t("Share After Saving"), look))
                    .child(
                        Checkbox::new("share-copy")
                            .checked(opts.copy)
                            .label(t("Copy file to clipboard"))
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.share.copy = *on;
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(text::BODY)
                                    .text_color(look.c(|p| p.text_muted))
                                    .child(t("Upload Link:")),
                            )
                            .child(host_pills),
                    )
                    .children(expiry)
                    .when(opts.host.is_some(), |el| {
                        el.child(note(
                            t("The link is public. Anyone who gets it can watch the clip."),
                            look,
                        ))
                    })
                    .test_support(),
            )
            .into_any_element()
    }

    /// Width and frame rate of a GIF, and why it cannot run.
    fn render_gif_options(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let gif = self.share.gif;
        let pills = |id: &'static str,
                     title: &'static str,
                     values: [u32; 3],
                     unit: &str,
                     value: u32,
                     set: fn(&mut GifOptions, u32)| {
            let stage = cx.entity();
            v_flex().gap(space::XS).child(label(title, look)).child(
                segmented(
                    id,
                    values
                        .iter()
                        .map(|v| Segment::new(format!("{v}{unit}"), title))
                        .collect(),
                    values.iter().position(|v| *v == value),
                    size::SEGMENT_MID_W,
                    look,
                    move |ix, _, cx| {
                        stage.update(cx, |this, cx| {
                            set(&mut this.share.gif, values[ix]);
                            cx.notify();
                        })
                    },
                )
                .w_full(),
            )
        };
        v_flex()
            .id("gif-options")
            .gap(space::MD)
            .child(note(t("No sound. The GIF plays in a loop."), look))
            .child(pills(
                "gif-width",
                t("Width"),
                GIF_WIDTHS,
                " px",
                gif.width,
                |g, v| g.width = v,
            ))
            .child(pills(
                "gif-fps",
                t("Frame rate (FPS)"),
                GIF_RATES,
                "",
                gif.fps,
                |g, v| g.fps = v,
            ))
            .when_some(self.gif_block(), |el, reason| {
                el.child(warning(reason, look).id("gif-block").test_support())
            })
            .test_support()
            .into_any_element()
    }

    /// Target size pills, the quality cards and why Shrink cannot run.
    fn render_shrink_options(
        &self,
        estimate: Option<u64>,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let choice = self.shrink_choice(estimate);
        let pill = |id: gpui_kit::ElementId, label: String, on: bool| {
            Button::new(id)
                .outline()
                .small()
                .flex_1()
                .label(label)
                .selected(on)
                .when(on, |b| {
                    b.border_color(look.accent())
                        .bg(look.accent())
                        .text_color(look.on_accent())
                })
        };
        let presets = SHRINK_PRESETS.map(|mb| {
            let fits = estimate.is_some_and(|e| edit::fits_under(e, mb));
            pill(
                ("shrink-preset", mb as usize).into(),
                target_label(mb),
                choice == Some(mb),
            )
            .tooltip(if fits {
                t("The clip already fits under this size. Original Quality is enough.").to_string()
            } else {
                tf("Shrink to {0} MB", &[&mb])
            })
            .disabled(fits)
            .when(mb == DISCORD_MB, |b| {
                b.icon(Icon::empty().path(BRAND_DISCORD))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.share.target = Some(mb);
                cx.notify();
            }))
        });
        let custom = choice.is_none();
        let card = |id: &'static str, title: &'static str, about: &'static str, on: bool| {
            Button::new(id)
                .outline()
                .h_auto()
                .flex_1()
                .selected(on)
                .when(on, |b| b.border_color(look.accent()))
                .child(
                    v_flex()
                        .items_start()
                        .py(space::XS)
                        .child(
                            div()
                                .text_size(text::BODY)
                                .text_color(look.c(|p| p.text))
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text_muted))
                                .child(about),
                        ),
                )
        };
        v_flex()
            .id("shrink-options")
            .gap(space::MD)
            .child(
                v_flex()
                    .gap(space::XS)
                    .child(label(t("Target Size"), look))
                    .child(
                        h_flex().gap(space::XS).children(presets).child(
                            pill("shrink-custom".into(), t("Custom").to_string(), custom)
                                .tooltip(tf(
                                    "Type a size from {0} to {1} MB.",
                                    &[&edit::SHRINK_MIN_MB, &edit::SHRINK_MAX_MB],
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.share.target = None;
                                    cx.notify();
                                })),
                        ),
                    )
                    .when(custom, |el| {
                        el.child(
                            h_flex()
                                .gap(space::SM)
                                .when_some(self.shrink_input.clone(), |el, input| {
                                    el.child(
                                        NumberInput::new(&input)
                                            .small()
                                            .w(size::NUMBER_W)
                                            .accessibility_label(t("Custom size in MB")),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(text::DETAIL)
                                        .text_color(look.c(|p| p.text_muted))
                                        .child("MB"),
                                ),
                        )
                    })
                    .when_some(self.shrink_error.clone(), |el, error| {
                        el.child(
                            div()
                                .id("shrink-error")
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.danger_text))
                                .child(error)
                                .test_support(),
                        )
                    }),
            )
            .child(
                v_flex()
                    .gap(space::XS)
                    .child(label(t("Quality Preset"), look))
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .child(
                                card(
                                    "preset-fast",
                                    t("Fast (GPU)"),
                                    t("NVENC / VA-API · Instant"),
                                    !self.two_pass,
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.set_two_pass(false, cx)),
                                ),
                            )
                            .child(
                                card(
                                    "preset-hq",
                                    t("High Quality (2-Pass)"),
                                    t("CPU 2-pass · Sharpest"),
                                    self.two_pass,
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.set_two_pass(true, cx)),
                                ),
                            ),
                    ),
            )
            .when_some(
                self.shrink_block().filter(|_| self.job.is_none()),
                |el, reason| el.child(warning(reason, look).id("shrink-block").test_support()),
            )
            .test_support()
            .into_any_element()
    }

    fn render_share_footer(&self, look: &Look, cx: &mut Context<Self>) -> Div {
        let opts = &self.share;
        let estimate = self.editor.as_ref().and_then(super::Editor::estimate);
        let summary = if opts.shrink {
            let codec = if opts.format == Format::WebM {
                "AV1"
            } else {
                "H.264"
            };
            let audio = if opts.format == Format::Mp4 {
                "AAC"
            } else {
                "Opus"
            };
            let target = match self.shrink_choice(estimate) {
                Some(mb) => tf("{0} MB", &[&mb]),
                None => self
                    .custom_mb(cx)
                    .map_or_else(|_| "--".to_string(), |mb| tf("{0} MB", &[&mb])),
            };
            tf(
                "Est. ≤ {0} · {1}",
                &[
                    &target,
                    &format!("{codec} + {audio} {}", opts.format.label()),
                ],
            )
        } else if opts.format == Format::Gif {
            format!("GIF · {} px · {} FPS", opts.gif.width, opts.gif.fps)
        } else {
            let size = estimate.map_or_else(|| "--".to_string(), format_size);
            tf("Est. ≈ {0} · {1}", &[&size, &opts.format.label()])
        };
        let reason = self.share_block();
        let first = dialog_first("share-dialog", cx);
        let sharing = opts.copy || opts.host.is_some();
        h_flex()
            .child(
                div()
                    .id("share-estimate")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_features(crate::fonts::tnum())
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(summary)
                    .test_support(),
            )
            .child(
                Button::new("share-cancel")
                    .when(reason.is_some(), |b| b.track_focus(&first))
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
            )
            .child(
                Button::new("share-run")
                    .when(reason.is_none(), |b| b.track_focus(&first))
                    .disabled(reason.is_some())
                    .primary()
                    .label(if sharing {
                        t("Save & Share")
                    } else {
                        t("Export")
                    })
                    .when_some(reason, |b, reason| b.tooltip(reason))
                    .on_click(cx.listener(|this, _, _, cx| this.run_share(cx))),
            )
    }
}

/// A section title of a dialog.
fn label(text_: &'static str, look: &Look) -> Div {
    div()
        .text_size(text::BODY)
        .font_weight(FontWeight::MEDIUM)
        .text_color(look.c(|p| p.text))
        .child(text_)
}

/// A destructive or blocking note: the accent warning sign and the text.
fn warning(text_: impl Into<gpui_kit::SharedString>, look: &Look) -> Div {
    h_flex()
        .items_start()
        .gap(space::MD)
        .child(
            Icon::new(Lucide::TriangleAlert)
                .w(size::ICON)
                .h(size::ICON)
                .flex_shrink_0()
                .text_color(look.accent()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text))
                .child(text_.into()),
        )
}
