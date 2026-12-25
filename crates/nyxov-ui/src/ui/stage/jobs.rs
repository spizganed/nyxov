//! The jobs of the editor: Save (a new `Edit of` file), Replace Original,
//! Shrink (in the daemon) and the link upload, one at a time. Save & Share
//! chains them: the edit or shrink first, then the clipboard copy and the
//! upload of the result. Also the job card of the inspector and the
//! message (toast) over the picture.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::ui::button::Button;
use gpui_kit::TestSupportExt;
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{IconName, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Styled, Task, Window, div, relative,
};
use nyxov_cloud::{CloudError, ShareHost};
use nyxov_core::ipc::{Response, ShrinkEdit};
use nyxov_encode::ExportOptions;

use super::dialogs::{How, Then};
use super::{Load, Stage, StageEvent};
use crate::daemon::{self, ShrinkCancel};
use crate::edit::{self, DISCORD_MB, Format, SHRINK_MAX_MB, SHRINK_MIN_MB};
use crate::i18n::{t, tf};
use crate::library::format_size;
use crate::tokens::{Look, Motion, PROGRESS_TICK, SNACK_HIDE, size, space, text};
use crate::ui::widgets::{Glide, Toast};

/// Height of the job progress bar.
const JOB_BAR: gpui_kit::Pixels = gpui_kit::px(6.);
/// How long the copy button shows a check.
pub(super) const COPIED_FOR: Duration = Duration::from_millis(1500);

/// Width of the job card on the other pages.
const LOOSE_W: gpui_kit::Rems = gpui_kit::rems(20.);

/// What the quick share menu of a clip in the library does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickShare {
    /// Shrink to the Discord limit and copy the file.
    Discord,
    /// Upload to this one of `hosts` and copy the link.
    Link(usize),
}

/// The running job. Only one runs at a time. It outlives the editor: the
/// user may leave the clip or open another one.
pub(super) struct Job {
    /// The clip the job was started from.
    pub(super) source: PathBuf,
    since: Instant,
    kind: JobKind,
    /// The status line of the job card.
    title: String,
    /// What runs, for the line under the bar.
    detail: String,
    /// 0.0 to 1.0, as `f32` bits: the worker writes it, render reads it.
    progress: Arc<AtomicU32>,
    _task: Task<()>,
}

enum JobKind {
    Export {
        cancel: Arc<AtomicBool>,
        /// Writes over the source.
        replace: bool,
    },
    Shrink {
        target_mb: u32,
        /// The cut and mix the daemon applies.
        edit: ShrinkEdit,
        cancel: ShrinkCancel,
    },
    Upload {
        cancel: Arc<AtomicBool>,
    },
}

