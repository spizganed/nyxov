//! Trim, mute and gain edits, and what blocks a save.

use super::*;

/// What Undo brings back: all edits of the clip.
#[derive(Debug, Clone)]
pub(super) struct EditState {
    trim: Option<Trim>,
    effects: nyxov_core::effects::VideoEffects,
    mix: Vec<TrackMix>,
}

impl Editor {
    pub(super) fn state(&self) -> EditState {
        EditState {
            trim: self.trim.clone(),
            effects: self.effects.clone(),
            mix: self.mix.clone(),
        }
    }

    /// Put `before` on the Undo list when the edit differs from it. A change
    /// during a drag waits for the end of the drag.
    pub(super) fn record(&mut self, before: EditState) {
        // `VideoEffects` has no `PartialEq`; its debug text has every field.
        let same = before.trim == self.trim
            && before.mix == self.mix
            && format!("{:?}", before.effects) == format!("{:?}", self.effects);
        if !same && self.gesture.is_none() {
            self.undo.push(before);
            self.redo.clear();
        }
    }

    /// A drag starts, or goes on.
    pub(super) fn begin_gesture(&mut self) {
        if self.gesture.is_none() {
            self.gesture = Some(self.state());
        }
    }

    pub(super) fn end_gesture(&mut self) {
        if let Some(before) = self.gesture.take() {
            self.record(before);
        }
    }

    /// The press on a censor box or the crop rectangle ends.
    pub(super) fn end_effects_drag(&mut self) {
        if self.effects_drag.take().is_some() {
            self.end_gesture();
        }
    }
}

impl Stage {
    /// The editor for a change. `None` while Replace Original runs: its end
    /// opens the new file with a new editor, so the change would be lost.
    pub(super) fn editable(&mut self) -> Option<&mut Editor> {
        if self.replacing() {
            return None;
        }
        self.editor.as_mut()
    }

    /// Change the trim with `f`, kept for Undo when it changed something.
    fn edit_trim(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Trim) -> bool) {
        if self.clip_job().is_some() {
            return;
        }
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let before = ed.state();
        let Some(trim) = ed.trim.as_mut() else {
            return;
        };
        if f(trim) && before.trim.as_ref() != Some(trim) {
            ed.record(before);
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

    pub fn can_undo(&self) -> bool {
        self.editor.as_ref().is_some_and(|e| !e.undo.is_empty())
    }

    /// Step all edits back (`redo` false) or forward through their history.
    pub fn undo_edit(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.clip_job().is_some() {
            return;
        }
        let now_media = self.media_now();
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        // Not in the middle of a drag.
        if ed.gesture.is_some() {
            return;
        }
        let now = ed.state();
        let (from, to) = if redo {
            (&mut ed.redo, &mut ed.undo)
        } else {
            (&mut ed.undo, &mut ed.redo)
        };
        let Some(prev) = from.pop() else {
            return;
        };
        to.push(now);
        // The decoder and the loader set the trim and the mix: an edit from
        // before they did keeps them.
        if prev.trim.is_some() {
            ed.trim = prev.trim;
        }
        let speed_changed = ed.effects.speed != prev.effects.speed;
        ed.effects = prev.effects;
        ed.crop_editing &= ed.effects.crop.is_some();
        ed.selected_censor = ed
            .effects
            .censors
            .len()
            .checked_sub(1)
            .map(|last| ed.selected_censor.unwrap_or(0).min(last));
        let mut gains = Vec::new();
        if prev.mix.len() == ed.mix.len() {
            if let Load::Ready(facts) = &ed.facts {
                for ((old, new), track) in ed.mix.iter().zip(&prev.mix).zip(&facts.audio) {
                    if old.gain != new.gain {
                        gains.push((track.title.clone(), (new.gain * 100.0).round() as u16));
                    }
                }
            }
            ed.mix = prev.mix;
        }
        // The next clips start with these levels.
        for (title, percent) in gains {
            cx.emit(StageEvent::TrackGain { title, percent });
        }
        if speed_changed {
            self.apply_speed(now_media);
        }
        self.push_gains();
        self.segment_hover = None;
        self.sync_sliders = true;
        self.sync_censor_hex_value = true;
        self.notify_part(LivePart::Picture, cx);
        cx.notify();
    }

    /// After Undo or Redo: the sliders show the levels of the mix.
    pub(super) fn sync_track_sliders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.sync_sliders) {
            return;
        }
        let Some(ed) = self.editor.as_ref() else {
            return;
        };
        for (slider, mix) in ed.sliders.iter().zip(&ed.mix) {
            slider.update(cx, |s, cx| s.set_value(mix.gain * 100.0, window, cx));
        }
    }

    /// Cycle the format of Save & Share: MKV, MP4, WebM, GIF (Shift+F).
    /// Shrink has no GIF.
    pub fn toggle_format(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        let next = match self.share.format {
            Format::Mkv => Format::Mp4,
            Format::Mp4 => Format::WebM,
            Format::WebM if !self.share.shrink => Format::Gif,
            Format::WebM | Format::Gif => Format::Mkv,
        };
        self.set_format(next, cx);
    }

    /// Mute or unmute audio track `ix` (0-based).
    pub fn toggle_mute(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        let before = ed.state();
        if let Some(mix) = ed.mix.get_mut(ix) {
            mix.muted = !mix.muted;
            ed.record(before);
            self.push_gains();
            cx.notify();
        }
    }

    pub(super) fn set_gain(&mut self, ix: usize, gain: f32, cx: &mut Context<Self>) {
        let Some(ed) = self.editable() else {
            return;
        };
        let before = ed.state();
        if let Some(mix) = ed.mix.get_mut(ix) {
            mix.gain = gain.clamp(0.0, MAX_GAIN);
            ed.record(before);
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
            Some(t("Start the recorder to shrink."))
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
