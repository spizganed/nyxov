//! Export: the Save and Shrink jobs, the Export step panel, the job
//! progress in the stage header and the message (snackbar).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Instant;

use gpui_kit::TestSupportExt;
use gpui_kit::base::spring;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState, NumberInput};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt, AnyElement, App, AppContext, Context, ElementId, Hsla,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Window, div,
};
use revry_core::ipc::{Response, ShrinkEdit};

use super::{Load, Stage, StageEvent, reveal};
use crate::daemon::{self, ShrinkCancel};
use crate::edit::{self, DISCORD_MB, Format, SHRINK_MAX_MB, SHRINK_MIN_MB, SHRINK_PRESETS};
use crate::i18n::{t, tf};
use crate::tokens::{Look, Motion, PROGRESS_DELAY, PROGRESS_TICK, SNACK_HIDE, size, space, text};
use crate::ui::widgets::{Segment, enter, note, segmented};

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
        /// The cut and mix the daemon applies.
        edit: ShrinkEdit,
        /// 0.0 to 1.0, as `f32` bits: the shrink reader writes it, render reads it.
        progress: Arc<AtomicU32>,
        copy_on_done: bool,
        cancel: ShrinkCancel,
    },
    Upload {
        /// The host name, for the status text.
        label: String,
        /// 0.0 to 1.0, as `f32` bits: the upload writes it, render reads it.
        progress: Arc<AtomicU32>,
        cancel: Arc<AtomicBool>,
    },
}

