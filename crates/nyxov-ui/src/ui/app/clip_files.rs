//! Rename and delete of clips, with Undo and the delete dialog.

use super::*;

impl NyxovApp {
    /// Make the title of `path` a text field with the file stem.
    pub(super) fn start_rename(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screen != Screen::Main
            || self.renaming.contains(&path)
            || self.stage.read(cx).job_source() == Some(path.as_path())
        {
            return;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.rename = Some(Rename { path, error: None });
        self.scroll_to_selected();
        self.rename_input.update(cx, |s, cx| {
            s.set_value(stem, window, cx);
            s.select_all(window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Star the clips, or unstar them when all have a star. One write of
    /// the preferences and one toast, however many clips there are. When the
    /// write fails, the stars go back to what the file holds.
    pub(super) fn toggle_stars(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let starred = !paths.iter().all(|p| self.prefs.is_starred(p));
        let shown = self.stage.read(cx).clip().map(|c| c.path.clone());
        let before = self.prefs.starred.clone();
        let mut pop = false;
        for path in paths {
            if self.prefs.is_starred(path) == starred {
                continue;
            }
            self.prefs.toggle_star(path);
            pop |= shown.as_ref() == Some(path);
        }
        if let Err(e) = self.try_save_prefs() {
            self.prefs.starred = before;
            self.show_toast(true, tf("Cannot save the stars: {0}", &[&e]), None, cx);
            cx.notify();
            return;
        }
        if pop {
            self.stage.update(cx, |s, cx| s.star_toggled(starred, cx));
        }
        self.refresh_shown(cx);
        self.show_toast(
            false,
            if starred {
                t("Clip starred")
            } else {
                t("Star removed")
            },
            None,
            cx,
        );
        cx.notify();
    }

    /// Put the clip files on the clipboard.
    pub(super) fn copy_clips(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let count = paths.len();
        if count == 0 {
            return;
        }
        let task = cx.background_executor().spawn(async move {
            files::copy_files_to_clipboard(&paths)?;
            // Discord plays an H.264 MP4 with one sound track, up to its limit.
            let one = paths.into_iter().next().filter(|_| count == 1);
            Ok::<_, String>(one.filter(|p| {
                let bytes = std::fs::metadata(p).map_or(0, |m| m.len());
                !crate::edit::fits_under(bytes, crate::edit::DISCORD_MB)
                    || !crate::media::plays_everywhere(p)
            }))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(fit) if count == 1 => {
                    this.show_toast(false, t("Copied clip to clipboard"), None, cx);
                    this.toast_fit = fit.map(|path| (this.toast_id, path));
                }
                Ok(_) => {
                    let text = tf("Copied {0} clips to clipboard", &[&count]);
                    this.show_toast(false, text, None, cx)
                }
                Err(e) => this.show_toast(true, e, None, cx),
            });
        })
        .detach();
    }

    /// A clip action from the menu, the title bar or a key.
    pub(super) fn clip_action(
        &mut self,
        action: ClipAction,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ClipAction::ToggleStar => self.toggle_stars(&[path], cx),
            ClipAction::CopyFile => self.copy_clips(vec![path], cx),
            ClipAction::Rename => self.start_rename(path, window, cx),
            ClipAction::ShowInFileManager => {
                let task = cx
                    .background_executor()
                    .spawn(async move { files::show_in_file_manager(&path) });
                cx.spawn(async move |this, cx| {
                    if let Err(e) = task.await {
                        let _ = this.update(cx, |this, cx| this.show_toast(true, e, None, cx));
                    }
                })
                .detach();
            }
            ClipAction::Delete => self.delete_clip(path, cx),
        }
    }

    /// Move the clip to the Trash. The next clip (or the one before it)
    /// becomes the selection, and opens when the Clip page is open. A toast
    /// offers Undo.
    pub(super) fn delete_clip(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.screen != Screen::Main
            || self.leaving.as_ref() == Some(&path)
            || self.deleting.contains(&path)
            || self.renaming.contains(&path)
        {
            return;
        }
        if self.stage.read(cx).job_source() == Some(path.as_path()) {
            self.show_toast(
                true,
                t("Wait for the current job to finish before deleting this clip."),
                None,
                cx,
            );
            return;
        }
        let Some(clip) = self.clips.iter().find(|c| c.path == path).cloned() else {
            return;
        };
        let shown = self.shown_ix();
        let here = shown.iter().position(|&ix| self.clips[ix].path == path);
        let neighbor = here.and_then(|at| {
            shown
                .get(at + 1)
                .or_else(|| at.checked_sub(1).and_then(|before| shown.get(before)))
                .map(|&ix| self.clips[ix].path.clone())
        });
        // Windows cannot move a file the player still holds open.
        if cfg!(windows) && self.stage_shows(&path, cx) {
            self.stage.update(cx, |s, cx| s.release_file(cx));
        }
        self.deleting.insert(path.clone());
        let thumbs_dir = self.opts.thumbs_dir.clone();
        let task = cx
            .background_executor()
            .spawn(async move { files::trash_clip(&clip, &thumbs_dir) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => this.collapse_then_delete(path, neighbor, cx),
                Err(e) => {
                    this.deleting.remove(&path);
                    if this.stage_shows(&path, cx) {
                        this.stage.update(cx, |s, cx| s.reopen(cx));
                    }
                    this.show_toast(true, e, None, cx)
                }
            });
        })
        .detach();
    }