impl Job {
    fn cancel(&self) {
        match &self.kind {
            JobKind::Export { cancel, .. } | JobKind::Upload { cancel } => {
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

/// How an export ends.
enum SaveMsg {
    Done,
    Cancelled,
    Failed { errno: Option<i32>, detail: String },
}

impl Stage {
    /// Show a message over the picture. Without an open clip the app shows
    /// it over the library.
    pub(super) fn show_snack(&mut self, error: bool, text: String, cx: &mut Context<Self>) {
        if self.clip.is_none() {
            cx.emit(StageEvent::Message { error, text });
            return;
        }
        self.snack_id += 1;
        let id = self.snack_id;
        self.snack = Some(Toast::new(id, error, text));
        self.snack_open = None;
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

    /// `Saved "Edit of X"` with an Open action for the new file.
    fn show_saved(&mut self, path: &Path, cx: &mut Context<Self>) {
        let stem = path
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        self.show_snack(false, tf("Saved \"{0}\"", &[&stem]), cx);
        // The library does not list a GIF, so the app cannot open it.
        self.snack_open = path
            .extension()
            .is_none_or(|e| e != Format::Gif.ext())
            .then(|| path.to_path_buf());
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

    /// Redraw while a job runs, so its progress moves.
    fn tick_while_busy(cx: &mut Context<Self>) {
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

    fn start_job(&mut self, job: Job, cx: &mut Context<Self>) {
        self.job = Some(job);
        Self::tick_while_busy(cx);
        cx.notify();
    }

    /// The running job, when it works on the open clip.
    pub(super) fn clip_job(&self) -> Option<&Job> {
        let clip = self.clip.as_ref()?;
        self.job.as_ref().filter(|j| j.source == clip.path)
    }

    /// Replace Original is writing over the open clip.
    pub(super) fn replacing(&self) -> bool {
        self.clip_job()
            .is_some_and(|j| matches!(j.kind, JobKind::Export { replace: true, .. }))
    }

    /// The cut, mix and video effects of the editor, as `export` takes them.
    pub(super) fn export_options(&self) -> Option<ExportOptions> {
        let ed = self.editor.as_ref()?;
        let trim = ed.trim.as_ref()?;
        Some(edit::export_options_with_effects(
            trim,
            &self.track_mix(),
            ed.effects.clone(),
        ))
    }

    /// Each audio stream of the clip with its mix.
    pub(super) fn track_mix(&self) -> Vec<(usize, edit::TrackMix)> {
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

    /// The container of the open clip.
    pub(super) fn source_format(&self) -> Format {
        self.clip
            .as_ref()
            .map_or(Format::Mkv, |c| Format::from_path(&c.path))
    }

    /// Save (Ctrl+S): the edit as `Edit of <stem>` next to the clip, in
    /// the container of the clip.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.save_block().is_none() {
            self.start_export(self.source_format(), false, Then::default(), cx);
        }
    }

    /// Save the frame on screen as a PNG next to the clip. The edits of the
    /// editor are not in it. Does nothing while the last one is being saved.
    pub fn save_frame(&mut self, cx: &mut Context<Self>) {
        if self.saving_frame {
            return;
        }
        let (Some(clip), Some(frame)) = (&self.clip, &self.current) else {
            return;
        };
        let (path, at) = (clip.path.clone(), frame.pts);
        self.saving_frame = true;
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move { crate::media::save_frame(&path, at) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saving_frame = false;
                match saved {
                    Ok(out) => this.show_snack(false, tf("Saved \"{0}\"", &[&file_name(&out)]), cx),
                    Err(e) => this.show_snack(true, tf("Save failed. {0}", &[&e]), cx),
                }
            });
        })
        .detach();
    }

    /// Replace Original (after its confirm): the edit over the clip file.
    pub fn replace_original(&mut self, cx: &mut Context<Self>) {
        self.modal = None;
        if self.save_block().is_none() {
            self.start_export(self.source_format(), true, Then::default(), cx);
        }
    }

    /// Write the edit in `format`: a new file, or over the clip when
    /// `replace`. `then` runs on the result.
    pub(super) fn start_export(
        &mut self,
        format: Format,
        replace: bool,
        then: Then,
        cx: &mut Context<Self>,
    ) {
        if self.job.is_some() {
            return;
        }
        let (Some(clip), Some(opts)) = (&self.clip, self.export_options()) else {
            return;
        };
        self.export_file(clip.path.clone(), opts, format, replace, then, cx);
    }

    /// Write `source` with `opts`, see `start_export`.
    fn export_file(
        &mut self,
        source: PathBuf,
        opts: ExportOptions,
        format: Format,
        replace: bool,
        then: Then,
        cx: &mut Context<Self>,
    ) {
        let output = if replace {
            source.clone()
        } else {
            edit::output_path(&source, format, |p| p.symlink_metadata().is_ok())
        };
        // Windows cannot replace a file the preview player holds open.
        if replace && cfg!(windows) {
            self.release_file(cx);
        }
        let gif = (format == Format::Gif).then_some(self.share.gif);
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU32::new(0));
        let task = {
            let (input, out, cancel, progress) = (
                source.clone(),
                output.clone(),
                cancel.clone(),
                progress.clone(),
            );
            cx.spawn(async move |this, cx| {
                let done = out.clone();
                let msg = cx
                    .background_executor()
                    .spawn(async move {
                        let mut tick =
                            |f: f64| progress.store((f as f32).to_bits(), Ordering::Relaxed);
                        let result = if replace {
                            nyxov_encode::export_replace(&input, &opts, &mut tick, &cancel)
                        } else if let Some(gif) = gif {
                            nyxov_encode::export_gif(&input, &out, &opts, gif, &mut tick, &cancel)
                        } else {
                            nyxov_encode::export(&input, &out, &opts, &mut tick, &cancel)
                        };
                        match result {
                            Ok(()) => SaveMsg::Done,
                            Err(nyxov_encode::ExportError::Cancelled) => SaveMsg::Cancelled,
                            Err(e) => SaveMsg::Failed {
                                errno: e.errno(),
                                detail: e.to_string(),
                            },
                        }
                    })
                    .await;
                let _ = this.update(cx, |this, cx| this.on_export(msg, &done, replace, then, cx));
            })
        };
        let title = if replace {
            t("Replacing original").to_string()
        } else {
            tf("Saving · {0}", &[&file_name(&output)])
        };
        self.start_job(
            Job {
                source,
                since: Instant::now(),
                kind: JobKind::Export { cancel, replace },
                title,
                detail: format.label().to_string(),
                progress,
                _task: task,
            },
            cx,
        );
    }

    fn on_export(
        &mut self,
        msg: SaveMsg,
        output: &Path,
        replace: bool,
        then: Then,
        cx: &mut Context<Self>,
    ) {
        // The user may have opened another clip since.
        let showing = self.clip_job().is_some();
        let Some(job) = self.job.take() else {
            return;
        };
        // The player shows the clip again: the new content after a
        // replace, the old one on Windows where it had to close.
        if replace && showing {
            if matches!(msg, SaveMsg::Done) {
                self.reload(cx);
            } else {
                self.reopen(cx);
            }
        }
        match msg {
            SaveMsg::Done => {
                cx.emit(StageEvent::Created {
                    path: output.to_path_buf(),
                });
                match then.how {
                    // The mix of the edit is in the file now.
                    Some(how) if replace => self.share_file(output, how, false, then, cx),
                    _ if replace => {
                        self.show_snack(false, t("Original replaced").into(), cx);
                    }
                    _ => self.after(&job.source, output, then, cx),
                }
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

    /// Share a clip that needs no editor: shrink or convert it as `how` says,
    /// then copy or upload it. With `defaults` the tracks take the levels of a
    /// newly opened clip, so a track that is always muted stays out.
    pub(super) fn share_file(
        &mut self,
        path: &Path,
        how: How,
        defaults: bool,
        then: Then,
        cx: &mut Context<Self>,
    ) {
        let then = Then { how: None, ..then };
        let source = path.to_path_buf();
        cx.spawn(async move |this, cx| {
            let read = source.clone();
            let facts = cx
                .background_executor()
                .spawn(async move {
                    let bytes = std::fs::metadata(&read).map_or(0, |m| m.len());
                    let plays = crate::media::plays_everywhere(&read);
                    crate::media::clip_facts(&read).map(|f| (f.audio, f.duration, bytes, plays))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let (audio, length, bytes, plays) = match facts {
                    Ok(facts) => facts,
                    Err(e) => return this.show_snack(true, tf("Share failed. {0}", &[&e.0]), cx),
                };
                if this.job.is_some() {
                    let busy = t("Wait until the current save, shrink or upload ends.");
                    return this.show_snack(true, busy.into(), cx);
                }
                let titles: Vec<&str> = audio.iter().map(|t| t.title.as_str()).collect();
                let derived = crate::playback::derived_all_tracks(&titles);
                let tracks: Vec<(usize, edit::TrackMix)> = (audio.iter().zip(derived))
                    .filter(|(_, derived)| defaults && !derived)
                    .map(|(t, _)| (t.stream, this.default_mix(&t.title)))
                    .collect();
                let opts = edit::export_options_with_effects(
                    &edit::Trim::new(Duration::ZERO),
                    &tracks,
                    Default::default(),
                );
                let fits = how.shrink.is_some_and(|mb| edit::fits_under(bytes, mb));
                // Without the recorder a link gets the file as it is.
                let keep = plays || (then.host.is_some() && !this.daemon_running);
                match how.shrink {
                    Some(mb) if !(fits && keep) => {
                        if !this.daemon_running {
                            let why = t("Start the recorder to shrink.");
                            return this.show_snack(true, why.into(), cx);
                        }
                        // There is room enough for the fast encoder.
                        // Save & Share does what the user picked there.
                        let slow = !defaults || edit::tight(length, mb);
                        let two_pass = this.two_pass && !fits && slow;
                        let mut edit = edit::shrink_edit(&opts, two_pass);
                        edit.format = how.format.shrink();
                        let mb = if fits {
                            edit::convert_mb(bytes, mb)
                        } else {
                            mb
                        };
                        this.shrink_file(source, mb, edit, then, cx);
                    }
                    _ if !opts.audio.is_empty() || how.format != Format::from_path(&source) => {
                        this.export_file(source, opts, how.format, false, then, cx);
                    }
                    _ => this.after(&source, &source, then, cx),
                }
            });
        })
        .detach();
    }

    /// The menu of a clip in the library: share it without the editor.
    pub fn quick_share(&mut self, path: &Path, what: QuickShare, cx: &mut Context<Self>) {
        let (copy, host) = match what {
            QuickShare::Discord => (true, None),
            QuickShare::Link(ix) => {
                let hosts = self.share.links.hosts(self.share_expiry());
                (false, hosts.get(ix).copied())
            }
        };
        if host.is_some_and(|h| self.share.links.needs_account(h)) {
            return cx.emit(StageEvent::ConnectStreamable);
        }
        let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
        if let Some(why) = host.and_then(|h| h.block(bytes)) {
            return self.show_snack(true, why, cx);
        }
        let shrink = host.map_or(DISCORD_MB, |h| {
            u32::try_from(h.limit() / 1_000_000).map_or(SHRINK_MAX_MB, |mb| mb.min(SHRINK_MAX_MB))
        });
        let how = How {
            // A link takes a clip that is too big to convert as it is.
            shrink: (host.is_none() || edit::fits_under(bytes, shrink)).then_some(shrink),
            format: Format::Mp4,
        };
        let then = Then {
            copy,
            host,
            how: None,
        };
        self.share_file(path, how, true, then, cx);
    }

    /// The card of a job whose clip is not open, for the other pages.
    pub fn render_loose_job(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.clip_job().is_some() {
            return None;
        }
        let job = self.job.as_ref()?;
        Some(
            div()
                .w(LOOSE_W)
                .p(space::MD)
                .rounded(size::RADIUS_LG)
                .border_1()
                .border_color(look.c(|p| p.border))
                .bg(look.c(|p| p.panel))
                .child(self.render_job(job, look, cx))
                .into_any_element(),
        )
    }

    /// Open the clip again from its file, with a new editor.
    fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(clip) = self.clip.clone() {
            self.load(clip, cx);
        }
    }

    /// The file of Save & Share for the clip `source` is ready: copy it, then
    /// upload it. Without either, say where it went.
    pub(super) fn after(&mut self, source: &Path, path: &Path, then: Then, cx: &mut Context<Self>) {
        if then.copy {
            let p = path.to_path_buf();
            let quiet = then.host.is_some();
            cx.spawn(async move |this, cx| {
                let copied = cx
                    .background_executor()
                    .spawn(async move { crate::files::copy_files_to_clipboard(&[p]) })
                    .await;
                // With an upload the link message follows; only an error
                // shows here.
                let _ = this.update(cx, |this, cx| match copied {
                    Ok(()) if !quiet => {
                        this.show_snack(false, t("Copied clip to clipboard").into(), cx)
                    }
                    Ok(()) => {}
                    Err(e) => this.show_snack(true, e, cx),
                });
            })
            .detach();
        }
        match then.host {
            Some(host) => self.start_upload(source, path, host, cx),
            None if !then.copy => self.show_saved(path, cx),
            None => {}
        }
    }

    /// Stop the running job. Its result handler shows the message.
    pub(super) fn cancel_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job {
            job.cancel();
            cx.notify();
        }
    }

    /// Whether the message over the picture is an error. None without one.
    pub fn snack_error(&self) -> Option<bool> {
        self.snack.as_ref().map(|s| s.error)
    }

    /// Send a Shrink job for the open clip to the daemon.
    pub fn start_shrink(&mut self, target_mb: u32, cx: &mut Context<Self>) {
        self.start_shrink_with(target_mb, Then::default(), cx);
    }

    /// Shrink the clip as it is now, with its edits, and copy it for Discord.
    pub(super) fn copy_for_discord(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.clip.as_ref().map(|c| c.path.clone()) else {
            return;
        };
        if self.shrink_block().is_some() {
            return;
        }
        if !self.has_edits() {
            return self.quick_share(&path, QuickShare::Discord, cx);
        }
        let bytes = self.editor.as_ref().and_then(super::Editor::estimate);
        let fits = bytes.filter(|b| edit::fits_under(*b, DISCORD_MB));
        let mut edit = self.shrink_edit();
        edit.format = Format::Mp4.shrink();
        let length = (self.editor.as_ref())
            .and_then(|e| e.trim.as_ref())
            .map_or(Duration::ZERO, edit::Trim::length);
        edit.high_efficiency &= fits.is_none() && edit::tight(length, DISCORD_MB);
        let mb = fits.map_or(DISCORD_MB, |b| edit::convert_mb(b, DISCORD_MB));
        let then = Then {
            copy: true,
            ..Then::default()
        };
        self.shrink_file(path, mb, edit, then, cx);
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

    /// The Shrink edit for the kept parts, the audio mix and the format of
    /// Save & Share.
    pub fn shrink_edit(&self) -> ShrinkEdit {
        let Some(opts) = self.export_options() else {
            return ShrinkEdit::default();
        };
        let mut edit = edit::shrink_edit(&opts, self.two_pass);
        edit.format = self.share.format.shrink();
        edit
    }

    pub fn set_two_pass(&mut self, on: bool, cx: &mut Context<Self>) {
        self.two_pass = on;
        cx.notify();
    }

    pub(super) fn start_shrink_with(&mut self, target_mb: u32, then: Then, cx: &mut Context<Self>) {
        if self.shrink_block().is_some() {
            return;
        }
        let Some(clip) = &self.clip else {
            return;
        };
        self.shrink_file(clip.path.clone(), target_mb, self.shrink_edit(), then, cx);
    }

    fn shrink_file(
        &mut self,
        source: PathBuf,
        target_mb: u32,
        edit: ShrinkEdit,
        then: Then,
        cx: &mut Context<Self>,
    ) {
        let input = source.clone();
        let cancel = ShrinkCancel::default();
        let progress = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        // The call blocks for the whole job on the background executor.
        // Cancel closes its socket, so it returns at once.
        let task = {
            let (socket, cancel, progress, edit) = (
                self.socket.clone(),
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
                let _ = this.update(cx, |this, cx| this.on_shrink(result, then, cx));
            })
        };
        self.shrink_error = None;
        let detail = if edit.high_efficiency {
            t("High Quality (2-Pass)")
        } else {
            t("Fast (GPU)")
        };
        self.start_job(
            Job {
                source,
                since: Instant::now(),
                kind: JobKind::Shrink {
                    target_mb,
                    edit,
                    cancel,
                },
                title: tf("Shrinking · {0}", &[&target_label(target_mb)]),
                detail: detail.to_string(),
                progress,
                _task: task,
            },
            cx,
        );
    }

    fn on_shrink(&mut self, result: std::io::Result<Response>, then: Then, cx: &mut Context<Self>) {
        let Some(job) = self.job.take() else {
            return;
        };
        let cancelled =
            matches!(&job.kind, JobKind::Shrink { cancel, .. } if cancel.is_cancelled());
        let error = match result {
            Ok(Response::Shrunk(path)) => {
                cx.emit(StageEvent::Created { path: path.clone() });
                self.after(&job.source, &path, then, cx);
                return;
            }
            Ok(Response::Error(e)) => {
                tf("Shrink failed: {0}. The original clip is unchanged.", &[&e])
            }
            Ok(other) => tf(
                "Shrink failed: unexpected reply ({0}). Restart Nyxov and try again.",
                &[&format!("{other:?}")],
            ),
            Err(_) if cancelled => {
                self.show_snack(false, t("Shrink cancelled. No file was kept.").into(), cx);
                return;
            }
            // An older daemon reads another protocol: the error says to
            // restart it.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                tf("Shrink failed: {0}.", &[&e])
            }
            Err(e) => tf(
                "Shrink failed: no reply from the recorder ({0}). Check the recorder in the top bar, then try again.",
                &[&e],
            ),
        };
        self.show_snack(true, error, cx);
    }

    /// Upload `path`, made from the clip `source`, to a link host; the link
    /// goes to the clipboard.
    pub(super) fn start_upload(
        &mut self,
        source: &Path,
        path: &Path,
        host: ShareHost,
        cx: &mut Context<Self>,
    ) {
        if self.job.is_some() {
            return;
        }
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let task = {
            let (hosts, input) = (self.share_hosts.clone(), path.to_path_buf());
            let (progress, cancel) = (progress.clone(), cancel.clone());
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        // The keyring can ask the user to unlock it.
                        let login = match host {
                            ShareHost::Streamable => {
                                crate::secret::load().map_err(CloudError::Share)?
                            }
                            _ => None,
                        };
                        nyxov_cloud::share(
                            &hosts,
                            host,
                            login.as_ref(),
                            &input,
                            &mut |p| {
                                let f = p.percent() as f32 / 100.0;
                                progress.store(f.to_bits(), Ordering::Relaxed);
                            },
                            &cancel,
                        )
                    })
                    .await;
                let _ = this.update(cx, |this, cx| this.on_upload(result, host, cx));
            })
        };
        let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
        self.start_job(
            Job {
                source: source.to_path_buf(),
                since: Instant::now(),
                kind: JobKind::Upload { cancel },
                title: tf("Uploading to {0}", &[&host.name()]),
                detail: format_size(bytes),
                progress,
                _task: task,
            },
            cx,
        );
    }

    fn on_upload(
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
            Err(CloudError::Cancelled) => self.show_snack(
                false,
                t("Upload cancelled. No link was created.").into(),
                cx,
            ),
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
                    this.run_share(cx);
                }
            }));
        self.shrink_input = Some(input);
    }

    /// The custom size in MB, or what to type.
    pub(super) fn custom_mb(&self, cx: &gpui_kit::App) -> Result<u32, String> {
        let value = self
            .shrink_input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        edit::parse_shrink_mb(&value)
    }

    /// The bottom of the inspector while a job runs: status and percent,
    /// the bar, what runs and the time left, and Cancel (Esc).
    pub(super) fn render_job(&self, job: &Job, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let frac = f32::from_bits(job.progress.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        let elapsed = job.since.elapsed().as_secs_f32();
        let sub = if frac >= 0.03 {
            let rem = ((elapsed / frac) - elapsed).max(0.0).round() as u64;
            let eta = if rem >= 60 {
                tf("~{0}m {1}s left", &[&(rem / 60), &(rem % 60)])
            } else {
                tf("~{0}s left", &[&rem])
            };
            format!("{} · {eta}", job.detail)
        } else {
            job.detail.clone()
        };
        v_flex()
            .id("job-card")
            .gap(space::SM)
            .child(
                h_flex()
                    .gap(space::SM)
                    .text_size(text::BODY)
                    .child(
                        div()
                            .id("job-status")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(look.c(|p| p.text))
                            .child(job.title.clone())
                            .test_support(),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(FontWeight::MEDIUM)
                            .font_features(crate::fonts::tnum())
                            .text_color(look.c(|p| p.text))
                            .child(format!("{:.0}%", frac * 100.0)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(JOB_BAR)
                    .rounded_full()
                    .overflow_hidden()
                    .bg(look.c(|p| p.border))
                    .child({
                        let accent = look.accent();
                        // Glides from one report to the next.
                        Glide::new("job-bar", [frac], false, move |at| {
                            let frac = at[0];
                            div()
                                .w(relative(frac))
                                .h_full()
                                .bg(accent)
                                .into_any_element()
                        })
                    }),
            )
            .child(
                div()
                    .truncate()
                    .font_features(crate::fonts::tnum())
                    .text_size(text::DETAIL)
                    .text_color(look.c(|p| p.text_muted))
                    .child(sub),
            )
            .child(
                Button::new("cancel-job")
                    .outline()
                    .w_full()
                    .icon(IconName::Close)
                    .label(t("Cancel (Esc)"))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_job(cx))),
            )
            .into_any_element()
    }

    /// The message at the bottom right of the picture, with Open after a
    /// save.
    pub(super) fn render_snack(&self, look: &Look, cx: &mut Context<Self>) -> Option<AnyElement> {
        let snack = self.snack.as_ref()?;
        let open = self.snack_open.clone().map(|path| {
            Button::new("snack-open")
                .ghost()
                .small()
                .label(t("Open"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.hide_snack(cx);
                    cx.emit(StageEvent::Open(path.clone()));
                }))
        });
        let close = cx.listener(|this, _, _, cx| this.hide_snack(cx));
        Some(snack.render("snack", open, close, look, cx.reduce_motion()))
    }
}

/// `Discord 10 MB` for the Discord limit, else `25 MB`.
pub(super) fn target_label(mb: u32) -> String {
    if mb == DISCORD_MB {
        tf("Discord {0} MB", &[&mb])
    } else {
        tf("{0} MB", &[&mb])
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

pub(super) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}
