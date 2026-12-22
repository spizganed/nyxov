//! The scan of the clip folder and what a new result changes.

use super::*;

impl NyxovApp {
    /// The file that a running recording writes. The list hides it until
    /// the recording ends.
    pub(super) fn recording_file(&self) -> Option<&Path> {
        match &self.daemon {
            DaemonState::Running(s) if s.recording => s.recording_path.as_deref(),
            _ => None,
        }
    }

    /// Read the clip folder again on the background executor. Selection
    /// survives by path.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        let dir = self.opts.save_dir.clone();
        self.scan_seq = self.scan_seq.wrapping_add(1);
        let seq = self.scan_seq;
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let (stamp, result) = cx
                .background_executor()
                .spawn(async move {
                    let stamp = library::dir_stamp(&dir);
                    let result = library::scan(&dir);
                    (stamp, result)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.scan_seq == seq {
                    this.scan_task = None;
                    // Mid-rename the open clip looks gone. The end of the
                    // rename scans again.
                    if this.renaming.is_empty() {
                        this.apply_scan(stamp, result, cx);
                    }
                }
            });
        }));
    }

    fn apply_scan(
        &mut self,
        stamp: Option<SystemTime>,
        result: Result<Vec<Clip>, ScanError>,
        cx: &mut Context<Self>,
    ) {
        self.dir_stamp = stamp;
        // A clip that is new after the first scan fades in.
        let before: Option<HashSet<PathBuf>> = (self.library == Library::Ready)
            .then(|| self.clips.iter().map(|c| c.path.clone()).collect());
        let old: HashMap<PathBuf, (u64, SystemTime)> = self
            .clips
            .iter()
            .map(|c| (c.path.clone(), (c.bytes, c.modified)))
            .collect();
        match result {
            Ok(clips) => {
                if let Some(before) = &before {
                    let fresh = clips
                        .iter()
                        .filter(|c| !before.contains(&c.path))
                        .map(|c| c.path.clone())
                        .collect();
                    self.fade_in(fresh, cx);
                }
                self.library = Library::Ready;
                self.clips = clips;
                if self.watch_clip_folder() {
                    self.save_prefs();
                }
            }
            Err(ScanError::Missing(_)) => {
                self.library = Library::Missing;
                self.clips.clear();
            }
            Err(e) => {
                self.library = Library::Failed(e.to_string());
                self.clips.clear();
            }
        }
        // Drop facts of files that changed or left.
        let known: HashMap<&PathBuf, (u64, SystemTime)> = self
            .clips
            .iter()
            .map(|c| (&c.path, (c.bytes, c.modified)))
            .collect();
        let same = |p: &PathBuf| {
            known
                .get(p)
                .is_some_and(|now| old.get(p).is_none_or(|was| was == now))
        };
        self.meta.retain(|p, _| same(p));
        self.requested.retain(|p| same(p));
        // Once per run, after the first good scan: drop cache files of
        // clips that are gone. An empty list could be an unmounted folder.
        if self.library == Library::Ready && !self.clips.is_empty() && !self.pruned {
            self.pruned = true;
            let (dir, clips) = (self.opts.thumbs_dir.clone(), self.clips.clone());
            std::thread::spawn(move || {
                nyxov_core::debug::background_thread();
                thumbs::prune(&dir, &clips);
            });
        }
        self.refresh_game_counts();
        self.refresh_shown(cx);
        // The shown clips first, then the rest.
        let first_scan = self.thumb_counts.0 == 0;
        let mut shown = vec![false; self.clips.len()];
        for &ix in &self.shown_cache {
            if let Some(s) = shown.get_mut(ix) {
                *s = true;
            }
        }
        let order: Vec<usize> = self
            .shown_cache
            .iter()
            .copied()
            .filter(|&ix| ix < self.clips.len())
            .chain((0..self.clips.len()).filter(|&ix| !shown[ix]))
            .collect();
        let mut queued = 0;
        for ix in order {
            let clip = &self.clips[ix];
            if self.requested.insert(clip.path.clone()) && self.thumb_queue.push(clip.clone()) {
                let _ = self.thumbs.try_send(());
                queued += 1;
            }
        }
        crate::ui::startup_mark(&format!(
            "apply_scan ({} clips, {queued} queued)",
            self.clips.len()
        ));
        self.thumb_counts.0 += queued;
        if first_scan {
            self.thumb_counts.2 = queued.min(self.shown_cache.len()).min(VISIBLE_THUMBS);
        }
        let left = |p: &PathBuf| {
            before.as_ref().is_some_and(|b| b.contains(p))
                && !self.clips.iter().any(|c| &c.path == p)
        };
        if self.selected.as_ref().is_some_and(left) {
            self.selected = None;
        }
        // A clip opened from outside the library never was in it: it stays.
        let showing = self.stage.read(cx).clip().map(|c| c.path.clone());
        if showing.as_ref().is_some_and(left) {
            if self.review.is_some() {
                self.review_next(cx);
            } else {
                self.leave_clip(cx);
            }
        }
        cx.notify();
    }

    /// Let the cards of `paths` fade in. The set clears itself when the
    /// fade ends, so a card that appears later does not fade.
    pub(super) fn fade_in(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let motion = Motion::Enter.duration(cx.reduce_motion());
        if paths.is_empty() || motion.is_zero() {
            return;
        }
        self.entering.extend(paths);
        self.enter_seq += 1;
        let seq = self.enter_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion).await;
            let _ = this.update(cx, |this, _| {
                if this.enter_seq == seq {
                    this.entering.clear();
                }
            });
        })
        .detach();
    }
}