impl Job {
    pub(super) fn cancel(&self) {
        match &self.kind {
            JobKind::Save { cancel, .. } | JobKind::Upload { cancel, .. } => {
                cancel.store(true, Ordering::Relaxed)
            }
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
                self.share_next = Some(output.to_path_buf());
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

    /// Stop the running job. Its result handler shows the message.
    fn cancel_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job {
            job.cancel();
            cx.notify();
        }
    }

    /// Whether the message under the deck is an error. None without one.
    pub fn snack_error(&self) -> Option<bool> {
        self.snack.as_ref().map(|s| s.error)
    }

    /// Send a Shrink job for the open clip to the daemon.
    pub fn start_shrink(&mut self, target_mb: u32, cx: &mut Context<Self>) {
        self.start_shrink_inner(target_mb, false, cx);
    }

    /// The Discord shortcut: shrink the kept parts and the mix to
    /// `DISCORD_MB`, then copy the file.
    pub fn export_for_discord(&mut self, cx: &mut Context<Self>) {
        if self.shrink_block().is_none() {
            self.set_step(super::Step::Export, cx);
            self.start_shrink_inner(DISCORD_MB, true, cx);
        }
    }

    /// The target and the edit of the running Shrink job.
    pub fn running_shrink(&self) -> Option<(u32, &ShrinkEdit)> {
        match &self.job.as_ref()?.kind {
            JobKind::Shrink {
                target_mb, edit, ..
            } => Some((*target_mb, edit)),
            _ => None,
        }
    }

    /// The Shrink edit for the kept parts and the audio mix of the editor.
    pub fn shrink_edit(&self) -> ShrinkEdit {
        let Some(ed) = &self.editor else {
            return ShrinkEdit::default();
        };
        let Some(trim) = ed.trim.as_ref() else {
            return ShrinkEdit::default();
        };
        edit::shrink_edit(
            &edit::export_options(trim, &self.track_mix()),
            self.two_pass,
        )
    }

    /// Each audio stream of the clip with its mix.
    fn track_mix(&self) -> Vec<(usize, edit::TrackMix)> {
        match self.editor.as_ref().map(|e| (&e.facts, &e.mix)) {
            Some((Load::Ready(f), mix)) => f
                .audio
                .iter()
                .map(|t| t.stream)
                .zip(mix.iter().copied())
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn set_two_pass(&mut self, on: bool, cx: &mut Context<Self>) {
        self.two_pass = on;
        cx.notify();
    }

    fn start_shrink_inner(&mut self, target_mb: u32, copy_on_done: bool, cx: &mut Context<Self>) {
        if self.shrink_block().is_some() {
            return;
        }
        let Some(clip) = &self.clip else {
            return;
        };
        let source = clip.path.clone();
        let edit = self.shrink_edit();
        let cancel = ShrinkCancel::default();
        let progress = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        // The call blocks for the whole job on the background executor.
        // Cancel closes its socket, so it returns at once.
        let task = {
            let (socket, input, cancel, progress, edit) = (
                self.socket.clone(),
                source.clone(),
                cancel.clone(),
                Arc::clone(&progress),
                edit.clone(),
            );
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        daemon::shrink(&socket, &input, target_mb, edit, &cancel, &progress)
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
                edit,
                progress,
                copy_on_done,
                cancel,
            },
            _task: task,
        });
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
                self.share_next = Some(path.clone());
                let name = file_name(&path);
                let text = tf("Shrunk to {0} MB: {1}", &[&target_mb, &name]);
                let (mb, source) = (*target_mb, job.source.clone());
                if *copy_on_done {
                    // Say "copied" only once the copy worked.
                    let p = path.clone();
                    cx.spawn(async move |this, cx| {
                        let copied = cx
                            .background_executor()
                            .spawn(async move { crate::files::copy_file_to_clipboard(&p) })
                            .await;
                        let _ = this.update(cx, |this, cx| match copied {
                            Ok(()) => this.show_snack(
                                false,
                                tf("Shrunk to {0} MB & copied: {1}", &[&mb, &name]),
                                cx,
                            ),
                            Err(e) => this.show_snack(
                                true,
                                tf("Shrunk to {0} MB: {1}. Not copied: {2}", &[&mb, &name, &e]),
                                cx,
                            ),
                        });
                    })
                    .detach();
                    cx.emit(StageEvent::Created { path, source });
                    return;
                }
                cx.emit(StageEvent::Created { path, source });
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
            // An older daemon reads another protocol: the error says to
            // restart it.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                (true, tf("Shrink failed: {0}.", &[&e]))
            }
            Err(e) => (
                true,
                tf(
                    "Shrink failed: no answer from the daemon ({0}). Check the daemon status at the bottom of the sidebar, then try again.",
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

    /// The progress of the running job with Cancel, in the stage header.
    pub(super) fn render_actions(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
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
            };
            let busy = strip.child(status).child(
                Button::new("cancel-job")
                    .small()
                    .outline()
                    .label(t("Cancel"))
                    .tooltip(t("Cancel (Esc)"))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_job(cx))),
            );
            return Some(reveal(busy, ("actions-busy", self.job_seq as usize), cx));
        }
        None
    }

    /// The Export step: original quality (stream copy where the cuts
    /// allow) or Shrink to a target size, and the way back to Edit.
    pub(super) fn render_export(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.job.is_some();
        let format = self.editor.as_ref().map(|e| e.format);
        let save_reason = self.save_block().map(edit::SaveBlock::reason);
        let shrink_reason = self.shrink_block();
        let card = |id: &'static str, title: &'static str, about: &'static str| {
            v_flex()
                .id(id)
                .flex_1()
                .min_w_0()
                .gap(space::SM)
                .p(space::MD)
                .bg(look.c(|p| p.canvas))
                .border_1()
                .border_color(look.c(|p| p.border))
                .rounded(size::RADIUS_LG)
                .child(
                    div()
                        .text_size(text::BODY)
                        .text_color(look.c(|p| p.text))
                        .child(title),
                )
                .child(note(about, look))
        };
        let stage = cx.entity();
        let original = card(
            "export-original",
            t("Original quality (Fast)"),
            t("Keeps the video as it is where the cuts allow (stream copy). A cut between keyframes encodes only the video it needs."),
        )
        .child(
            h_flex()
                .gap(space::SM)
                .child(segmented(
                    "format",
                    [Format::Mkv, Format::Mp4]
                        .iter()
                        .map(|f| {
                            Segment::new(f.label(), tf("Save as {0} (Shift+F switches)", &[&f.label()]))
                                .disabled_because(busy.then(|| t("Wait until the current save, shrink or upload ends.")))
                        })
                        .collect(),
                    format.map(|f| f as usize),
                    size::SEGMENT_W,
                    look,
                    move |ix, _, cx| {
                        let f = if ix == 0 { Format::Mkv } else { Format::Mp4 };
                        stage.update(cx, |this, cx| this.set_format(f, cx));
                    },
                ))
                .child(div().flex_1())
                .child(
                    Button::new("save")
                        .small()
                        .primary()
                        .label(t("Export"))
                        .tooltip(match save_reason {
                            Some(reason) => tf("Export (Ctrl+S). {0}", &[&reason]),
                            None => t("Write a new file next to the clip (Ctrl+S)").to_string(),
                        })
                        .disabled(save_reason.is_some())
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                ),
        );
        let presets = SHRINK_PRESETS.map(|mb| {
            Button::new(("shrink-preset", mb as usize))
                .small()
                .outline()
                .label(tf("{0} MB", &[&mb]))
                .tooltip(match shrink_reason {
                    Some(reason) => tf("Shrink to {0} MB. {1}", &[&mb, &reason]),
                    None => tf("Shrink to {0} MB", &[&mb]),
                })
                .disabled(shrink_reason.is_some())
                .on_click(cx.listener(move |this, _, _, cx| this.start_shrink(mb, cx)))
        });
        let shrink = card(
            "export-shrink",
            t("Shrink to target size"),
            t("The daemon makes an H.264 MP4 with one mixed audio track. It plays in Discord, browsers and phones."),
        )
        .child(h_flex().flex_wrap().gap(space::SM).children(presets))
        .child(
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
                )
                .child(
                    Button::new("shrink-custom")
                        .small()
                        .outline()
                        .label(t("Shrink"))
                        .tooltip(shrink_reason.map_or_else(
                            || t("Shrink to the custom size (Enter)").to_string(),
                            |reason| tf("Shrink. {0}", &[&reason]),
                        ))
                        .disabled(shrink_reason.is_some())
                        .on_click(cx.listener(|this, _, _, cx| this.shrink_custom(cx))),
                )
                .child(div().flex_1())
                .child(
                    Switch::new("two-pass")
                        .checked(self.two_pass)
                        .label(t("High efficiency (2-pass)"))
                        .tooltip(t("Slower, sharper at small sizes: 2-pass x264, or the multipass mode of the GPU encoder"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, on: &bool, _, cx| this.set_two_pass(*on, cx))),
                ),
        )
        .when_some(shrink_reason.filter(|_| !busy), |el, reason| el.child(note(reason, look)))
        .when_some(self.shrink_error.clone(), |el, error| {
            el.child(
                div()
                    .id("shrink-error")
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.danger_text))
                    .child(error)
                    .test_support(),
            )
        });
        v_flex()
            .id("export-panel")
            .bg(look.c(|p| p.panel))
            .border_t_1()
            .border_color(look.c(|p| p.border))
            .child(
                h_flex()
                    .items_start()
                    .gap(space::MD)
                    .p(space::LG)
                    .child(original)
                    .child(shrink),
            )
            .child(step_footer(
                Button::new("back-to-edit")
                    .small()
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .label(t("Back to Edit"))
                    .on_click(cx.listener(|this, _, _, cx| this.set_step(super::Step::Edit, cx))),
                look,
            ))
            .test_support()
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

/// The bottom bar of a step panel, with `back` on the left.
pub(super) fn step_footer(back: Button, look: &Look) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id("step-footer")
        .flex_shrink_0()
        .h(size::BAR)
        .px(space::LG)
        .gap(space::SM)
        .border_t_1()
        .border_color(look.c(|p| p.border))
        .child(back)
}

pub(super) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}
