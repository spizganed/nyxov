//! Trim, mute and gain edits, and what blocks a save.

use super::*;

impl Stage {
    /// Change the trim with `f`, kept for Undo when it changed something.
    fn edit_trim(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Trim) -> bool) {
        if self.clip_job().is_some() {
            return;
        }
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let Some(before) = ed.trim.clone() else {
            return;
        };
        let trim = ed.trim.as_mut().expect("checked above");
        if f(trim) && *trim != before {
            ed.undo.push(before);
            ed.redo.clear();
            self.segment_hover = None;
            cx.notify();
        }
    }

    /// The I key: In at the playhead.
    pub fn mark_in(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        self.edit_trim(cx, |t| {
            t.mark_in(now);
            true
        });
    }

    /// The O key: Out at the playhead.
    pub fn mark_out(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        self.edit_trim(cx, |t| {
            t.mark_out(now);
            true
        });
    }

    /// Split the kept segment at the current playhead into two segments.
    pub fn split_at_playhead(&mut self, cx: &mut Context<Self>) {
        let now = self.media_now();
        self.edit_trim(cx, |t| t.split_at(now));
    }

    /// Remove kept segment `ix` when 2+ segments exist.
    pub fn remove_trim_segment(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.edit_trim(cx, |t| t.remove_segment(ix));
    }

    /// The X key: remove the active part, as its hover button does.
    pub fn remove_active_part(&mut self, cx: &mut Context<Self>) {
        if let Some(trim) = self.editor.as_ref().and_then(|e| e.trim.as_ref()) {
            self.remove_trim_segment(trim.active_index(), cx);
        }
    }

    /// Reset: one part over the whole clip.
    pub fn reset_trim(&mut self, cx: &mut Context<Self>) {
        self.edit_trim(cx, |t| {
            t.reset();
            true
        });
    }

    /// Step the trim back (`redo` false) or forward through its history.
    pub fn undo_trim(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.clip_job().is_some() {
            return;
        }
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let (from, to) = if redo {
            (&mut ed.redo, &mut ed.undo)
        } else {
            (&mut ed.undo, &mut ed.redo)
        };
        if let (Some(prev), Some(now)) = (from.pop(), ed.trim.take()) {
            to.push(now);
            ed.trim = Some(prev);
            self.segment_hover = None;
            cx.notify();
        }
    }

    /// Cycle the format of Save & Share: MKV, MP4, WebM (Shift+F).
    pub fn toggle_format(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        let next = match self.share.format {
            Format::Mkv => Format::Mp4,
            Format::Mp4 => Format::WebM,
            Format::WebM => Format::Mkv,
        };
        self.set_format(next, cx);
    }

    /// Mute or unmute audio track `ix` (0-based).
    pub fn toggle_mute(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(mix) = self.editor.as_mut().and_then(|e| e.mix.get_mut(ix)) {
            mix.muted = !mix.muted;
            self.push_gains();
            cx.notify();
        }
    }

    pub(super) fn set_gain(&mut self, ix: usize, gain: f32, cx: &mut Context<Self>) {
        if let Some(mix) = self.editor.as_mut().and_then(|e| e.mix.get_mut(ix)) {
            mix.gain = gain.clamp(0.0, MAX_GAIN);
            self.push_gains();
            cx.notify();
        }
    }

    /// Put the slider of track `ix` and its level at 100 % (double click).
    pub(super) fn snap_to_unity(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(slider) = self.editor.as_ref().and_then(|e| e.sliders.get(ix)) {
            slider.update(cx, |s, cx| s.set_value(100.0, window, cx));
        }
        self.set_gain(ix, 1.0, cx);
    }

    fn save_facts(&self) -> SaveFacts {
        let ed = self.editor.as_ref();
        let trim = ed.and_then(|e| e.trim.as_ref());
        SaveFacts {
            ready: self.phase == Phase::Ready && trim.is_some(),
            failed: matches!(self.phase, Phase::Failed(_)),
            busy: self.job.is_some(),
            trimmed: trim.is_some_and(|t| !t.is_full()),
            empty_range: trim.is_some_and(|t| t.length().is_zero() || t.has_empty_segment()),
            tracks_changed: ed.is_some_and(Editor::tracks_changed),
            effects_changed: ed.is_some_and(|e| !e.effects.is_empty()),
        }
    }

    /// Why Save (and Replace Original) cannot run now, or `None`.
    pub fn save_block(&self) -> Option<SaveBlock> {
        edit::save_block(self.save_facts())
    }

    /// The clip has cuts, a changed mix, or active video effects.
    pub(super) fn has_edits(&self) -> bool {
        let f = self.save_facts();
        f.trimmed || f.tracks_changed || f.effects_changed
    }

    /// Why Shrink cannot run now, or `None`.
    pub fn shrink_block(&self) -> Option<&'static str> {
        let facts = self.save_facts();
        if self.phase != Phase::Ready {
            Some(t("The clip is still opening."))
        } else if !self.daemon_running {
            Some(t("Start the daemon to shrink."))
        } else if self.job.is_some() {
            Some(t("Wait until the current save, shrink or upload ends."))
        } else if facts.empty_range {
            Some(SaveBlock::EmptyRange.reason())
        } else {
            None
        }
    }

    /// Split works here: the playhead is inside a kept part with room.
    pub(super) fn can_split(&self) -> bool {
        self.phase == Phase::Ready
            && self.clip_job().is_none()
            && !self.fullscreen
            && self
                .editor
                .as_ref()
                .and_then(|e| e.trim.as_ref())
                .is_some_and(|t| t.can_split_at(self.position))
    }
}
