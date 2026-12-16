//! Save and Shrink: the jobs, the action strip at the top right of the
//! stage, the Shrink popover and the message (snackbar) under the deck.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Instant;

use gpui_kit::TestSupportExt;
use gpui_kit::base::spring;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState, NumberInput};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable, IconName, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, Animation, AnimationExt, AnyElement, App, AppContext, Context, ElementId, Hsla,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Window, div,
};
use revry_core::ipc::Response;

use super::{Load, Stage, StageEvent, reveal};
use crate::daemon::{self, ShrinkCancel};
use crate::edit::{self, SHRINK_MAX_MB, SHRINK_MIN_MB, SHRINK_PRESETS};
use crate::i18n::{t, tf};
use crate::library::format_size;
use crate::tokens::{Look, Motion, PROGRESS_DELAY, PROGRESS_TICK, SNACK_HIDE, size, space, text};
use crate::ui::widgets::enter;

/// The running Save or Shrink. Only one runs at a time.
pub(super) struct Job {
    pub(super) source: PathBuf,
    pub(super) since: Instant,
    pub(super) kind: JobKind,
    pub(super) _task: gpui_kit::Task<()>,
}

pub(super) enum JobKind {
    Save {
        /// 0.0 to 1.0, as `f32` bits: the export writes it, render reads it.
        progress: Arc<AtomicU32>,
        cancel: Arc<AtomicBool>,
    },
    Shrink {
        target_mb: u32,
        /// 0.0 to 1.0, as `f32` bits: the shrink reader writes it, render reads it.
        progress: Arc<AtomicU32>,
        copy_on_done: bool,
        cancel: ShrinkCancel,
    },
    Gif {
        cancel: Arc<AtomicBool>,
    },
    Upload {
        /// The provider name, for the status text.
        label: String,
        /// 0.0 to 1.0, as `f32` bits: the upload writes it, render reads it.
        progress: Arc<AtomicU32>,
        cancel: Arc<AtomicBool>,
    },
}

