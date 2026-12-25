//! Playback: the clock, seeking, volume and the frame pump.

use super::*;

impl Stage {
    /// Play the clip for `length`, print the counters and quit.
    pub fn start_bench(&mut self, length: Duration) {
        self.bench = Some(Bench {
            length,
            started: None,
        });
    }

    /// Open the audio player for the tracks of the clip. The editor mix
    /// gives the gains, so the preview is what Save writes.
    pub(super) fn start_audio(&mut self) {
        let (Some(clip), Some(ed)) = (&self.clip, &self.editor) else {
            return;
        };
        let Load::Ready(facts) = &ed.facts else {
            return;
        };
        let titles: Vec<&str> = facts.audio.iter().map(|t| t.title.as_str()).collect();
        let picked = playback::select_tracks(&titles);
        if picked.is_empty() {
            return;
        }
        let streams = picked.iter().map(|&i| facts.audio[i].stream).collect();
        let player = Player::open(clip.path.clone(), streams, Vec::new(), self.position);
        player.set_volume(playback::volume_gain(
            f32::from(self.volume) / 100.0,
            self.muted,
        ));
        player.set_speed(self.speed());
        player.set_playing(self.playing && !self.waking);
        self.audio = Some(player);
        self.push_gains();
    }

    /// Send the gains of the editor to the audio player.
    pub(super) fn push_gains(&self) {
        let (Some(audio), Some(ed)) = (&self.audio, &self.editor) else {
            return;
        };
        let Load::Ready(facts) = &ed.facts else {
            return;
        };
        let titles: Vec<&str> = facts.audio.iter().map(|t| t.title.as_str()).collect();
        let gains = playback::select_tracks(&titles)
            .into_iter()
            .map(|i| ed.mix.get(i).map_or(1.0, |m| m.output_gain()))
            .collect();
        audio.set_gains(gains);
    }

    /// The range that playback stays in: only a real trim, not the whole
    /// clip.
    fn loop_range(&self) -> Option<Trim> {
        self.trim()
            .filter(|t| !t.is_full() && !t.length().is_zero())
    }

    /// Play a clip that just opened, from its first picture on.
    pub fn play_from_open(&mut self) {
        self.playing = self.decoder.is_some();
        self.waking = self.playing;
    }

    pub fn toggle_play(&mut self, cx: &mut Context<Self>) {
        self.wake_up();
        if self.decoder.is_none() || matches!(self.phase, Phase::Failed(_)) {
            return;
        }
        if self.playing {
            self.position = self.media_now();
            self.playing = false;
            self.clock = None;
        } else {
            let range = self.loop_range();
            if let Some(to) = play_from(range.as_ref(), self.position, self.duration(), self.ended)
            {
                self.seek_to(to);
            }
            self.playing = true;
            self.clock = Some((Instant::now(), self.position));
        }
        if let Some(audio) = &self.audio {
            audio.set_playing(self.playing && !self.waking);
        }
        cx.notify();
    }

    /// Loop inside the kept parts (or the whole clip without a trim).
    pub fn toggle_loop(&mut self, cx: &mut Context<Self>) {
        self.looping = !self.looping;
        cx.notify();
    }

