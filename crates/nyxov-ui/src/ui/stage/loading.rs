//! Opening, loading, releasing and closing a clip.

use super::*;

/// The clip at `path` as the thumbnail cache names it.
fn cache_key(path: &std::path::Path) -> Clip {
    let meta = std::fs::metadata(path).ok();
    Clip {
        path: path.to_path_buf(),
        title: String::new(),
        bytes: meta.as_ref().map_or(0, |m| m.len()),
        modified: meta
            .and_then(|m| m.modified().ok())
            .unwrap_or(SystemTime::UNIX_EPOCH),
    }
}

impl Stage {
    /// Open a clip, paused at its first frame. The same clip keeps its
    /// state; another clip drops the edits of this one.
    pub fn open(&mut self, clip: StageClip, cx: &mut Context<Self>) {
        if self.clip.as_ref().is_some_and(|c| c.path == clip.path) {
            self.clip = Some(clip);
            cx.notify();
            return;
        }
        self.load(clip, cx);
    }

    /// Open `clip` from its first frame with a new editor.
    pub(super) fn load(&mut self, clip: StageClip, cx: &mut Context<Self>) {
        self.close_decoder();
        self.handle_hover = None;
        self.segment_hover = None;
        self.scrub_hover = None;
        self.panel_scroll.set_offset(Point::default());
        self.copied = None;
        self.star_pops = 0;
        self.step = 0.0;
        // A dialog belongs to the clip it was opened for.
        self.modal = None;
        let max = if self.picture_px.0 > 0 {
            self.picture_px
        } else {
            size::PICTURE_MAX_PX
        };
        // The thumbnail of the library has the shape of the clip: the layout
        // is right before the decoder answers.
        let thumb = crate::thumbs::cache_path(&self.cache_dir, &cache_key(&clip.path));
        if let Ok((w, h)) = image::image_dimensions(thumb) {
            self.aspect = w.max(1) as f32 / h.max(1) as f32;
        }
        let path = clip.path.clone();
        self.clip = Some(clip);
        // Back on a clip that Replace Original still writes over: Windows
        // cannot replace an open file, so nothing opens it now. The end of
        // the job does (`reopen`).
        let locked = cfg!(windows) && self.replacing();
        self.decoder = (!locked).then(|| Decoder::open(path.clone(), max, self.generation));
        self.picture_px = max;
        #[cfg(target_os = "linux")]
        {
            self._held = std::fs::File::open(&path).ok();
        }
        self.editor = Some(self.new_editor(&path, locked, cx));
        self.editor_seq += 1;
        self.phase = Phase::Opening {
            since: Instant::now(),
        };
        self.seeking = true;
        self.playing = self.bench.is_some();
        self.position = Duration::ZERO;
        self.stats.set(PlayStats::default());
        self.shrink_error = None;
        cx.notify();
    }

    /// The open file moved or got a new title. Keep the decoder, the editor
    /// and the playhead.
    pub fn set_path(&mut self, clip: StageClip, cx: &mut Context<Self>) {
        self.clip = Some(clip);
        cx.notify();
    }

    /// Let go of the file, so Windows can rename, delete or replace it. The
    /// clip, the editor and the playhead stay for `reopen`.
    pub fn release_file(&mut self, cx: &mut Context<Self>) {
        self.position = self.media_now();
        if let Some(info) = self.info {
            // A seek to the very end finds no frame.
            let last = info.duration.saturating_sub(info.frame);
            self.position = self.position.min(last);
        }
        self.close_decoder();
        // Not ready: nothing may read the file until `reopen`.
        self.phase = Phase::Opening {
            since: Instant::now(),
        };
        if let Some(ed) = self.editor.as_mut().filter(|e| !e.loaded) {
            ed.cancel.store(true, Ordering::Relaxed);
            ed._load = Task::ready(());
        }
        cx.notify();
    }