impl Job {
    pub(super) fn cancel(&self) {
        match &self.kind {
            JobKind::Save { cancel, .. }
            | JobKind::Upload { cancel, .. }
            | JobKind::Gif { cancel } => cancel.store(true, Ordering::Relaxed),
            JobKind::Shrink { cancel, .. } => cancel.cancel(),
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A short message under the deck. An error stays until closed.
pub(super) struct Snack {
    id: u64,
    error: bool,
    text: SharedString,
    /// The message fades out before it goes.
    pub(super) leaving: bool,
}

/// How the export ends.
enum SaveMsg {
    Done,
    Cancelled,
    Failed { errno: Option<i32>, detail: String },
}

impl Stage {
    pub(super) fn show_snack(&mut self, error: bool, text: String, cx: &mut Context<Self>) {
        self.snack_id += 1;
        let id = self.snack_id;
        self.snack = Some(Snack {
            id,
            error,
            text: text.into(),
            leaving: false,
        });
        if !error {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SNACK_HIDE).await;
                let _ = this.update(cx, |this, cx| {
                    if this.snack.as_ref().is_some_and(|s| s.id == id) {
                        this.hide_snack(cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Fade the message out (Panel role), then drop it. The timer keeps a
    /// newer message.
    pub(super) fn hide_snack(&mut self, cx: &mut Context<Self>) {
        let Some(snack) = self.snack.as_mut().filter(|s| !s.leaving) else {
            return;
        };
        let motion = Motion::Panel.duration(cx.reduce_motion());
        if motion.is_zero() {
            self.snack = None;
            cx.notify();
            return;
        }
        snack.leaving = true;
        let id = snack.id;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion).await;
            let _ = this.update(cx, |this, cx| {
                if this.snack.as_ref().is_some_and(|s| s.id == id) {
                    this.snack = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Redraw while a job runs, so its progress shows after
    /// `PROGRESS_DELAY` and moves.
    pub(super) fn tick_while_busy(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_TICK).await;
                let busy = this.update(cx, |this, cx| {
                    cx.notify();
                    this.job.is_some()
                });
                if !matches!(busy, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Save the edit as a new file next to the clip.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.save_block().is_some() {
            return;
        }
        let (Some(clip), Some(ed)) = (&self.clip, &self.editor) else {
            return;
        };
        let Some(trim) = ed.trim.as_ref() else {
            return;
        };
        let source = clip.path.clone();
        let tracks: Vec<(usize, edit::TrackMix)> = match &ed.facts {
            Load::Ready(f) => f
                .audio
                .iter()
                .map(|t| t.stream)
                .zip(ed.mix.clone())
                .collect(),
            _ => Vec::new(),
        };
        let opts = edit::export_options(trim, &tracks);
        let output = edit::output_path(&source, ed.format, |p| p.symlink_metadata().is_ok());
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU32::new(0));
        let task = {
            let (input, cancel, progress) = (source.clone(), cancel.clone(), progress.clone());
            cx.spawn(async move |this, cx| {
                let out = output.clone();
                let msg = cx
                    .background_executor()
                    .spawn(async move {
                        let result = revry_encode::export(
                            &input,
                            &out,
                            &opts,
                            &mut |f| progress.store((f as f32).to_bits(), Ordering::Relaxed),
                            &cancel,
                        );
                        match result {
                            Ok(()) => SaveMsg::Done,
                            Err(revry_encode::ExportError::Cancelled) => SaveMsg::Cancelled,
                            Err(e) => SaveMsg::Failed {
                                errno: e.errno(),
                                detail: e.to_string(),
                            },
                        }
                    })
                    .await;
                let _ = this.update(cx, |this, cx| this.on_save(msg, &output, cx));
            })
        };
        self.job_seq += 1;
        self.job = Some(Job {
            source,
            since: Instant::now(),
            kind: JobKind::Save { progress, cancel },
            _task: task,
        });
        Self::tick_while_busy(cx);
        cx.notify();
    }

    fn on_save(&mut self, msg: SaveMsg, output: &Path, cx: &mut Context<Self>) {
        let Some(job) = self.job.take() else {
            return;
        };
        let name = file_name(output);
        match msg {
            SaveMsg::Done => {
                self.show_snack(false, tf("Saved as {0}", &[&name]), cx);
                cx.emit(StageEvent::Created {
                    path: output.to_path_buf(),
                    source: job.source.clone(),
                });
            }
            SaveMsg::Cancelled => {
                self.show_snack(false, t("Save cancelled. No file was written.").into(), cx);
            }
            SaveMsg::Failed { errno, detail } => {
                let dir = output.parent().unwrap_or_else(|| Path::new("."));
                let text = edit::save_error_text(errno, &detail, dir);
                self.show_snack(true, tf("Save failed. {0}", &[&text]), cx);
            }
        }
        cx.notify();
    }

    /// Export the clip (or its trimmed range) as a loopable GIF and copy it.
    pub fn start_gif(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        let Some(clip) = &self.clip else {
            return;
        };
        let source = clip.path.clone();
        let range = self
            .trim()
            .filter(|t| !t.is_full())
            .map(|t| (t.start(), t.end()));
        let input = source.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::files::export_gif(&input, range, &cancel_bg) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(job) = this.job.take() else {
                    return;
                };
                let cancelled =
                    matches!(&job.kind, JobKind::Gif { cancel } if cancel.load(Ordering::Relaxed));
                let (error, text) = match result {
                    Ok((path, copied)) => {
                        let msg = if copied {
                            tf("Exported GIF & copied: {0}", &[&file_name(&path)])
                        } else {
                            tf("Exported GIF: {0}", &[&file_name(&path)])
                        };
                        cx.emit(StageEvent::Created {
                            path,
                            source: job.source.clone(),
                        });
                        (false, msg)
                    }
                    Err(_) if cancelled => (
                        false,
                        t("GIF export cancelled. No file was kept.").to_string(),
                    ),
                    Err(e) => (true, e),
                };
                this.show_snack(error, text, cx);
            });
        });
        self.job_seq += 1;
        self.job = Some(Job {
            source,
            since: Instant::now(),
            kind: JobKind::Gif { cancel },
            _task: task,
        });
        self.shrink_open = false;
        self.shrink_error = None;
        Self::tick_while_busy(cx);
        cx.notify();
    }

    /// Send a Shrink job for the open clip to the daemon.
    pub fn start_shrink(&mut self, target_mb: u32, cx: &mut Context<Self>) {
        self.start_shrink_inner(target_mb, false, cx);
    }

    fn start_shrink_inner(&mut self, target_mb: u32, copy_on_done: bool, cx: &mut Context<Self>) {
        if self.shrink_block().is_some() {
            return;
        }
        let Some(clip) = &self.clip else {
            return;
        };
        let source = clip.path.clone();
        let cancel = ShrinkCancel::default();
        let progress = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        // The call blocks for the whole job on the background executor.
        // Cancel closes its socket, so it returns at once.
        let task = {
            let (socket, input, cancel, progress) = (
                self.socket.clone(),
                source.clone(),
                cancel.clone(),
                Arc::clone(&progress),
            );
            cx.spawn(async move |this, cx| {
                let result =
                    cx.background_executor()
                        .spawn(async move {
                            daemon::shrink(&socket, &input, target_mb, &cancel, &progress)
                        })
                        .await;
                let _ = this.update(cx, |this, cx| this.on_shrink(result, cx));
            })
        };
        self.job_seq += 1;
        self.job = Some(Job {
            source,
            since: Instant::now(),
            kind: JobKind::Shrink {
                target_mb,
                progress,
                copy_on_done,
                cancel,
            },
            _task: task,
        });
        self.shrink_open = false;
        self.shrink_error = None;
        Self::tick_while_busy(cx);
        cx.notify();
    }

    fn on_shrink(&mut self, result: std::io::Result<Response>, cx: &mut Context<Self>) {
        let Some(job) = self.job.take() else {
            return;
        };
        let JobKind::Shrink {
            target_mb,
            copy_on_done,
            cancel,
            ..
        } = &job.kind
        else {
            return;
        };
        let (error, text) = match result {
            Ok(Response::Shrunk(path)) => {
                let text = if *copy_on_done {
                    let p = path.clone();
                    cx.background_executor()
                        .spawn(async move {
                            let _ = crate::files::copy_file_to_clipboard(&p);
                        })
                        .detach();
                    tf(
                        "Shrunk to {0} MB & copied: {1}",
                        &[&target_mb, &file_name(&path)],
                    )
                } else {
                    tf("Shrunk to {0} MB: {1}", &[&target_mb, &file_name(&path)])
                };
                cx.emit(StageEvent::Created {
                    path,
                    source: job.source.clone(),
                });
                (false, text)
            }
            Ok(Response::Error(e)) => (
                true,
                tf("Shrink failed: {0}. The original clip is unchanged.", &[&e]),
            ),
            Ok(other) => (
                true,
                tf(
                    "Shrink failed: the daemon gave an unexpected answer ({0}).",
                    &[&format!("{other:?}")],
                ),
            ),
            Err(_) if cancel.is_cancelled() => {
                (false, t("Shrink cancelled. No file was kept.").to_string())
            }
            Err(e) => (
                true,
                tf(
                    "Shrink failed: no answer from the daemon ({0}). Check the daemon status in the status bar, then try again.",
                    &[&e],
                ),
            ),
        };
        self.show_snack(error, text, cx);
    }

    /// Make the custom size field. It needs a window, so the first render
    /// makes it.
    pub(super) fn ensure_shrink_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shrink_input.is_some() {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .step(1.0)
                .min(f64::from(SHRINK_MIN_MB))
                .max(f64::from(SHRINK_MAX_MB))
                .default_value("8")
        });
        self._input_subs
            .push(cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.shrink_custom(cx);
                }
            }));
        self.shrink_input = Some(input);
    }

    fn shrink_custom(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.shrink_input else {
            return;
        };
        let value = input.read(cx).value();
        match edit::parse_shrink_mb(&value) {
            Ok(mb) => self.start_shrink(mb, cx),
            Err(e) => {
                self.shrink_error = Some(e);
                cx.notify();
            }
        }
    }

    /// The action strip: the size estimate, Save and Shrink, or the
    /// progress of the running job with Cancel.
    pub(super) fn render_actions(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let strip = h_flex().id("action-strip").flex_shrink_0().gap(space::SM);
        if let Some(job) = &self.job
            && job.since.elapsed() >= PROGRESS_DELAY
        {
            let status = match &job.kind {
                JobKind::Save { progress, .. } => {
                    let progress = f32::from_bits(progress.load(Ordering::Relaxed));
                    h_flex()
                        .gap(space::SM)
                        .child(GlideProgress {
                            id: "save-progress",
                            value: progress,
                            color: look.c(|p| p.text),
                        })
                        .child(
                            div()
                                .id("job-status")
                                // Fixed least width so the bar does not jump as
                                // the number grows; a longer word widens it.
                                .min_w(size::PROGRESS_W)
                                .whitespace_nowrap()
                                .font_family(look.mono_font())
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text))
                                .child(tf("Saving {0} %", &[&format!("{:.0}", progress * 100.0)]))
                                .test_support(),
                        )
                }
                JobKind::Upload {
                    label, progress, ..
                } => {
                    let progress = f32::from_bits(progress.load(Ordering::Relaxed));
                    h_flex()
                        .gap(space::SM)
                        .child(GlideProgress {
                            id: "upload-progress",
                            value: progress,
                            color: look.c(|p| p.text),
                        })
                        .child(
                            div()
                                .id("job-status")
                                .font_family(look.mono_font())
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text))
                                .child(format!("{label} {:.0} %", progress * 100.0))
                                .tooltip({
                                    let tip: SharedString =
                                        tf("Uploading to {0}", &[&label]).into();
                                    move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(tip.clone())
                                            .build(window, cx)
                                    }
                                })
                                .test_support(),
                        )
                }
                JobKind::Shrink {
                    target_mb,
                    progress,
                    ..
                } => {
                    let frac = f32::from_bits(progress.load(Ordering::Relaxed)).clamp(0.0, 1.0);
                    let elapsed = job.since.elapsed().as_secs_f32();
                    let label = if frac >= 0.03 {
                        let rem = ((elapsed / frac) - elapsed).max(0.0).round() as u64;
                        let eta = if rem >= 60 {
                            tf("~{0}m {1}s left", &[&(rem / 60), &(rem % 60)])
                        } else {
                            tf("~{0}s left", &[&rem])
                        };
                        tf(
                            "Shrinking to {0} MB · {1}% ({2})",
                            &[&target_mb, &format!("{:.0}", frac * 100.0), &eta],
                        )
                    } else if frac > 0.0 {
                        tf(
                            "Shrinking to {0} MB · {1}%",
                            &[&target_mb, &format!("{:.0}", frac * 100.0)],
                        )
                    } else {
                        tf("Shrinking to {0} MB", &[&target_mb])
                    };
                    let bar_w = 80.0_f32;
                    let fill_w = (bar_w * frac).clamp(0.0, bar_w);
                    h_flex()
                        .items_center()
                        .gap(space::SM)
                        .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                        .child(
                            div()
                                .w(gpui_kit::px(bar_w))
                                .h(gpui_kit::px(6.0))
                                .rounded_full()
                                .overflow_hidden()
                                .bg(look.c(|p| p.border))
                                .child(
                                    div()
                                        .w(gpui_kit::px(fill_w))
                                        .h_full()
                                        .rounded_full()
                                        .bg(look.c(|p| p.signal)),
                                ),
                        )
                        .child(
                            div()
                                .id("job-status")
                                .font_family(look.mono_font())
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text))
                                .child(label)
                                .test_support(),
                        )
                }
                JobKind::Gif { .. } => h_flex()
                    .items_center()
                    .gap(space::SM)
                    .child(Spinner::new().xsmall().color(look.c(|p| p.text_muted)))
                    .child(
                        div()
                            .id("job-status")
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text))
                            .child(t("Exporting GIF..."))
                            .test_support(),
                    ),
            };
            let busy = strip.child(status).child(
                Button::new("cancel-job")
                    .small()
                    .outline()
                    .label(t("Cancel"))
                    .tooltip(t("Cancel (Esc)"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dismiss(cx);
                    })),
            );
            return reveal(busy, ("actions-busy", self.job_seq as usize), cx);
        }
        let estimate = self
            .editor
            .as_ref()
            .filter(|_| self.is_ready())
            .and_then(super::Editor::estimate);
        let save_reason = self.save_block().map(edit::SaveBlock::reason);
        let save_tip: SharedString = match save_reason {
            Some(reason) => tf("Save (Ctrl+S). {0}", &[&reason]).into(),
            None => t("Save a new file next to the clip (Ctrl+S)").into(),
        };
        let idle = strip
            .when_some(estimate, |el, bytes| {
                el.child(
                    div()
                        .id("size-estimate")
                        .font_family(look.mono_font())
                        .text_size(text::DETAIL)
                        .text_color(look.c(|p| p.text_muted))
                        .child(format!("≈ {}", format_size(bytes)))
                        .tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(t(
                                "Estimated size of the saved file",
                            ))
                            .build(window, cx)
                        })
                        .test_support(),
                )
            })
            .child({
                let save_disabled = save_reason.is_some();
                Button::new("save")
                    .small()
                    .primary()
                    .label(t("Save"))
                    .tooltip(save_tip)
                    .disabled(save_disabled)
                    .when(save_disabled, |b| {
                        b.bg(look.c(|p| p.hover))
                            .border_color(look.c(|p| p.border))
                            .text_color(look.c(|p| p.text_muted))
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
            })
            .child(self.render_shrink(look, cx))
            .child(self.render_upload(look, cx));
        reveal(idle, ("actions-idle", self.job_seq as usize), cx)
    }

    fn render_shrink(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("shrink")
            .small()
            .outline()
            .label(t("Shrink"))
            .dropdown_caret(true);
        if let Some(reason) = self.shrink_block() {
            return button
                .tooltip(tf("Shrink (Ctrl+Shift+S). {0}", &[&reason]))
                .disabled(true)
                .into_any_element();
        }
        let stage = cx.entity();
        let entity = stage.clone();
        let look = *look;
        Popover::new("shrink-popover")
            .anchor(Anchor::TopRight)
            .trigger(
                button
                    .tooltip(t("Shrink to a target size (Ctrl+Shift+S)"))
                    .selected(self.shrink_open),
            )
            .open(self.shrink_open)
            .on_open_change(move |open, _, cx| {
                entity.update(cx, |this, cx| {
                    this.shrink_open = *open;
                    if *open {
                        this.upload_open = false;
                        this.shrink_error = None;
                    }
                    cx.notify();
                });
            })
            .content(move |_, _, cx| {
                let this = stage.read(cx);
                let trimmed = this.trim().is_some_and(|t| !t.is_full());
                let error = this.shrink_error.clone();
                let input = this.shrink_input.clone();
                let clip_bytes = this.clip.as_ref().map_or(0, |c| c.bytes);
                let presets = SHRINK_PRESETS.map(|(tier, mb)| {
                    let stage = stage.clone();
                    let tip = if clip_bytes <= u64::from(mb) * 1_000_000 {
                        tf(
                            "Shrink to {0} MB, the {1} upload limit. The clip is smaller already. Shrink still makes an H.264 copy with one audio track, which Discord can play.",
                            &[&mb, &tier],
                        )
                    } else {
                        tf("Shrink to {0} MB, the {1} upload limit", &[&mb, &tier])
                    };
                    Button::new(("shrink-preset", mb as usize))
                        .small()
                        .outline()
                        .label(format!("{tier} {mb} MB"))
                        .tooltip(tip)
                        .on_click(move |_, _, cx| {
                            stage.update(cx, |this, cx| this.start_shrink(mb, cx));
                        })
                });
                let discord_stage = stage.clone();
                let gif_stage = stage.clone();
                let custom_stage = stage.clone();
                v_flex()
                    .id("shrink-content")
                    .w(size::POPOVER_W)
                    .gap(space::SM)
                    .child(
                        div()
                            .text_size(text::BODY)
                            .text_color(look.c(|p| p.text))
                            .child(t("Shrink or export")),
                    )
                    .child(
                        Button::new("shrink-discord-copy")
                            .small()
                            .primary()
                            .icon(IconName::Copy)
                            .label(t("Export for Discord (10 MB + Copy)"))
                            .tooltip(
                                t("Shrink to 10 MB and copy the file to your clipboard for Discord"),
                            )
                            .on_click(move |_, _, cx| {
                                discord_stage
                                    .update(cx, |this, cx| this.start_shrink_inner(10, true, cx));
                            }),
                    )
                    .child(
                        Button::new("export-gif")
                            .small()
                            .outline()
                            .label(t("Export GIF (15 fps + Copy)"))
                            .tooltip(
                                t("Export the clip (or trimmed range) as a loopable GIF and copy it"),
                            )
                            .on_click(move |_, _, cx| {
                                gif_stage.update(cx, |this, cx| this.start_gif(cx));
                            }),
                    )
                    .child(
                        div()
                            .text_size(text::DETAIL)
                            .text_color(look.c(|p| p.text_muted))
                            .child(
                                t("The daemon makes a smaller MP4 next to the clip. The clip stays as it is."),
                            ),
                    )
                    .when(trimmed, |el| {
                        el.child(
                            div()
                                .id("shrink-trim-note")
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.text_muted))
                                .child(
                                    t("Shrink uses the whole clip, not the In and Out range. Save the trim first, then shrink the new clip."),
                                ),
                        )
                    })
                    .child(h_flex().gap(space::SM).children(presets))
                    .child(
                        h_flex()
                            .gap(space::SM)
                            .when_some(input, |el, input| {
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
                            )
                            .child(
                                Button::new("shrink-custom")
                                    .small()
                                    .outline()
                                    .label(t("Shrink"))
                                    .tooltip(t("Shrink to the custom size (Enter)"))
                                    .on_click(move |_, _, cx| {
                                        custom_stage.update(cx, |this, cx| this.shrink_custom(cx));
                                    }),
                            ),
                    )
                    .when_some(error, |el, error| {
                        el.child(
                            div()
                                .id("shrink-error")
                                .text_size(text::DETAIL)
                                .text_color(look.c(|p| p.danger_text))
                                .child(error)
                                .test_support(),
                        )
                    })
                    .test_support()
            })
            .into_any_element()
    }

    /// The message at the bottom of the stage.
    pub(super) fn render_snack(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let snack = self.snack.as_ref()?;
        let color = if snack.error {
            look.c(|p| p.danger_text)
        } else {
            look.c(|p| p.text)
        };
        let reduce = cx.reduce_motion();
        let card = h_flex()
            .id("snack")
            .max_w(size::SNACK_W)
            .gap(space::MD)
            .px(space::MD)
            .py(space::SM)
            .bg(look.c(|p| p.panel))
            .border_1()
            .border_color(look.c(|p| p.border))
            .rounded(size::RADIUS_LG)
            .when(snack.error, |el| {
                el.child(
                    gpui_kit::component::Icon::new(IconName::TriangleAlert)
                        .small()
                        .text_color(color),
                )
            })
            .child(
                div()
                    .id("snack-text")
                    .flex_1()
                    .min_w_0()
                    .text_size(text::BODY)
                    .text_color(color)
                    .child(snack.text.clone())
                    .test_support(),
            )
            .child(
                Button::new("snack-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t("Close (Esc)"))
                    .on_click(cx.listener(|this, _, _, cx| this.hide_snack(cx))),
            )
            .test_support();
        // A leaving message fades out and drops by the enter shift.
        let card = if snack.leaving {
            card.with_animation(
                ("snack-out", snack.id as usize),
                Animation::new(Motion::Panel.duration(reduce)).with_easing(Motion::ease),
                |el, t| el.opacity(1.0 - t).relative().top(size::ENTER_SHIFT * t),
            )
            .into_any_element()
        } else {
            enter(card, ("snack", snack.id as usize), reduce)
        };
        // `enter` makes its element relative, so the overlay is the parent.
        Some(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .p(space::LG)
                .child(card)
                .into_any_element(),
        )
    }
}

/// A job progress bar. Its value glides to the polled one with the Press
/// spring, which does not overshoot.
#[derive(IntoElement)]
struct GlideProgress {
    id: &'static str,
    /// 0.0 to 1.0.
    value: f32,
    color: Hsla,
}

impl RenderOnce for GlideProgress {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let value = spring(
            ElementId::from((self.id, 1usize)),
            self.value,
            Motion::press_spring(),
            window,
            cx,
        );
        Progress::new(self.id)
            .w(size::PROGRESS_W)
            .value(value * 100.0)
            .color(self.color)
    }
}

pub(super) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}
