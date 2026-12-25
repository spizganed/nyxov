//! The video encode thread: pacing, the encoder and the frame loop.

use super::*;

/// A repeat waits this many frame periods after the start of its slot, so
/// a late new frame can still take the slot.
const REPEAT_GRACE_SLOTS: u64 = 4;

/// The longest wait for the acquire point of a DMA-BUF, in ms.
#[cfg(target_os = "linux")]
pub(super) const ACQUIRE_WAIT_MS: u64 = 20;

/// The most slots that one catch-up fills with repeats, in seconds of
/// frames. After a longer stall (a suspend) the older slots stay empty.
const MAX_CATCH_UP_SECONDS: u64 = 1;

/// The video encoder and the buffer that takes its packets.
pub(super) struct VideoSink<'a> {
    pub(super) candidates: &'a [nyxov_encode::Candidate],
    pub(super) fps: u32,
    pub(super) max_resolution: Option<(u32, u32)>,
    pub(super) encoder: Option<Encoder>,
    pub(super) handle: &'a BufferHandle,
    pub(super) err_log: RateLog,
    /// Encode errors in a row since the last good frame.
    pub(super) fail_run: u32,
    /// Size of the captured frame that set the size of the encoder. Frames
    /// of another size are scaled to it.
    pub(super) source: Option<(u32, u32)>,
    /// End of the video in the buffer, in packet time.
    pub(super) end: i64,
}

/// A larger picture opens the encoder again while less than this much video
/// (packet time) would be lost.
const REOPEN_LOSS_MAX: i64 = 2 * nyxov_encode::TIME_BASE_DEN as i64;

/// Seconds of nothing but encode errors before the pipeline fails and the
/// buffer starts it again with a backoff. A GPU that fell off the bus
/// (NVIDIA Xid 79) failed every frame for hours before (2026-12-18).
const ENCODE_FAIL_SECONDS: u32 = 5;

/// True when `run` encode errors in a row at `fps` cover
/// `ENCODE_FAIL_SECONDS`. Pure.
pub(super) fn encoder_is_stuck(run: u32, fps: u32) -> bool {
    run >= ENCODE_FAIL_SECONDS * fps.max(1)
}

/// The result of one encode.
enum Encoded {
    Done,
    /// The encoder failed on this frame.
    Dropped,
    /// The encoder never takes this frame, but the next one.
    FrameRefused,
    /// The encoder cannot take GPU frames. The capture must go to SHM.
    GpuRejected,
    /// No encoder opens. The pipeline stops.
    Fatal,
}