    /// Open the file again after `release_file`, paused where it was. Does
    /// nothing while the file is open.
    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.clip.as_ref().map(|c| c.path.clone()) else {
            return;
        };
        if self.decoder.is_some() {
            return;
        }
        let decoder = Decoder::open(path.clone(), self.picture_px, self.generation);
        if !self.position.is_zero() {
            self.generation += 1;
            decoder.seek(self.position, self.generation);
        }
        self.decoder = Some(decoder);
        self.phase = Phase::Opening {
            since: Instant::now(),
        };
        self.seeking = true;
        if let Some(facts) = (self.editor.as_ref())
            .filter(|e| !e.loaded)
            .map(|e| !matches!(e.facts, Load::Ready(_)))
        {
            let (cancel, load) = self.loader(&path, facts, cx);
            if let Some(ed) = self.editor.as_mut() {
                ed.cancel = cancel;
                ed._load = load;
            }
        }
        self.start_audio();
        cx.notify();
    }

    /// The clip was paused for `REST_AFTER`: let go of the decoder, its GPU
    /// memory and the audio stream. The picture stays, from memory. The next
    /// play or seek opens them again (see `wake_up`).
    pub(super) fn rest(&mut self, cx: &mut Context<Self>) {
        if self.playing || self.seeking || self.phase != Phase::Ready {
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if let Some(frame) = &mut self.current
            && let PictureData::Gpu(gpu) = &frame.picture.data
        {
            let Ok(bgra) = gpu.download() else {
                return;
            };
            frame.picture = Arc::new(Picture {
                width: frame.picture.width,
                height: frame.picture.height,
                data: PictureData::Bgra(bgra),
            });
        }
        self.next = None;
        self.audio = None;
        self.decoder = None;
        // As in `close`: the old GPU texture would keep the CUDA context.
        self.screen = Rc::default();
        cx.notify();
    }

    /// Open the decoder and the audio again after `rest`, at the playhead.
    pub(super) fn wake_up(&mut self) {
        let Some(clip) = self.clip.as_ref() else {
            return;
        };
        if self.decoder.is_some() || self.phase != Phase::Ready {
            return;
        }
        self.generation += 1;
        let decoder = Decoder::open(clip.path.clone(), self.picture_px, self.generation);
        decoder.seek(self.position, self.generation);
        self.decoder = Some(decoder);
        self.seeking = true;
        self.waking = true;
        self.start_audio();
    }

    /// Start the loader task of a clip. Without `with_facts` it leaves the
    /// audio facts, and the mix that hangs on them, alone.
    pub(super) fn loader(
        &self,
        path: &std::path::Path,
        with_facts: bool,
        cx: &mut Context<Self>,
    ) -> (Arc<AtomicBool>, Task<()>) {
        let clip = cache_key(path);
        let outs = crate::thumbs::strip_paths(&self.cache_dir, &clip, size::STRIP_COUNT);
        let wave = crate::thumbs::wave_path(&self.cache_dir, &clip);
        let cancel = Arc::new(AtomicBool::new(false));
        // FFmpeg runs on the background executor: audio facts, the strip
        // frames, then the waveform. A new clip drops this task with the
        // old editor, so a result never reaches the wrong editor.
        let load = {
            let (path, cancel) = (path.to_path_buf(), cancel.clone());
            cx.spawn(async move |this, cx| {
                let bg = cx.background_executor().clone();
                if with_facts {
                    let p = path.clone();
                    let facts = bg
                        .spawn(async move { media::clip_facts(&p).map_err(|e| e.0) })
                        .await;
                    if this
                        .update(cx, |this, cx| this.on_loaded(Loaded::Facts(facts), cx))
                        .is_err()
                    {
                        return;
                    }
                }
                let (p, c) = (path.clone(), cancel.clone());
                let frames = bg
                    .spawn(async move {
                        let mut frames = Vec::new();
                        let _ = media::strip(&p, &outs, size::STRIP_PX, &c, &mut |n, r| {
                            frames.push((n, r.map_err(|e| e.0)));
                        });
                        frames
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        for (n, r) in frames {
                            this.on_loaded(Loaded::Strip(n, r), cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
                let wave = bg
                    .spawn(async move { timeline::waveform(&path, &wave, &cancel) })
                    .await;
                let _ = this.update(cx, |this, cx| this.on_loaded(Loaded::Wave(wave), cx));
            })
        };
        (cancel, load)
    }

    /// `locked`: do not read the file yet, `reopen` does.
    fn new_editor(&self, path: &std::path::Path, locked: bool, cx: &mut Context<Self>) -> Editor {
        let (cancel, load) = match locked {
            true => (Arc::default(), Task::ready(())),
            false => self.loader(path, true, cx),
        };
        Editor {
            bytes: std::fs::metadata(path).map_or(0, |m| m.len()),
            facts: Load::Loading,
            strip: vec![None; size::STRIP_COUNT],
            wave: Rc::default(),
            trim: None,
            undo: Vec::new(),
            redo: Vec::new(),
            mix: Vec::new(),
            sliders: Vec::new(),
            drag: None,
            gesture: None,
            grab: 0.0,
            press: 0.0,
            effects: nyxov_core::effects::VideoEffects::default(),
            selected_censor: None,
            crop_editing: false,
            crop_shape: None,
            effects_drag: None,
            censor_hex_input: None,
            censor_hex_sub: None,
            cancel,
            loaded: false,
            _subs: Vec::new(),
            _load: load,
        }
    }

    fn on_loaded(&mut self, msg: Loaded, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        match msg {
            Loaded::Facts(Ok(mut facts)) => {
                // A track titled "All" is the sum of the others when separate
                // per-app tracks exist. If only `["All", "Mic"]` (or `["All"]`)
                // exist, keep `"All"` visible and playable.
                let titles: Vec<&str> = facts.audio.iter().map(|t| t.title.as_str()).collect();
                let mut derived = playback::derived_all_tracks(&titles).into_iter();
                facts.audio.retain(|_| !derived.next().unwrap_or(false));
                let mut subs = Vec::new();
                let mut sliders = Vec::new();
                for (ix, track) in facts.audio.iter().enumerate() {
                    let start = self.default_gain(&track.title) * 100.0;
                    let slider = cx.new(|_| {
                        SliderState::new()
                            .min(0.0)
                            .max(MAX_GAIN * 100.0)
                            .step(1.0)
                            .default_value(start)
                    });
                    let title = track.title.clone();
                    subs.push(cx.subscribe(&slider, move |this, _, ev: &SliderEvent, cx| {
                        let (SliderEvent::Change(v) | SliderEvent::Release(v)) = ev;
                        // Near the 100 % tick the level snaps to it.
                        let percent = snap_percent(v.start());
                        if let SliderEvent::Release(_) = ev {
                            if percent != v.start() {
                                this.snap = Some(ix);
                            }
                            cx.emit(StageEvent::TrackGain {
                                title: title.clone(),
                                percent: percent.round() as u16,
                            });
                        }
                        if let Some(ed) = this.editor.as_mut() {
                            ed.begin_gesture();
                        }
                        this.set_gain(ix, percent / 100.0, cx);
                        if let SliderEvent::Release(_) = ev
                            && let Some(ed) = this.editor.as_mut()
                        {
                            ed.end_gesture();
                        }
                    }));
                    sliders.push(slider);
                }
                let mix: Vec<TrackMix> = facts
                    .audio
                    .iter()
                    .map(|t| self.default_mix(&t.title))
                    .collect();
                let ed = self.editor.as_mut().expect("checked above");
                ed.mix = mix;
                ed.sliders = sliders;
                ed._subs = subs;
                ed.facts = Load::Ready(facts);
                self.settle();
                self.start_audio();
            }
            Loaded::Facts(Err(e)) => {
                ed.facts = Load::Failed(e);
                self.settle();
            }
            Loaded::Strip(n, result) => {
                if let Some(slot) = ed.strip.get_mut(n) {
                    *slot = Some(result);
                }
            }
            Loaded::Wave(wave) => {
                ed.wave = wave.into();
                ed.loaded = true;
            }
        }
        cx.notify();
    }

    /// Close the clip (it left the library or the editor).
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.close_decoder();
        // Free the textures now, no later tick does it: a GPU texture keeps
        // the CUDA context, and with it 80 MiB and the higher GPU clocks.
        self.screen = Rc::default();
        self.clip = None;
        #[cfg(target_os = "linux")]
        {
            self._held = None;
        }
        self.editor = None;
        // The strip leaves without a hover-out event.
        self.handle_hover = None;
        self.segment_hover = None;
        self.scrub_hover = None;
        self.phase = Phase::Empty;
        self.modal = None;
        cx.notify();
    }

    fn close_decoder(&mut self) {
        self.rest = None;
        self.decoder = None;
        self.audio = None;
        self.info = None;
        self.generation += 1;
        self.playing = false;
        self.clock = None;
        self.ended = false;
        self.seeking = false;
        self.current = None;
        self.next = None;
        self.screen.borrow_mut().retire();
    }
}