    /// The file is in the Trash. A card in view collapses first (Panel
    /// role), then the clip leaves the list.
    fn collapse_then_delete(
        &mut self,
        path: PathBuf,
        neighbor: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let motion = Motion::Panel.duration(cx.reduce_motion());
        if motion.is_zero() || self.page != Page::Library {
            self.finish_delete(path, neighbor, cx);
            return;
        }
        // Select the neighbor now: a rescan during the collapse drops the
        // gone clip, and a second Delete must not hit it again.
        if self.selected.as_ref() == Some(&path) {
            self.selected = None;
            if let Some(next) = &neighbor {
                self.select_path(next, cx);
            }
        }
        self.leaving = Some(path.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion).await;
            let _ = this.update(cx, |this, cx| this.finish_delete(path, neighbor, cx));
        })
        .detach();
    }

    fn finish_delete(&mut self, path: PathBuf, neighbor: Option<PathBuf>, cx: &mut Context<Self>) {
        self.leaving = None;
        self.deleting.remove(&path);
        self.clips.retain(|c| c.path != path);
        self.meta.remove(&path);
        self.requested.remove(&path);
        self.refresh_game_counts();
        if self.rename.as_ref().is_some_and(|r| r.path == path) {
            self.rename = None;
        }
        // `refresh_shown` drops a selection that left the list.
        let was_selected = self.selected.as_ref() == Some(&path);
        self.refresh_shown(cx);
        self.review = self.review.map(|n| n + 1);
        if was_selected {
            self.selected = None;
            match neighbor {
                _ if self.review.is_some() => self.review_next(cx),
                Some(next) if self.page == Page::Clip => self.open_path(&next, cx),
                Some(next) => self.select_path(&next, cx),
                None => self.leave_clip(cx),
            }
        }
        // The Trash portal cannot restore, so a Flatpak offers no Undo.
        let undo = (!crate::update::in_flatpak()).then(|| vec![path]);
        self.show_toast(false, t("Clip moved to Trash"), undo, cx);
        self.rescan(cx);
    }

    /// Bring the clips of the delete `id`, or of the last one, back from the
    /// Trash. Their cards fade in. Not while a delete runs: the last one is
    /// not on the list yet.
    pub(super) fn undo_delete(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        if !self.deleting.is_empty() {
            return;
        }
        let at = match id {
            Some(id) => self.deleted.iter().position(|d| d.0 == id),
            None => self.deleted.len().checked_sub(1),
        };
        let Some(at) = at else {
            return;
        };
        // Taken: a second Undo must not restore twice.
        let (id, mut paths) = self.deleted.remove(at);
        if self.toast_undo == Some(id) {
            self.hide_toast(cx);
        }
        let task = cx.background_executor().spawn(async move {
            let (mut errors, mut again) = (Vec::new(), Vec::new());
            paths.retain(|path| match files::restore_clip(path) {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("cannot restore {}: {e}", path.display());
                    errors.push(e.to_string());
                    if matches!(e, files::RestoreError::Failed(_)) {
                        again.push(path.clone());
                    }
                    false
                }
            });
            (paths, errors, again)
        });
        cx.spawn(async move |this, cx| {
            let (restored, mut errors, again) = task.await;
            let _ = this.update(cx, |this, cx| {
                if !again.is_empty() {
                    let at = this.deleted.partition_point(|d| d.0 < id);
                    this.deleted.insert(at, (id, again));
                }
                if let Some(first) = restored.first() {
                    this.rescan(cx);
                    // On the Clip page the stage keeps its clip and `selected`
                    // stays in step with it.
                    if this.page == Page::Library {
                        this.select_path(first, cx);
                    } else if let Some(decided) = this.review {
                        this.review = Some(decided.saturating_sub(restored.len()));
                        this.review_open(first, cx);
                    }
                }
                match errors.len() {
                    0 => {}
                    1 => this.show_toast(true, errors.remove(0), None, cx),
                    n => {
                        let text = tf(
                            "Could not restore {0} clips. Check the Trash and folder permissions.",
                            &[&n],
                        );
                        this.show_toast(true, text, None, cx)
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Rename the file. A bad name keeps the field open with the reason.
    /// `blur`: the user left the field. An unchanged name then just closes
    /// it.
    pub(super) fn commit_rename(
        &mut self,
        blur: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.rename.as_ref().map(|r| r.path.clone()) else {
            return;
        };
        if self.stage.read(cx).job_source() == Some(path.as_path()) {
            if blur {
                self.cancel_rename(window, cx);
            } else if let Some(r) = self.rename.as_mut() {
                r.error = Some(t("Wait for the current job to finish before renaming.").into());
                cx.notify();
            }
            return;
        }
        if self.renaming.contains(&path) {
            return;
        }
        let name = self.rename_input.read(cx).value().to_string();
        let target = match library::rename_target(&path, &name) {
            Ok(target) => target,
            Err(e) => {
                if let Some(r) = self.rename.as_mut() {
                    r.error = Some(e);
                }
                cx.notify();
                return;
            }
        };
        if target == path {
            self.rename = None;
            // A blur comes from a click that already moved the focus.
            if !blur {
                window.focus(&self.focus, cx);
            }
            cx.notify();
            return;
        }
        // Windows cannot rename a file the player still holds open.
        if cfg!(windows) && self.stage_shows(&path, cx) {
            self.stage.update(cx, |s, cx| s.release_file(cx));
        }
        self.renaming.insert(path.clone());
        let (from, to) = (path.clone(), target.clone());
        let task = cx
            .background_executor()
            .spawn(async move { files::rename_noreplace(&from, &to) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.on_renamed(&path, target, result, window, cx)
            });
        })
        .detach();
    }

    /// The rename of `old` ended: close the field, or show why it failed.
    fn on_renamed(
        &mut self,
        old: &Path,
        new: PathBuf,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.renaming.remove(old);
        let field = self.rename.as_mut().filter(|r| r.path == old);
        let now = match result {
            Ok(()) => {
                if field.is_some() {
                    self.rename = None;
                    // The user may have moved the focus since.
                    if self.rename_input.focus_handle(cx).is_focused(window) {
                        window.focus(&self.focus, cx);
                    }
                }
                self.finish_rename(old, new.clone(), cx);
                new
            }
            Err(e) => {
                match field {
                    Some(r) => r.error = Some(e),
                    None => self.show_toast(true, e, None, cx),
                }
                self.rescan(cx);
                old.to_path_buf()
            }
        };
        if self.stage_shows(&now, cx) {
            self.stage.update(cx, |s, cx| s.reopen(cx));
        }
        cx.notify();
    }

    /// The file moved from `old` to `new`. Keep its facts and its place,
    /// and open it again in the stage when it was open.
    fn finish_rename(&mut self, old: &Path, new: PathBuf, cx: &mut Context<Self>) {
        if let Some(mut meta) = self.meta.remove(old) {
            meta.path = new.clone();
            self.meta.insert(new.clone(), meta);
            self.requested.remove(old);
            self.requested.insert(new.clone());
        }
        let title = new
            .file_stem()
            .map(|s| library::title_for(&s.to_string_lossy()))
            .unwrap_or_default();
        if let Some(clip) = self.clips.iter_mut().find(|c| c.path == old) {
            clip.path = new.clone();
            clip.title = title.clone();
        }
        self.prefs.rename_star(old, &new);
        self.save_prefs();
        if self.selected.as_deref() == Some(old) {
            self.selected = Some(new.clone());
        }
        // Before `refresh_shown`, which looks up the open clip for the arrows.
        // A clip opened from outside the library is not in `clips`.
        let open = self.stage.read(cx).clip().filter(|c| c.path == old);
        if let Some(mut clip) = open.cloned() {
            clip.path = new;
            clip.title = title.into();
            self.stage.update(cx, |s, cx| s.set_path(clip, cx));
        }
        self.refresh_game_counts();
        self.refresh_shown(cx);
        self.rescan(cx);
    }

    /// Ask once before the picked clips, or the clip of the hover Delete
    /// button, go to the Trash.
    pub(super) fn render_delete_dialog(
        &self,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let single = self.delete_ask.clone();
        if !self.confirm_delete && single.is_none() {
            return None;
        }
        let (title, body) = match &single {
            Some(path) => {
                let name = self
                    .clips
                    .iter()
                    .find(|c| &c.path == path)
                    .map_or("", |c| c.title.as_str());
                (
                    t("Delete this clip?").to_string(),
                    tf("\u{201c}{0}\u{201d} moves to the Trash.", &[&name]),
                )
            }
            None => (
                if self.picked.len() == 1 {
                    tf("Delete {0} clip?", &[&1])
                } else {
                    tf("Delete {0} clips?", &[&self.picked.len()])
                },
                t("The clips move to the Trash.").to_string(),
            ),
        };
        let footer = h_flex()
            .child(
                Button::new("delete-cancel")
                    .track_focus(&dialog_first("delete-dialog", cx))
                    .outline()
                    .label(t("Cancel"))
                    .on_click(cx.listener(|this, _, _, cx| this.close_delete_dialog(cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("delete-confirm")
                    .danger()
                    .label(t("Delete"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        match this.delete_ask.take() {
                            Some(path) => this.delete_clip(path, cx),
                            None => this.delete_picked(cx),
                        }
                        cx.notify();
                    })),
            );
        Some(modal(
            "delete-dialog",
            Some(Icon::empty().path(TRASH)),
            title,
            size::DIALOG_W,
            div()
                .text_size(text::BODY)
                .text_color(look.c(|p| p.text_muted))
                .child(body),
            Some(footer),
            cx.listener(|this, _, _, cx| this.close_delete_dialog(cx)),
            look,
            cx,
        ))
    }

    pub(super) fn close_delete_dialog(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        self.delete_ask = None;
        cx.notify();
    }

    /// Move the picked clips to the Trash, one by one as a single delete
    /// does. The list keeps its scroll position.
    fn delete_picked(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        let busy = self.stage.read(cx).job_source().map(Path::to_path_buf);
        let clips: Vec<Clip> = self
            .clips
            .iter()
            .filter(|c| {
                self.picked.contains(&c.path)
                    && !self.deleting.contains(&c.path)
                    && !self.renaming.contains(&c.path)
                    && self.leaving.as_ref() != Some(&c.path)
            })
            .cloned()
            .collect();
        self.picked.clear();
        self.deleting.extend(clips.iter().map(|c| c.path.clone()));
        let thumbs_dir = self.opts.thumbs_dir.clone();
        let task = cx.background_executor().spawn(async move {
            clips
                .into_iter()
                .map(|clip| {
                    let result = if busy.as_deref() == Some(clip.path.as_path()) {
                        Err(
                            t("Wait for the current job to finish before deleting this clip.")
                                .to_string(),
                        )
                    } else {
                        files::trash_clip(&clip, &thumbs_dir)
                    };
                    (clip.path, result)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let done = task.await;
            let _ = this.update(cx, |this, cx| {
                let mut failed = 0;
                let mut deleted = Vec::new();
                for (path, result) in done {
                    this.deleting.remove(&path);
                    match result {
                        Ok(()) => {
                            this.meta.remove(&path);
                            this.requested.remove(&path);
                            if this.rename.as_ref().is_some_and(|r| r.path == path) {
                                this.rename = None;
                            }
                            deleted.push(path);
                        }
                        Err(e) => {
                            failed += 1;
                            log::warn!("cannot delete {}: {e}", path.display());
                        }
                    }
                }
                let gone: HashSet<&PathBuf> = deleted.iter().collect();
                this.clips.retain(|c| !gone.contains(&c.path));
                this.refresh_game_counts();
                this.refresh_shown(cx);
                let text = match (failed, deleted.len()) {
                    (0, 1) => t("Clip moved to Trash").to_string(),
                    (0, n) => tf("{0} clips moved to Trash", &[&n]),
                    (1, _) => tf(
                        "Could not delete {0} clip. Check folder permissions or close other apps.",
                        &[&failed],
                    ),
                    _ => tf(
                        "Could not delete {0} clips. Check folder permissions or close other apps.",
                        &[&failed],
                    ),
                };
                let any = !deleted.is_empty();
                let undo = (any && !crate::update::in_flatpak()).then_some(deleted);
                if failed > 0 || any {
                    this.show_toast(failed > 0, text, undo, cx);
                }
                this.rescan(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