impl VideoSink<'_> {
    /// The size of the captured frame that comes next. `true` when this
    /// frame sets the size of the encoder: no encoder is open, the picture
    /// turned between landscape and portrait, or it grew and almost no
    /// video would be lost (see `REOPEN_LOSS_MAX`), so the encoder closes
    /// here. Else the frame is
    /// scaled to the open encoder, and the buffer goes on.
    fn take_size(&mut self, size: (u32, u32)) -> bool {
        if self.source == Some(size) {
            return false;
        }
        if self.encoder.is_some() {
            let area = |(w, h): (u32, u32)| {
                let (w, h) = self
                    .max_resolution
                    .map_or((w, h), |(mw, mh)| nyxov_core::cap_resolution(w, h, mw, mh));
                u64::from(w) * u64::from(h)
            };
            let buffer = &self.handle.buffer;
            // Video that no clip of the whole buffer holds.
            let unsaved = buffer
                .duration()
                .min(self.end - self.handle.saved_to.load(Ordering::Relaxed));
            // Landscape scaled to portrait is unusable, so that always opens
            // the encoder again.
            let turned = self
                .source
                .is_some_and(|s| (s.0 >= s.1) != (size.0 >= size.1));
            if !turned
                && (self.source.is_some_and(|s| area(size) <= area(s))
                    || unsaved >= REOPEN_LOSS_MAX
                    || buffer.has_tap())
            {
                return false;
            }
            log::info!(
                "video: the picture grew or turned to {}x{}; encoder opens again",
                size.0,
                size.1
            );
            self.reset();
        }
        self.source = Some(size);
        true
    }

    /// Encodes one frame. Opens the encoder on the first frame, and again
    /// when the frame kind changes.
    fn encode(&mut self, input: Input<'_>) -> Encoded {
        let (width, height) = input.size();
        if self
            .encoder
            .as_ref()
            .is_some_and(|e| e.is_gpu() != input.is_gpu())
        {
            // The capture changed between DMA-BUF and SHM. The streams of
            // the two encoders do not fit together.
            log::info!("video: frame kind changed; encoder opens again");
            self.reset();
        }
        if self.encoder.is_none() {
            let fps = self.fps;
            let (out_w, out_h) = match (&input, self.max_resolution) {
                (Input::Cpu(..), Some((mw, mh))) => {
                    nyxov_core::cap_resolution(width, height, mw, mh)
                }
                (Input::Cpu(..), None) if width >= 2 && height >= 2 => (width & !1, height & !1),
                _ => (width, height),
            };
            let opened = match &input {
                Input::Cpu(vf, _) => Encoder::open_scaled(
                    self.candidates,
                    vf.format,
                    width,
                    height,
                    out_w,
                    out_h,
                    fps,
                ),
                Input::Gpu(g) => Encoder::open_gpu(self.candidates, g, fps),
            };
            match opened {
                Ok(e) => {
                    let size = if (out_w, out_h) != (width, height) {
                        format!("{width}x{height} -> {out_w}x{out_h}")
                    } else {
                        format!("{out_w}x{out_h}")
                    };
                    log::info!(
                        "video: {} {size} @ {fps}{}",
                        e.candidate().encoder,
                        if e.is_gpu() { " (GPU frames)" } else { "" }
                    );
                    nyxov_core::logger::startup_mark("encoder open");
                    nyxov_core::debug::vram_step("encoder");
                    lock(&self.handle.streams)[0] = Some(e.stream_params().clone());
                    self.encoder = Some(e);
                }
                Err(e) if input.is_gpu() => {
                    log::error!("video: GPU frames: {e}; capture uses SHM");
                    return Encoded::GpuRejected;
                }
                Err(e) => {
                    log::error!("video: {e}");
                    // Only clear cached caps on permanent missing/unsupported
                    // errors; transient errors (NVENC session limit, busy, OOM)
                    // should not wipe valid capabilities.
                    if matches!(e, nyxov_encode::EncodeError::EncoderUnsupported(_)) {
                        nyxov_encode::forget_cached();
                    }
                    return Encoded::Fatal;
                }
            }
        }
        let enc = self.encoder.as_mut().expect("encoder is open");
        let encoded = match input {
            Input::Cpu(vf, owner) => enc.encode_shared(&vf, owner.as_ref()),
            Input::Gpu(g) => enc.encode_gpu(g),
        };
        match encoded {
            Ok(packets) => {
                self.fail_run = 0;
                // The AV1 crop is known only after the first packet.
                if let Some(p) = enc.take_changed_params() {
                    lock(&self.handle.streams)[0] = Some(p);
                }
                for p in packets {
                    self.end = self.end.max(p.pts + p.duration);
                    self.handle.buffer.push(p);
                }
            }
            Err(nyxov_encode::EncodeError::BadFrame(m)) => {
                // The importer has a new device or format.
                log::info!("video: {m}; encoder opens again");
                self.reset();
            }
            Err(nyxov_encode::EncodeError::TenBit(m)) => {
                log::info!("video: no 10-bit input ({m}); GL makes 8 bits from now on");
                self.reset();
                return Encoded::FrameRefused;
            }
            Err(e) => {
                self.err_log
                    .log(|n| log::warn!("video: encode: {e} (+{n} more)"));
                self.fail_run += 1;
                if encoder_is_stuck(self.fail_run, self.fps) {
                    log::error!(
                        "video: every frame failed for {ENCODE_FAIL_SECONDS} s ({e}); the pipeline starts again"
                    );
                    return Encoded::Fatal;
                }
                return Encoded::Dropped;
            }
        }
        Encoded::Done
    }

    /// Closes the encoder. Old packets do not fit the stream parameters of
    /// the next encoder, so the buffer starts again.
    fn reset(&mut self) {
        self.handle.buffer.clear();
        lock(&self.handle.streams)[0] = None;
        self.encoder = None;
    }
}