    /// Set the saved volume and mute (the app calls it once at start).
    pub fn init_volume(&mut self, volume: u8, muted: bool, cx: &mut Context<Self>) {
        self.volume = volume.min(100);
        self.muted = muted;
        let slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(f32::from(self.volume))
        });
        self._volume_sub = Some(cx.subscribe(&slider, |this, _, ev: &SliderEvent, cx| {
            // The file is written when the drag ends.
            let (SliderEvent::Change(v) | SliderEvent::Release(v)) = ev;
            let commit = matches!(ev, SliderEvent::Release(_));
            this.set_volume(v.start().round() as u8, commit, cx);
        }));
        self.volume_slider = Some(slider);
        self.apply_volume();
        cx.notify();
    }

    /// The M key and the speaker button.
    pub fn toggle_volume_mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        self.apply_volume();
        cx.emit(StageEvent::Volume {
            volume: self.volume,
            muted: self.muted,
        });
        cx.notify();
    }

    /// A move of the volume slider unmutes. `commit` ends a drag and saves.
    fn set_volume(&mut self, volume: u8, commit: bool, cx: &mut Context<Self>) {
        self.volume = volume.min(100);
        if volume > 0 {
            self.muted = false;
        }
        self.apply_volume();
        if commit {
            cx.emit(StageEvent::Volume {
                volume: self.volume,
                muted: self.muted,
            });
        }
        cx.notify();
    }

    fn apply_volume(&self) {
        if let Some(audio) = &self.audio {
            audio.set_volume(playback::volume_gain(
                f32::from(self.volume) / 100.0,
                self.muted,
            ));
        }
    }

    /// The `,` and `.` keys: pause, then show the frame before or after.
    pub fn step_frame(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(frame) = self.info.map(|i| i.frame) else {
            return;
        };
        if self.playing {
            self.toggle_play(cx);
        }
        // From the frame on screen; while a seek runs, from its target.
        let from = match &self.current {
            Some(shown) if !self.seeking => shown.pts,
            _ => self.position,
        };
        let last = self.duration().saturating_sub(frame / 2);
        self.seek(edit::step(from, back, frame, last), cx);
    }

    /// The marker keys: the marker before or after the playhead, if any.
    pub fn jump_marker(&mut self, back: bool, cx: &mut Context<Self>) {
        let near = self.info.map_or(Duration::ZERO, |i| i.frame);
        // A playing clip runs on: a second press must still go back.
        let near = if back && self.playing {
            Duration::from_secs(1)
        } else {
            near
        };
        if let Some(to) = edit::marker_step(self.markers(), self.media_now(), back, near) {
            self.seek(to, cx);
        }
    }

    /// The Home and End keys: the first or the last frame.
    pub fn jump(&mut self, end: bool, cx: &mut Context<Self>) {
        let half = self.info.map_or(Duration::ZERO, |i| i.frame / 2);
        let to = if end {
            self.duration().saturating_sub(half)
        } else {
            Duration::ZERO
        };
        self.seek(to, cx);
    }

    /// Seek by `step` back or forward.
    pub fn seek_by(&mut self, back: bool, step: Duration, cx: &mut Context<Self>) {
        let to = edit::step(self.media_now(), back, step, self.duration());
        self.seek(to, cx);
    }

    pub fn seek(&mut self, to: Duration, cx: &mut Context<Self>) {
        self.seek_mode(to, false);
        cx.notify();
    }

    pub(super) fn seek_scrub(&mut self, to: Duration, cx: &mut Context<Self>) {
        self.seek_mode(to, true);
        cx.notify();
    }

    fn seek_to(&mut self, to: Duration) {
        self.seek_mode(to, false);
    }

    fn seek_mode(&mut self, to: Duration, scrub: bool) {
        self.wake_up();
        let Some(decoder) = &self.decoder else {
            return;
        };
        let to = to.min(self.duration());
        self.generation += 1;
        if scrub {
            decoder.seek_scrub(to, self.generation);
        } else {
            decoder.seek(to, self.generation);
        }
        if let Some(audio) = &self.audio {
            audio.seek(to);
        }
        self.seeking = true;
        self.ended = false;
        self.position = to;
        if self.playing {
            self.clock = Some((Instant::now(), to));
        }
        self.next = None;
    }

    /// Take decoder events and pick the frame to show now.
    pub(super) fn advance(&mut self) {
        if self.decoder.is_none() {
            return;
        }
        loop {
            let event = match self.next.take() {
                Some(frame) => DecoderEvent::Frame(frame),
                None => match self.decoder.as_ref().and_then(Decoder::try_next) {
                    Some(event) => event,
                    None => break,
                },
            };
            match event {
                DecoderEvent::Opened(info) => {
                    self.info = Some(info);
                    if let Some(ed) = self.editor.as_mut() {
                        ed.trim.get_or_insert(Trim::new(info.duration));
                    }
                    self.settle();
                }
                DecoderEvent::Failed(msg) => {
                    self.phase = Phase::Failed(msg);
                    self.playing = false;
                    break;
                }
                DecoderEvent::End(generation) => {
                    if generation == self.generation {
                        self.ended = true;
                        self.seeking = false;
                        self.waking = false;
                        // `reopen` found no frame at the old playhead.
                        if matches!(self.phase, Phase::Opening { .. }) && !self.position.is_zero() {
                            self.seek_to(Duration::ZERO);
                        }
                    }
                }
                DecoderEvent::Frame(frame) if frame.generation != self.generation => {}
                DecoderEvent::Frame(frame) => {
                    if self.seeking {
                        // The first frame after open or seek shows at once.
                        self.seeking = false;
                        self.waking = false;
                        self.phase = Phase::Ready;
                        // A drag shows the keyframe before its target: the
                        // playhead stays at the pointer, and the release
                        // seeks there.
                        if !self.dragging() {
                            self.position = frame.pts;
                        }
                        if self.playing {
                            self.clock = Some((Instant::now(), self.position));
                        }
                        self.show(frame);
                    } else if self.playing
                        && frame.pts <= self.media_now().saturating_add(EARLY_SHOW)
                    {
                        self.show(frame);
                    } else {
                        self.next = Some(frame);
                        break;
                    }
                }
            }
        }
        if self.playing {
            let now = self.media_now();
            self.position = now;
            if let Some(range) = self.loop_range() {
                // Play stops at the last Out (or loops); in multi-segment
                // mode it skips the gaps.
                if !self.seeking {
                    if range_finished(Some(&range), now) {
                        if self.looping {
                            self.seek_to(range.segments()[0].start);
                        } else {
                            self.position = range.end_max();
                            self.playing = false;
                            self.clock = None;
                        }
                    } else {
                        let next = range.wrap(now);
                        if next != now {
                            self.seek_to(next);
                        }
                    }
                }
            } else if self.ended && self.next.is_none() && now >= self.duration() {
                if self.looping {
                    self.seek_to(Duration::ZERO);
                } else {
                    self.playing = false;
                    self.clock = None;
                }
            }
        }
        if let Some(audio) = &self.audio {
            audio.set_playing(self.playing && !self.waking);
        }
    }

    pub(super) fn show(&mut self, frame: VideoFrame) {
        if self.current.replace(frame).is_some() && !self.current_drawn.get() {
            let mut stats = self.stats.get();
            stats.dropped += 1;
            self.stats.set(stats);
        }
        self.current_drawn.set(false);
    }

    /// Send the picture size on screen to the decoder, so it scales each
    /// frame to what the screen shows and not more.
    fn fit_decoder(&mut self, window: &Window) {
        let Some(decoder) = &self.decoder else {
            return;
        };
        let b = self.picture_bounds.get();
        let scale = window.scale_factor();
        let px = |v: Pixels| (v.as_f32() * scale).round().max(0.0) as u32;
        let (w, h) = (px(b.size.width), px(b.size.height));
        if w < 2 || h < 2 {
            return;
        }
        let want = (w.min(size::PICTURE_MAX_PX.0), h.min(size::PICTURE_MAX_PX.1));
        let (old_w, old_h) = self.picture_px;
        if want.0.abs_diff(old_w) > RESIZE_SLACK || want.1.abs_diff(old_h) > RESIZE_SLACK {
            self.picture_px = want;
            decoder.resize(want);
        }
    }

    /// Wake slightly before a frame's PTS and pick frames within this lead so
    /// main-thread wake jitter still lands before the next VSync.
    pub(super) fn frame_due(&self) -> Option<Duration> {
        if !self.playing || self.seeking {
            return None;
        }
        let next = self.next.as_ref()?;
        let now = self.media_now();
        let mut wait = next.pts.saturating_sub(now.saturating_add(EARLY_WAKE));
        // The end of a kept part can come before the next frame, when a still
        // screen gave few of them. The sound must stop there too.
        if let Some(range) = self.loop_range()
            && let Some(end) = range.segments().iter().map(|s| s.end).find(|e| *e > now)
        {
            wait = wait.min(end - now);
        }
        Some(wait.div_f32(self.speed()))
    }

    /// Take decoder events, free old images, size the decoder, count the
    /// bench.
    pub(super) fn pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.advance();
        self.release(window);
        self.fit_decoder(window);
        self.bench_tick(cx);
    }

    /// While the clip plays, opens or seeks: tick when the next video frame
    /// is due, or on the next display frame. One tick waits at a time; a
    /// newer timer replaces (cancels) the older one.
    pub(super) fn schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let running = self.decoder.is_some()
            && (self.playing || self.seeking || matches!(self.phase, Phase::Opening { .. }));
        if running || self.decoder.is_none() {
            self.rest = None;
        } else if self.rest.is_none() && self.phase == Phase::Ready {
            self.rest = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(REST_AFTER).await;
                let _ = this.update(cx, |s, cx| s.rest(cx));
            }));
        }
        let live = running || !self.screen.borrow().retired.is_empty();
        if !live || self.tick_queued {
            return;
        }
        match self.frame_due() {
            Some(wait) if !wait.is_zero() => {
                self.wake = Some(cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update_in(cx, |s, window, cx| s.tick(window, cx));
                }));
            }
            _ => {
                self.wake = None;
                self.tick_queued = true;
                let this = cx.entity().downgrade();
                window.on_next_frame(move |window, cx| {
                    let _ = this.update(cx, |s, cx| s.tick(window, cx));
                });
            }
        }
    }

    /// One playback step, outside drawing. It notifies only the live views
    /// that changed, so the rest of the stage is drawn from the last frame;
    /// the whole stage only when the step changed what it shows.
    pub(super) fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tick_queued = false;
        let (coarse, censor_sig) = (self.coarse(), self.active_censor_signature());
        self.pump(window, cx);
        if self.coarse() != coarse || self.active_censor_signature() != censor_sig {
            cx.notify();
        } else if self.current.is_some() && !self.current_drawn.get() {
            // Only a new picture draws, and a bar only when it moved a pixel
            // since the last one.
            let scale = window.scale_factor();
            let moved = |bar: &Cell<Bounds<Pixels>>| {
                let width = bar.get().size.width.as_f32() * scale;
                let px = |at| (edit::fraction(at, self.duration()) * width).round();
                px(self.position) != px(self.drawn_position)
            };
            let bars = (moved(&self.scrub_bounds), moved(&self.strip_bounds));
            self.drawn_position = self.position;
            for (view, part) in self.live.iter().zip(LivePart::ALL) {
                let changed = match part {
                    LivePart::Picture | LivePart::Time => true,
                    LivePart::Scrubber => bars.0,
                    LivePart::StripPlayhead | LivePart::RulerPlayhead => bars.1,
                };
                if changed {
                    view.update(cx, |_, cx| cx.notify());
                }
            }
        }
        self.schedule(window, cx);
    }

    /// Remove textures two ticks after they left the screen, so a frame in
    /// flight never loses its texture.
    pub(super) fn release(&mut self, window: &mut Window) {
        let mut screen = self.screen.borrow_mut();
        for entry in &mut screen.retired {
            entry.1 += 1;
        }
        let (old, keep): (Vec<_>, Vec<_>) = screen.retired.drain(..).partition(|(_, age)| *age > 2);
        screen.retired = keep;
        for (texture, _) in old {
            match texture {
                Retired::Bgra(texture) => window.remove_dynamic_texture(texture),
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                Retired::Gpu(_) => {}
            }
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        screen.drop_lost();
    }

    fn bench_tick(&mut self, cx: &mut Context<Self>) {
        let Some(bench) = &mut self.bench else {
            return;
        };
        if let Phase::Failed(err) = &self.phase {
            eprintln!("bench: failed: {err}");
            self.bench = None;
            cx.quit();
            return;
        }
        if self.phase != Phase::Ready {
            return;
        }
        let Some((start, cpu0, vsync0)) = bench.started else {
            bench.started = Some((
                Instant::now(),
                cpu_seconds(),
                nyxov_core::logger::extra_trace_hits(),
            ));
            self.stats.set(PlayStats::default());
            return;
        };
        let wall = start.elapsed();
        if wall < bench.length && self.playing {
            return;
        }
        let cpu = cpu_seconds() - cpu0;
        let vsync_fallbacks = nyxov_core::logger::extra_trace_hits().saturating_sub(vsync0);
        let secs = wall.as_secs_f64();
        let stats = self.stats.get();
        let fps = stats.presented as f64 / secs;
        let decoder = self
            .info
            .and_then(|i| i.hw)
            .map_or("CPU", media::HwDecode::label);
        let (w, h) = self
            .current
            .as_ref()
            .map_or((0, 0), |f| (f.picture.width, f.picture.height));
        println!(
            "bench: {secs:.1} s, presented {} ({fps:.1} fps), dropped {}, cpu {:.1} % of one core, \
             decoder {decoder}, picture {w}x{h}, vsync_fallbacks {vsync_fallbacks}",
            stats.presented,
            stats.dropped,
            cpu / secs * 100.0
        );
        self.bench = None;
        cx.quit();
    }
}