/// The frame that went to the encoder last. A slot with no new frame
/// encodes it again.
pub(super) enum Held {
    #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
    Gpu(GpuFrame),
    /// An SHM frame.
    Cpu(CapturedFrame),
}

/// A captured buffer that the GPU may still read. The fields drop in this
/// order: the read ends, then the buffer goes back to the producer.
#[cfg(target_os = "linux")]
struct InFlight {
    _read: PendingRead,
    _frame: CapturedFrame,
}

/// The video encode thread state.
///
/// The output has a constant frame rate: one frame in each slot of
/// `FramePacer`. A new frame takes its slot; a frame for a slot that has a
/// frame is dropped before the import. A slot that gets no new frame (a
/// static screen: the compositor sends no frames) encodes the last frame
/// again, `REPEAT_GRACE_SLOTS` periods after the slot starts. Thus the
/// packet count, the clip duration and the frame rate in the file agree.
pub(super) struct VideoLoop<'a> {
    pub(super) sink: VideoSink<'a>,
    #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
    pub(super) importer: Option<Importer>,
    #[cfg(target_os = "linux")]
    pub(super) vendor: nyxov_core::profile::Vendor,
    #[cfg(target_os = "linux")]
    pub(super) importer_device: Option<u64>,
    pub(super) flags: &'a Flags,
    pub(super) capture: Option<&'a Mutex<CaptureSource>>,
    pub(super) pacer: FramePacer,
    /// Gets the pacer once a frame keeps its slot for good.
    pub(super) gate: Option<PaceGate>,
    pub(super) held: Option<Held>,
    /// Slot of the last encoded frame, new or repeated.
    pub(super) out_slot: Option<u64>,
    /// Capture time and arrival time of the last new frame. They map the
    /// frame clock to `Instant`.
    pub(super) clock: Option<(u64, Instant)>,
    pub(super) scratch: Vec<u8>,
    #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
    pub(super) import_streak: u32,
    pub(super) err_log: RateLog,
    pub(super) late_log: RateLog,
}

impl VideoLoop<'_> {
    /// The frame clock now, as the last new frame tells it.
    fn frame_clock_now(&self) -> Option<u64> {
        let (pts, at) = self.clock?;
        Some(pts.saturating_add(at.elapsed().as_nanos() as u64))
    }

    /// How long to wait for a new frame before the next repeat is due.
    pub(super) fn wait(&self) -> Duration {
        const IDLE: Duration = Duration::from_millis(200);
        let (Some(out), Some(now), Some(_)) = (self.out_slot, self.frame_clock_now(), &self.held)
        else {
            return IDLE;
        };
        let due = self.pacer.slot_ns(out + 1) + REPEAT_GRACE_SLOTS * self.pacer.period_ns();
        Duration::from_nanos(due.saturating_sub(now)).min(IDLE)
    }

    /// Takes a new frame. Returns `false` when the pipeline must stop.
    pub(super) fn on_frame(&mut self, frame: CapturedFrame) -> bool {
        // Before the acquire wait: the wait must not move the frame clock.
        let (pts, arrived) = (frame.pts_ns, Instant::now());
        #[cfg(target_os = "linux")]
        let pacer_before = self.pacer.clone();
        let Some(slot) = self.pacer.accept(frame.pts_ns) else {
            return true;
        };
        if let Some(out) = self.out_slot.filter(|&o| slot <= o) {
            // A repeat took the slot: the frame came too late.
            self.flags.pacer_late.fetch_add(1, Ordering::Relaxed);
            let late = self.frame_clock_now().unwrap_or(pts);
            let late_ms = late.saturating_sub(self.pacer.slot_ns(slot)) / 1_000_000;
            self.late_log.log(|n| {
                log::debug!(
                    "video: late frame: slot {slot} arrived {late_ms} ms after its start, \
                     slot {out} is encoded (+{n} more)"
                )
            });
            return true;
        }
        // The producer may still write into the buffer. A buffer that is
        // not ready in time goes back (and is released) unread, and gives
        // its slot back, so the next buffer can take it.
        #[cfg(target_os = "linux")]
        if let FrameData::DmaBuf {
            acquire: Some(a), ..
        } = &frame.data
            && let Err(e) = a.wait(ACQUIRE_WAIT_MS)
        {
            log::debug!("video: DMA-BUF acquire point not signaled: errno {e}");
            self.flags.acquire_timeout.fetch_add(1, Ordering::Relaxed);
            self.pacer = pacer_before;
            return true;
        }
        if let Some(g) = &self.gate {
            g.commit(&self.pacer);
        }
        if self.sink.take_size((frame.width, frame.height)) {
            // A repeat of the old frame would open the encoder at its size.
            self.held = None;
            if let Some(i) = &mut self.importer {
                i.follow_size();
            }
        }
        #[cfg(target_os = "linux")]
        let mut in_flight = None;
        #[cfg(target_os = "linux")]
        let held = if matches!(frame.data, FrameData::DmaBuf { .. }) {
            // Re-open the VA-API importer on the capture GPU's DRM render node
            // if PipeWire reported one during stream negotiation.
            if self.importer.is_some()
                && matches!(
                    self.vendor,
                    nyxov_core::profile::Vendor::Amd | nyxov_core::profile::Vendor::Intel
                )
                && nyxov_encode::gpu::render_gpu().is_none()
                && let Some(dev) = self.capture.and_then(|c| lock(c).drm_device())
                && self.importer_device != Some(dev)
            {
                self.importer_device = Some(dev);
                match Importer::open_on(self.vendor, Some(dev)) {
                    Ok(mut next) => {
                        next.set_max_resolution(self.sink.max_resolution);
                        log::info!("DMA-BUF import: switched to capture DRM device {dev:#x}");
                        self.importer = Some(next);
                    }
                    Err(e) => {
                        log::warn!(
                            "DMA-BUF import: cannot open {:?} importer on DRM device {dev:#x}: {e}; keeping current node",
                            self.vendor
                        );
                    }
                }
            }
            let slot_pts = i64::try_from(self.pacer.slot_ns(slot)).unwrap_or(i64::MAX);
            // The encoder gets the frame before the wait for the GPU: the
            // game then loses less (NVIDIA, GL path). But the producer has few
            // buffers (KWin: 3), and an encoder open or a row of repeats takes
            // long, so the buffer goes back before those.
            let defer = self.sink.encoder.is_some() && self.out_slot.is_some_and(|o| o + 1 == slot);
            let gpu = import_dmabuf(
                &frame,
                slot_pts,
                self.importer.as_mut(),
                self.flags,
                self.capture,
                &mut self.err_log,
                &mut self.import_streak,
                defer,
            );
            match gpu {
                Some((g, read)) => {
                    // No pending read: the buffer goes back at once.
                    in_flight = read.map(|r| InFlight {
                        _read: r,
                        _frame: frame,
                    });
                    Held::Gpu(g)
                }
                None => return true,
            }
        } else {
            Held::Cpu(frame)
        };
        #[cfg(target_os = "windows")]
        let held = if matches!(frame.data, FrameData::D3d11 { .. }) {
            let slot_pts = i64::try_from(self.pacer.slot_ns(slot)).unwrap_or(i64::MAX);
            let gpu = import_d3d11(
                frame,
                slot_pts,
                self.importer.as_mut(),
                self.flags,
                self.capture,
                &mut self.err_log,
                &mut self.import_streak,
            );
            match gpu {
                Some(g) => Held::Gpu(g),
                None => return true,
            }
        } else {
            Held::Cpu(frame)
        };
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        let held = Held::Cpu(frame);
        // Slots between the last frame and this one repeat the last frame.
        if let Some(out) = self.out_slot {
            let from = (out + 1).max(slot.saturating_sub(self.max_catch_up()));
            for s in from..slot {
                if !self.emit(s) {
                    return false;
                }
            }
        }
        self.clock = Some((pts, arrived));
        self.held = Some(held);
        let go_on = self.emit(slot);
        #[cfg(target_os = "linux")]
        drop(in_flight);
        go_on
    }

    /// Takes the next frame, or encodes the repeats that are due. Returns
    /// `None` when the capture closed the channel, `Some(false)` when the
    /// pipeline must stop.
    pub(super) fn step(&mut self, rx: &FrameRx<CapturedFrame>) -> Option<bool> {
        match rx.recv_timeout(self.wait()) {
            Ok(f) => {
                if !self.on_frame(f) {
                    return Some(false);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return None,
        }
        // A frame in the channel arrived before its repeat was due: a slow
        // frame (the first import and the encoder open take ~100 ms) held
        // it up. It takes its slot first, else the repeat takes the slot
        // and the frame comes too late.
        Some(!rx.is_empty() || self.repeat_due())
    }

    fn max_catch_up(&self) -> u64 {
        MAX_CATCH_UP_SECONDS * u64::from(self.pacer.fps())
    }

    /// Encodes the repeats that are due. Returns `false` when the pipeline
    /// must stop.
    pub(super) fn repeat_due(&mut self) -> bool {
        let (Some(out), Some(now), Some(_)) = (self.out_slot, self.frame_clock_now(), &self.held)
        else {
            return true;
        };
        let due = now.saturating_sub(REPEAT_GRACE_SLOTS * self.pacer.period_ns());
        let target = self.pacer.slot_at(due);
        if target <= out {
            return true;
        }
        let from = (out + 1).max((target + 1).saturating_sub(self.max_catch_up()));
        (from..=target).all(|s| self.emit(s))
    }

    /// Encodes the held frame in `slot`. Returns `false` when the pipeline
    /// must stop.
    fn emit(&mut self, slot: u64) -> bool {
        let pts = i64::try_from(self.pacer.slot_ns(slot)).unwrap_or(i64::MAX);
        let input = match &self.held {
            None => return true,
            Some(Held::Gpu(g)) => match g.new_ref(pts) {
                Ok(g) => Input::Gpu(g),
                Err(e) => {
                    self.flags.encoder_err.fetch_add(1, Ordering::Relaxed);
                    self.err_log
                        .log(|n| log::warn!("video: frame skipped: {e} (+{n} more)"));
                    // The next try is one slot later, not at once.
                    self.out_slot = Some(slot);
                    return true;
                }
            },
            Some(Held::Cpu(f)) => match to_video_frame(f, &mut self.scratch) {
                Ok(mut v) => {
                    v.pts_ns = pts;
                    let owner = match &f.data {
                        FrameData::Shm { bytes, .. } => Some(Arc::clone(bytes)),
                        #[cfg(target_os = "linux")]
                        FrameData::DmaBuf { .. } => None,
                        #[cfg(windows)]
                        FrameData::D3d11 { .. } => None,
                    };
                    Input::Cpu(v, owner)
                }
                Err(e) => {
                    self.flags.encoder_err.fetch_add(1, Ordering::Relaxed);
                    self.err_log
                        .log(|n| log::warn!("video: frame skipped: {e:?} (+{n} more)"));
                    self.held = None;
                    return true;
                }
            },
        };
        self.out_slot = Some(slot);
        match self.sink.encode(input) {
            Encoded::Done => true,
            Encoded::Dropped => {
                self.flags.encoder_err.fetch_add(1, Ordering::Relaxed);
                true
            }
            Encoded::FrameRefused => {
                self.held = None;
                true
            }
            Encoded::GpuRejected => {
                // The encoder cannot take the imported frames. The capture
                // goes back to SHM.
                self.importer = None;
                self.held = None;
                if let Some(c) = self.capture {
                    lock(c).report_dmabuf_failure(None);
                }
                true
            }
            Encoded::Fatal => {
                self.flags.failed.store(true, Ordering::Relaxed);
                false
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn video_loop(
    rx: &FrameRx<CapturedFrame>,
    candidates: &[nyxov_encode::Candidate],
    fps: u32,
    max_resolution: Option<(u32, u32)>,
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    vendor: nyxov_core::profile::Vendor,
    importer: Option<Importer>,
    handle: &BufferHandle,
    flags: &Flags,
    capture: Option<&Mutex<CaptureSource>>,
) {
    nyxov_core::debug::set_thread_priority("encode");
    let mut vl = VideoLoop {
        sink: VideoSink {
            candidates,
            fps,
            max_resolution,
            encoder: None,
            handle,
            err_log: RateLog::new(Duration::from_secs(5)),
            fail_run: 0,
            source: None,
            end: 0,
        },
        importer,
        #[cfg(target_os = "linux")]
        vendor,
        #[cfg(target_os = "linux")]
        importer_device: capture.and_then(|c| lock(c).drm_device()),
        flags,
        capture,
        pacer: FramePacer::new(fps),
        gate: capture.and_then(|c| lock(c).pace_gate()),
        held: None,
        out_slot: None,
        clock: None,
        scratch: Vec::new(),
        import_streak: 0,
        err_log: RateLog::new(Duration::from_secs(5)),
        late_log: RateLog::new(Duration::from_secs(5)),
    };
    // A gate of an earlier consumer must not drop frames for this one.
    if let Some(g) = &vl.gate {
        g.commit(&vl.pacer);
    }
    let mut last_trim = Instant::now();
    let (mut logged_drops, mut last_drop_log) = ([0; 6], Instant::now());
    while !flags.stop.load(Ordering::Relaxed) {
        flags.beat.fetch_add(1, Ordering::Relaxed);
        if last_trim.elapsed() >= TRIM_PERIOD {
            trim_heap();
            last_trim = Instant::now();
        }
        if last_drop_log.elapsed() >= DROP_LOG_PERIOD {
            // Idle-screen-tolerant capture liveness check: static screens
            // legitimately send no frames, so only fail when the backend
            // thread actually stopped running.
            if let Some(c) = capture {
                let g = lock(c);
                if !g.is_running() && !flags.stop.load(Ordering::Relaxed) {
                    let cause = g.take_error();
                    drop(g);
                    if cause.as_ref().is_some_and(ended_by_user) {
                        flags.share_ended.store(true, Ordering::Relaxed);
                    }
                    let cause = cause
                        .map_or_else(|| "capture thread exited".to_string(), |e| e.to_string());
                    log::error!("video: capture stopped (backend not running): {cause}");
                    flags.failed.store(true, Ordering::Relaxed);
                    return;
                }
            }
            let now = drop_counts(flags, capture);
            if let Some(r) = drop_report(&logged_drops, &now) {
                log::warn!(
                    "video: frames dropped in the last {} s: {r}",
                    DROP_LOG_PERIOD.as_secs()
                );
            }
            (logged_drops, last_drop_log) = (now, Instant::now());
        }
        match vl.step(rx) {
            Some(true) => {}
            Some(false) => return,
            None => {
                if !flags.stop.load(Ordering::Relaxed) {
                    let cause = capture.and_then(|c| lock(c).take_error());
                    if cause.as_ref().is_some_and(ended_by_user) {
                        flags.share_ended.store(true, Ordering::Relaxed);
                    }
                    let cause =
                        cause.map_or_else(|| "source closed".to_string(), |e| e.to_string());
                    log::error!("video: capture stopped: {cause}");
                    flags.failed.store(true, Ordering::Relaxed);
                }
                return;
            }
        }
    }
}
