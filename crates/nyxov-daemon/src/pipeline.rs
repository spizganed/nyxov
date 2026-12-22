//! The capture, encode and buffer pipeline.
//!
//! Threads:
//! - video source: `CaptureSource` (or the synthetic pattern) sends
//!   frames over a bounded channel. When the channel is full, the source
//!   drops the frame and counts it, so capture never blocks.
//! - video encode: paces the frames to the target frame rate (see
//!   `VideoLoop`), converts each frame, opens the encoder on the first
//!   frame (and again when the size or the frame kind changes), pushes
//!   packets to the `ReplayBuffer` (stream 0). A DMA-BUF frame goes to the
//!   GPU importer. The encoder then takes GPU frames. With no importer,
//!   the capture offers SHM only.
//! - audio source: PipeWire (`AudioCapture`) or synthetic sine tones. The
//!   `nyxov-audio` thread starts the PipeWire capture again after a failed
//!   start or a lost connection, with a growing delay.
//! - audio encode: mixes the chunks into 20 ms blocks per track and
//!   pushes Opus packets to the same buffer (streams 1..). A track that
//!   stays silent reuses one silent packet and does not encode.
//!
//! Each thread holds an [`ExitGuard`]: a thread that ends before the stop
//! (an error or a panic) marks the pipeline as failed, and the daemon
//! starts a new one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver as FrameRx, RecvTimeoutError, Sender as FrameTx, TrySendError};
use nyxov_audio::{AudioCapture, AudioChunk, Mixer, RoutingRules, Track};
pub use nyxov_capture::Cancel;
#[cfg(target_os = "linux")]
use nyxov_capture::DmaBufFormats;
use nyxov_capture::frame::{drm, monotonic_ns};
#[cfg(target_os = "linux")]
use nyxov_capture::x11::X11Capture;
use nyxov_capture::{
    CaptureConfig, CaptureError, CaptureSource, CapturedFrame, FrameData, FramePacer, PaceGate,
};
use nyxov_core::{BufferStorage, GpuProfile};
use nyxov_encode::{
    AudioEncoder, BackendPreference, EncodedPacket, Encoder, GpuFrame, Importer, ReplayBuffer,
    Snapshot, StoredPacket, StreamParams, VideoFrame, candidates,
};

use crate::backoff::Backoff;
#[cfg(target_os = "linux")]
use crate::convert::to_dmabuf;
use crate::convert::to_video_frame;
use crate::monitor::MonitorSelect;

/// Frames that wait for the encoder. More frames are dropped.
const VIDEO_QUEUE: usize = 3;
/// Audio chunks that wait for the mixer.
const AUDIO_QUEUE: usize = 256;
/// How long the mixer waits for late chunks.
const MIX_LATENCY_NS: i64 = 100_000_000;

/// Size and rate of the synthetic test pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntheticVideo {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for SyntheticVideo {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
        }
    }
}

/// Where frames and audio come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Screen capture and PipeWire audio.
    Capture,
    /// A moving test pattern and sine tones (development).
    Synthetic(SyntheticVideo),
}

/// Everything the pipeline needs to start.
#[derive(Debug, Clone)]
pub struct PipelineSpec {
    pub profile: GpuProfile,
    pub preference: BackendPreference,
    pub buffer_seconds: u32,
    pub buffer_storage: BufferStorage,
    pub routing: RoutingRules,
    pub mic_noise_suppression: bool,
    pub audio_bitrate: u32,
    pub source: Source,
    /// X11 monitor selection from `capture.monitor`. Ignored on Wayland.
    pub monitor: MonitorSelect,
}

/// Why a pipeline did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// The user cancelled the portal dialog. A retry would ask again.
    Cancelled(String),
    Failed(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Cancelled(m) | Self::Failed(m)) = self;
        f.write_str(m)
    }
}

impl From<String> for StartError {
    fn from(m: String) -> Self {
        Self::Failed(m)
    }
}

impl From<CaptureError> for StartError {
    fn from(e: CaptureError) -> Self {
        // `ashpd` words a closed dialog as "Portal request was cancelled".
        match &e {
            CaptureError::Portal(m) if m.contains("was cancelled") => {
                Self::Cancelled(e.to_string())
            }
            CaptureError::NoStream | CaptureError::ShareEnded => Self::Cancelled(e.to_string()),
            _ => Self::Failed(e.to_string()),
        }
    }
}

/// Logs at most once in each period and counts the rest.
pub struct RateLog {
    period: Duration,
    last: Option<Instant>,
    suppressed: u64,
}

impl RateLog {
    pub fn new(period: Duration) -> Self {
        Self {
            period,
            last: None,
            suppressed: 0,
        }
    }

    /// Calls `f` with the count of suppressed events if the period passed.
    pub fn log(&mut self, f: impl FnOnce(u64)) {
        let now = Instant::now();
        if self
            .last
            .is_none_or(|l| now.duration_since(l) >= self.period)
        {
            f(self.suppressed);
            self.last = Some(now);
            self.suppressed = 0;
        } else {
            self.suppressed += 1;
        }
    }
}

/// The buffer and the stream list of a pipeline.
#[derive(Clone)]
pub struct BufferHandle {
    pub buffer: Arc<ReplayBuffer>,
    /// Index 0 is video (empty until the first frame), then audio tracks.
    streams: Arc<Mutex<Vec<Option<StreamParams>>>>,
    /// Pts of the last audible packet of each stream; `i64::MAX` for the
    /// fixed streams, so only dynamic tracks are left out when silent.
    audible: Arc<Mutex<Vec<i64>>>,
    /// Recent loudness (mean square, smoothed over about a second) of
    /// each stream. Only dynamic app tracks update it.
    levels: Arc<Mutex<Vec<f32>>>,
    /// The last field, so it drops after `buffer`.
    _trim: Arc<TrimOnDrop>,
}

/// Gives the free heap memory back to the system when the last handle of
/// a buffer drops (see [`trim_heap`]).
struct TrimOnDrop;

impl Drop for TrimOnDrop {
    fn drop(&mut self) {
        trim_heap();
    }
}

/// How often the video thread gives free heap memory back to the system.
const TRIM_PERIOD: Duration = Duration::from_secs(10);

/// Gives the free pages of all malloc arenas back to the system.
///
/// The encode threads allocate the packets in their malloc arenas, and the
/// buffer frees the oldest packets as new ones come. glibc keeps freed
/// pages resident, and the holes between live packets of other sizes
/// stay. Thus RSS rises above the live data by a varying amount. After a
/// restart (a pause and a resume) the kept old buffer and the new buffer
/// live together for some seconds, and RSS stays at that peak. A trim
/// after each buffer drop and every `TRIM_PERIOD` keeps RSS at the live
/// data.
fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only releases free heap pages.
    unsafe {
        libc::malloc_trim(0);
    }
}

impl BufferHandle {
    pub(crate) fn new(buffer: Arc<ReplayBuffer>, streams: Vec<Option<StreamParams>>) -> Self {
        Self {
            buffer,
            audible: Arc::new(Mutex::new(vec![i64::MAX; streams.len()])),
            levels: Arc::new(Mutex::new(vec![0.0; streams.len()])),
            streams: Arc::new(Mutex::new(streams)),
            _trim: Arc::new(TrimOnDrop),
        }
    }

    /// True once the buffer holds a packet.
    pub fn has_output(&self) -> bool {
        !self.buffer.is_empty()
    }

    /// A copy of the buffer and its stream list, or `None` before the
    /// video encoder opened. Dynamic audio tracks with no audible packet in
    /// the clip window are pruned and stream indices remapped cleanly.
    pub fn snapshot(&self) -> Option<(Snapshot, Vec<StreamParams>)> {
        // Snapshot packets FIRST, then lock `streams`: `audio_loop` always
        // pushes a new dynamic `StreamParams` before pushing packets with
        // that `stream_index`, so every packet in `snap` is guaranteed to
        // have a matching entry in `streams`.
        let mut snap = self.buffer.snapshot();
        if snap.packets.is_empty() {
            return None;
        }
        let streams: Vec<StreamParams> =
            lock(&self.streams).iter().cloned().collect::<Option<_>>()?;
        if streams.is_empty() {
            return Some((snap, streams));
        }
        let mut present = vec![false; streams.len()];
        if let Some(video) = present.first_mut() {
            *video = true;
        }
        let start = snap.packets.iter().map(|p| p.pts).min().unwrap_or(0);
        let audible = lock(&self.audible);
        for p in &snap.packets {
            if let Some(slot) = present.get_mut(p.stream_index)
                && audible.get(p.stream_index).is_none_or(|&t| t >= start)
            {
                *slot = true;
            }
        }
        drop(audible);
        let mut remap = vec![0usize; streams.len()];
        let mut kept = Vec::with_capacity(streams.len());
        for (old, (sp, &keep)) in streams.into_iter().zip(&present).enumerate() {
            if keep {
                remap[old] = kept.len();
                kept.push(sp);
            }
        }
        if kept.len() < present.len() {
            log::info!(
                "clip: {} silent audio track(s) left out",
                present.len() - kept.len()
            );
        }
        snap.packets
            .retain(|p| present.get(p.stream_index).is_some_and(|&keep| keep));
        for p in &mut snap.packets {
            p.stream_index = remap[p.stream_index];
        }
        trim_end(&mut snap.packets);
        Some((snap, kept))
    }

    /// The title of the loudest app track that played in about the last
    /// second, if any. The game fallback when no focused window is known.
    pub fn loudest_app(&self) -> Option<String> {
        /// Mean square of about -60 dBFS.
        const AUDIBLE: f32 = 1e-6;
        let levels = lock(&self.levels).clone();
        let streams = lock(&self.streams);
        levels
            .iter()
            .enumerate()
            .filter(|(_, l)| **l > AUDIBLE)
            .max_by(|a, b| a.1.total_cmp(b.1))
            .and_then(|(i, _)| streams.get(i)?.as_ref()?.title.clone())
    }

    /// The stream list (index 0 video, then audio) once the video encoder
    /// opened, else `None`.
    pub fn stream_list(&self) -> Option<Vec<StreamParams>> {
        lock(&self.streams).iter().cloned().collect()
    }

    /// Seconds of content in the buffer.
    pub fn seconds(&self) -> u32 {
        u32::try_from(self.buffer.duration() / 1_000_000).unwrap_or(u32::MAX)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Shared flags of the pipeline threads.
#[derive(Default)]
struct Flags {
    stop: AtomicBool,
    /// A thread stopped by itself (capture or encoder error, panic).
    failed: AtomicBool,
    /// The user stopped the screen share. A new start would ask again.
    share_ended: AtomicBool,
    /// Frames dropped before the encoder, by cause (see [`DROP_CAUSES`]).
    /// The capture backend counts its own drops.
    acquire_timeout: AtomicU64,
    channel_full: AtomicU64,
    pacer_late: AtomicU64,
    import_fail: AtomicU64,
    encoder_err: AtomicU64,
}

/// The causes of [`drop_counts`], in its order.
const DROP_CAUSES: [&str; 6] = [
    "acquire_timeout",
    "pacer_late",
    "channel_full",
    "dmabuf_import_fail",
    "encoder_err",
    "capture_skip",
];

/// How often the video thread logs the new drops.
const DROP_LOG_PERIOD: Duration = Duration::from_secs(30);

/// Dropped video frames since the start, by cause ([`DROP_CAUSES`]).
fn drop_counts(flags: &Flags, capture: Option<&Mutex<CaptureSource>>) -> [u64; 6] {
    let d = capture.map(|c| lock(c).diagnostics()).unwrap_or_default();
    let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let skip = d.dropped.saturating_sub(d.channel_full);
    [
        n(&flags.acquire_timeout),
        n(&flags.pacer_late),
        d.channel_full + n(&flags.channel_full),
        n(&flags.import_fail),
        n(&flags.encoder_err),
        skip,
    ]
}

/// The drops between two [`drop_counts`], or `None` when there are none.
fn drop_report(old: &[u64; 6], new: &[u64; 6]) -> Option<String> {
    let parts: Vec<String> = DROP_CAUSES
        .iter()
        .zip(old.iter().zip(new))
        .filter(|(_, (o, n))| n > o)
        .map(|(cause, (o, n))| format!("{cause}={}", n - o))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Held by each pipeline thread. When the thread ends before the stop,
/// also by a panic, the drop marks the pipeline as failed.
struct ExitGuard(Arc<Flags>);

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if !self.0.stop.load(Ordering::Relaxed) {
            self.0.failed.store(true, Ordering::Relaxed);
        }
    }
}

/// Starts a pipeline thread that holds an [`ExitGuard`].
/// How long `Pipeline::shutdown` waits for a worker thread before detaching it
/// (prevents a hung driver call such as FFmpeg's unbounded AMF `INPUT_FULL`
/// retry loop from deadlocking the daemon).
const THREAD_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

struct Worker {
    name: &'static str,
    handle: JoinHandle<()>,
    done: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

#[cfg(test)]
impl Worker {
    fn join(self) -> std::thread::Result<()> {
        self.handle.join()
    }
}

fn spawn_guarded(
    name: &'static str,
    flags: &Arc<Flags>,
    f: impl FnOnce() + Send + 'static,
) -> std::io::Result<Worker> {
    let guard = ExitGuard(Arc::clone(flags));
    let done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let done_bg = Arc::clone(&done);
    let handle = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _guard = guard;
            let _signal = DoneSignal(done_bg);
            f();
        })?;
    Ok(Worker { name, handle, done })
}

struct DoneSignal(Arc<(Mutex<bool>, std::sync::Condvar)>);

impl Drop for DoneSignal {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cvar.notify_all();
    }
}

/// A running pipeline.
pub struct Pipeline {
    handle: BufferHandle,
    flags: Arc<Flags>,
    capture: Option<Arc<Mutex<CaptureSource>>>,
    threads: Vec<Worker>,
}

impl Pipeline {
    /// Open the audio encoders, start the sources and the encode threads.
    /// `cancel` ends a capture start that waits for the portal dialog.
    pub fn start(spec: &PipelineSpec, cancel: &Cancel) -> Result<Self, StartError> {
        let buffer = match spec.buffer_storage {
            BufferStorage::Ram => Arc::new(ReplayBuffer::new(spec.buffer_seconds, 0)),
            BufferStorage::Disk => {
                let dir = nyxov_core::config::cache_dir().join("nyxov-buffer");
                log::info!("buffer: disk-backed storage in {}", dir.display());
                Arc::new(ReplayBuffer::with_disk_dir(spec.buffer_seconds, 0, dir))
            }
        };
        let tracks = spec.routing.tracks();
        let mut audio_encoders = Vec::new();
        let mut streams = vec![None];
        for (i, t) in tracks.iter().enumerate() {
            let enc = AudioEncoder::open_live(spec.audio_bitrate, i + 1, t.title())
                .map_err(|e| format!("audio encoder: {e}"))?;
            streams.push(Some(enc.stream_params().clone()));
            audio_encoders.push((t.clone(), enc));
        }
        let max_resolution = spec.profile.recommended.max_resolution_bounds();
        let mut candidates = candidates(&spec.profile, u32::MAX, spec.preference)
            .map_err(|e| format!("encoder candidates: {e}"))?;
        if let Ok(s) = std::env::var("NYXOV_NVENC") {
            nyxov_encode::apply_nvenc_overrides(&mut candidates, &s);
        }
        let handle = BufferHandle::new(buffer, streams);
        let flags = Arc::new(Flags::default());
        let mut p = Self {
            handle: handle.clone(),
            flags: Arc::clone(&flags),
            capture: None,
            threads: Vec::new(),
        };

        let (frame_tx, frame_rx) = crossbeam_channel::bounded(VIDEO_QUEUE);
        let (chunk_tx, chunk_rx) = mpsc::sync_channel(AUDIO_QUEUE);
        let mut importer = None;
        let fps = match spec.source {
            Source::Capture => {
                let fps = spec.profile.recommended.fps;
                let mut cap = CaptureSource::detect(CaptureConfig { fps })?;
                #[cfg(target_os = "linux")]
                if matches!(cap, CaptureSource::X11(_)) {
                    cap = CaptureSource::X11(X11Capture::with_monitor(fps, spec.monitor));
                } else if matches!(spec.monitor, MonitorSelect::Index(_)) {
                    log::warn!("capture.monitor: the portal dialog picks the monitor on Wayland");
                }
                #[cfg(target_os = "windows")]
                if let MonitorSelect::Index(idx) = spec.monitor {
                    cap = CaptureSource::for_monitor(fps, u32::try_from(idx).ok());
                }
                importer = open_importer(spec, &mut cap);
                cap.start(frame_tx, cancel)?;
                log::info!("capture: {:?} backend", cap.kind());
                nyxov_core::logger::startup_mark("capture open");
                p.capture = Some(Arc::new(Mutex::new(cap)));
                let (routing, f) = (spec.routing.clone(), Arc::clone(&flags));
                p.spawn("nyxov-audio-run", move || {
                    audio_capture(&routing, &chunk_tx, &f)
                })?;
                spec.profile.recommended.fps
            }
            Source::Synthetic(v) => {
                let f = Arc::clone(&flags);
                p.spawn("nyxov-synth-video", move || {
                    synthetic_video(v, &frame_tx, &f)
                })?;
                let f = Arc::clone(&flags);
                let t = tracks.clone();
                p.spawn("nyxov-synth-audio", move || {
                    synthetic_audio(&t, &chunk_tx, &f)
                })?;
                v.fps
            }
        };

        let (h, f, cap) = (handle.clone(), Arc::clone(&flags), p.capture.clone());
        let vendor = spec.profile.architecture.vendor;
        p.spawn("nyxov-video-enc", move || {
            video_loop(
                &frame_rx,
                &candidates,
                fps,
                max_resolution,
                vendor,
                importer,
                &h,
                &f,
                cap.as_deref(),
            )
        })?;
        let (h, f, audio_opts) = (
            handle,
            Arc::clone(&flags),
            AudioOpts {
                bitrate: spec.audio_bitrate,
                dynamic: spec.routing.split,
                mic_noise_suppression: spec.mic_noise_suppression,
            },
        );
        p.spawn("nyxov-audio-enc", move || {
            audio_loop(&chunk_rx, &tracks, audio_encoders, audio_opts, &h, &f)
        })?;
        Ok(p)
    }

    fn spawn(
        &mut self,
        name: &'static str,
        f: impl FnOnce() + Send + 'static,
    ) -> Result<(), StartError> {
        let t = spawn_guarded(name, &self.flags, f)
            .map_err(|e| StartError::Failed(format!("thread {name}: {e}")))?;
        self.threads.push(t);
        Ok(())
    }

    /// The buffer of this pipeline.
    pub fn handle(&self) -> &BufferHandle {
        &self.handle
    }

    /// True when a thread stopped by itself. The owner restarts it.
    pub fn failed(&self) -> bool {
        self.flags.failed.load(Ordering::Relaxed)
    }

    /// True when the pipeline failed because the user stopped the screen
    /// share. The owner must not start again by itself.
    pub fn share_ended(&self) -> bool {
        self.flags.share_ended.load(Ordering::Relaxed)
    }

    /// Dropped video frames: before the encoder and in the capture backend.
    pub fn drops(&self) -> u64 {
        drop_counts(&self.flags, self.capture.as_deref())
            .iter()
            .sum()
    }

    /// Stop all threads. The buffer stays readable through the handle.
    pub fn stop(mut self) -> BufferHandle {
        self.shutdown();
        self.handle.clone()
    }

    fn shutdown(&mut self) {
        self.flags.stop.store(true, Ordering::Relaxed);
        if let Some(c) = self.capture.take() {
            lock(&c).stop();
        }
        // One deadline for all workers: hung workers do not add up.
        let deadline = Instant::now() + THREAD_JOIN_TIMEOUT;
        for w in self.threads.drain(..) {
            let (lock, cvar) = &*w.done;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let left = deadline.saturating_duration_since(Instant::now());
            let (guard, _) = cvar
                .wait_timeout_while(guard, left, |finished| !*finished)
                .unwrap_or_else(|e| e.into_inner());
            if *guard {
                let _ = w.handle.join();
            } else {
                log::warn!(
                    "pipeline: thread {} did not exit within {} s; detaching to avoid deadlock",
                    w.name,
                    THREAD_JOIN_TIMEOUT.as_secs()
                );
            }
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Opens the GPU importer of the profile vendor and gives the capture the
/// DMA-BUF formats that it can import (Windows: turns on D3D11 frames).
/// Without an importer the capture offers SHM only.
fn open_importer(spec: &PipelineSpec, cap: &mut CaptureSource) -> Option<Importer> {
    #[cfg(target_os = "linux")]
    {
        // Only the Wayland stream takes DMA-BUF.
        if spec.preference == BackendPreference::Software
            || !matches!(cap, CaptureSource::Wayland(_))
        {
            return None;
        }
        let vendor = spec.profile.architecture.vendor;
        let capture_device = cap.drm_device();
        let mut importer = match Importer::open_on(vendor, capture_device) {
            Ok(i) => i,
            Err(e) => {
                log::info!("DMA-BUF import is off ({vendor:?}: {e}); capture uses SHM");
                return None;
            }
        };
        importer.set_max_resolution(spec.profile.recommended.max_resolution_bounds());
        let formats = DmaBufFormats::query(|fourcc| importer.modifiers(fourcc));
        if formats.is_empty() {
            log::info!("DMA-BUF import is off: no importable modifier; capture uses SHM");
            return None;
        }
        log::info!("DMA-BUF import: {importer:?}");
        cap.set_dmabuf_formats(formats);
        Some(importer)
    }
    #[cfg(target_os = "windows")]
    {
        // `NYXOV_GPU_FRAMES=0`: CPU frames, to compare the two paths.
        if spec.preference == BackendPreference::Software
            || std::env::var("NYXOV_GPU_FRAMES").is_ok_and(|v| v == "0")
        {
            return None;
        }
        let vendor = spec.profile.architecture.vendor;
        let mut importer = match Importer::open(vendor) {
            Ok(i) => i,
            Err(e) => {
                log::info!("GPU frames are off ({e}); capture copies frames to the CPU");
                return None;
            }
        };
        importer.set_max_resolution(spec.profile.recommended.max_resolution_bounds());
        log::info!("GPU frames: {importer:?}");
        cap.set_gpu_frames(true);
        Some(importer)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (spec, cap);
        None
    }
}

/// Copies a D3D11 frame into an encoder frame with the time `pts_ns`. On a
/// rejected texture, or after `TRANSIENT_FAILURES` failures in a row, the
/// capture goes back to CPU frames.
#[cfg(target_os = "windows")]
fn import_d3d11(
    frame: &CapturedFrame,
    pts_ns: i64,
    importer: Option<&mut Importer>,
    flags: &Flags,
    capture: Option<&Mutex<CaptureSource>>,
    err_log: &mut RateLog,
    streak: &mut u32,
) -> Option<GpuFrame> {
    let FrameData::D3d11 { texture, .. } = &frame.data else {
        return None;
    };
    let result = match importer {
        Some(i) => i.import_d3d11(texture, pts_ns),
        None => Err(nyxov_encode::ImportError::rejected("no importer")),
    };
    match result {
        Ok(g) => {
            *streak = 0;
            Some(g)
        }
        Err(e) => {
            flags.import_fail.fetch_add(1, Ordering::Relaxed);
            *streak += 1;
            if import_action(e.rejected, *streak) != ImportAction::Skip
                && let Some(c) = capture
            {
                lock(c).report_dmabuf_failure(None);
            }
            err_log.log(|n| log::warn!("video: D3D11 import failed: {e} (+{n} more)"));
            None
        }
    }
}

/// One frame for the encoder.
enum Input<'a> {
    /// The pixels, and the buffer that holds them (the encoder shares it).
    Cpu(VideoFrame<'a>, Option<Arc<Vec<u8>>>),
    Gpu(GpuFrame),
}

impl Input<'_> {
    fn size(&self) -> (u32, u32) {
        match self {
            Self::Cpu(v, _) => (v.width, v.height),
            Self::Gpu(g) => (g.width(), g.height()),
        }
    }

    fn is_gpu(&self) -> bool {
        matches!(self, Self::Gpu(_))
    }
}

/// Consecutive import failures that are not a rejected buffer. After this
/// many the importer counts as broken and the capture goes to SHM.
const TRANSIENT_FAILURES: u32 = 30;

/// What to do after one failed import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportAction {
    /// Drop the frame. The next frame can work (memory, a resize).
    Skip,
    /// The driver rejects this modifier. Stop offering it.
    DropModifier,
    /// The importer fails again and again. Stop offering DMA-BUF.
    DropAll,
}

/// `rejected`: the buffer itself is the cause. `streak`: failures in a row,
/// this one included.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
fn import_action(rejected: bool, streak: u32) -> ImportAction {
    if rejected {
        ImportAction::DropModifier
    } else if streak >= TRANSIENT_FAILURES {
        ImportAction::DropAll
    } else {
        ImportAction::Skip
    }
}

/// Imports a DMA-BUF frame with the time `pts_ns`. On a failure it counts the drop and, when
/// `import_action` says so, tells the capture to stop offering the
/// modifier (or all modifiers), so the stream settles on a format that
/// works.
#[cfg(target_os = "linux")]
fn import_dmabuf(
    frame: &CapturedFrame,
    pts_ns: i64,
    importer: Option<&mut Importer>,
    flags: &Flags,
    capture: Option<&Mutex<CaptureSource>>,
    err_log: &mut RateLog,
    streak: &mut u32,
) -> Option<GpuFrame> {
    let modifier = match &frame.data {
        FrameData::DmaBuf { modifier, .. } => Some(*modifier),
        FrameData::Shm { .. } => None,
    };
    let result = match (importer, to_dmabuf(frame)) {
        (Some(i), Some(d)) => i.import(&d, pts_ns).map_err(|e| (e.msg, Some(e.rejected))),
        (None, _) => Err(("no importer".to_string(), None)),
        (_, None) => Err(("bad DMA-BUF plane list".to_string(), Some(true))),
    };
    match result {
        Ok(g) => {
            *streak = 0;
            nyxov_core::debug::vram_step("first-frame");
            nyxov_core::debug::vram_step("steady");
            Some(g)
        }
        // `rejected` is `None` when there is no importer.
        Err((e, rejected)) => {
            flags.import_fail.fetch_add(1, Ordering::Relaxed);
            *streak += 1;
            let report = match rejected {
                None => Some(None),
                Some(r) => match import_action(r, *streak) {
                    ImportAction::Skip => None,
                    ImportAction::DropModifier => Some(modifier),
                    ImportAction::DropAll => Some(None),
                },
            };
            if let (Some(m), Some(c)) = (report, capture) {
                lock(c).report_dmabuf_failure(m);
            }
            err_log.log(|n| log::warn!("video: DMA-BUF import failed: {e} (+{n} more)"));
            None
        }
    }
}

/// A repeat waits this many frame periods after the start of its slot, so
/// a late new frame can still take the slot.
const REPEAT_GRACE_SLOTS: u64 = 4;
/// The longest wait for the acquire point of a DMA-BUF, in ms.
#[cfg(target_os = "linux")]
const ACQUIRE_WAIT_MS: u64 = 20;
/// The most slots that one catch-up fills with repeats, in seconds of
/// frames. After a longer stall (a suspend) the older slots stay empty.
const MAX_CATCH_UP_SECONDS: u64 = 1;

/// The video encoder and the buffer that takes its packets.
struct VideoSink<'a> {
    candidates: &'a [nyxov_encode::Candidate],
    fps: u32,
    max_resolution: Option<(u32, u32)>,
    encoder: Option<Encoder>,
    handle: &'a BufferHandle,
    err_log: RateLog,
    /// Encode errors in a row since the last good frame.
    fail_run: u32,
}

/// Seconds of nothing but encode errors before the pipeline fails and the
/// buffer starts it again with a backoff. A GPU that fell off the bus
/// (NVIDIA Xid 79) failed every frame for hours before (2026-12-18).
const ENCODE_FAIL_SECONDS: u32 = 5;

/// True when `run` encode errors in a row at `fps` cover
/// `ENCODE_FAIL_SECONDS`. Pure.
fn encoder_is_stuck(run: u32, fps: u32) -> bool {
    run >= ENCODE_FAIL_SECONDS * fps.max(1)
}

/// The result of one encode.
enum Encoded {
    Done,
    /// The encoder failed on this frame.
    Dropped,
    /// The encoder cannot take GPU frames. The capture must go to SHM.
    GpuRejected,
    /// No encoder opens. The pipeline stops.
    Fatal,
}

impl VideoSink<'_> {
    /// Encodes one frame. Opens the encoder on the first frame, and again
    /// when the size or the frame kind changes.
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
                packets.into_iter().for_each(|p| self.handle.buffer.push(p));
            }
            Err(nyxov_encode::EncodeError::BadFrame(m)) => {
                // The capture size changed.
                log::info!("video: {m}; encoder opens again");
                self.reset();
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
enum Held {
    #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
    Gpu(GpuFrame),
    /// An SHM frame.
    Cpu(CapturedFrame),
}

/// The video encode thread state.
///
/// The output has a constant frame rate: one frame in each slot of
/// `FramePacer`. A new frame takes its slot; a frame for a slot that has a
/// frame is dropped before the import. A slot that gets no new frame (a
/// static screen: the compositor sends no frames) encodes the last frame
/// again, `REPEAT_GRACE_SLOTS` periods after the slot starts. Thus the
/// packet count, the clip duration and the frame rate in the file agree.
struct VideoLoop<'a> {
    sink: VideoSink<'a>,
    #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
    importer: Option<Importer>,
    #[cfg(target_os = "linux")]
    vendor: nyxov_core::profile::Vendor,
    #[cfg(target_os = "linux")]
    importer_device: Option<u64>,
    flags: &'a Flags,
    capture: Option<&'a Mutex<CaptureSource>>,
    pacer: FramePacer,
    /// Gets the pacer once a frame keeps its slot for good.
    gate: Option<PaceGate>,
    held: Option<Held>,
    /// Slot of the last encoded frame, new or repeated.
    out_slot: Option<u64>,
    /// Capture time and arrival time of the last new frame. They map the
    /// frame clock to `Instant`.
    clock: Option<(u64, Instant)>,
    scratch: Vec<u8>,
    #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
    import_streak: u32,
    err_log: RateLog,
    late_log: RateLog,
}

impl VideoLoop<'_> {
    /// The frame clock now, as the last new frame tells it.
    fn frame_clock_now(&self) -> Option<u64> {
        let (pts, at) = self.clock?;
        Some(pts.saturating_add(at.elapsed().as_nanos() as u64))
    }

    /// How long to wait for a new frame before the next repeat is due.
    fn wait(&self) -> Duration {
        const IDLE: Duration = Duration::from_millis(200);
        let (Some(out), Some(now), Some(_)) = (self.out_slot, self.frame_clock_now(), &self.held)
        else {
            return IDLE;
        };
        let due = self.pacer.slot_ns(out + 1) + REPEAT_GRACE_SLOTS * self.pacer.period_ns();
        Duration::from_nanos(due.saturating_sub(now)).min(IDLE)
    }

    /// Takes a new frame. Returns `false` when the pipeline must stop.
    fn on_frame(&mut self, frame: CapturedFrame) -> bool {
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
            let gpu = import_dmabuf(
                &frame,
                slot_pts,
                self.importer.as_mut(),
                self.flags,
                self.capture,
                &mut self.err_log,
                &mut self.import_streak,
            );
            // The import is complete: the buffer goes back to the producer.
            drop(frame);
            match gpu {
                Some(g) => Held::Gpu(g),
                None => return true,
            }
        } else {
            Held::Cpu(frame)
        };
        #[cfg(target_os = "windows")]
        let held = if matches!(frame.data, FrameData::D3d11 { .. }) {
            let slot_pts = i64::try_from(self.pacer.slot_ns(slot)).unwrap_or(i64::MAX);
            let gpu = import_d3d11(
                &frame,
                slot_pts,
                self.importer.as_mut(),
                self.flags,
                self.capture,
                &mut self.err_log,
                &mut self.import_streak,
            );
            // The copy is queued: the texture goes back to the capture.
            drop(frame);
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
        self.emit(slot)
    }

    /// Takes the next frame, or encodes the repeats that are due. Returns
    /// `None` when the capture closed the channel, `Some(false)` when the
    /// pipeline must stop.
    fn step(&mut self, rx: &FrameRx<CapturedFrame>) -> Option<bool> {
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
    fn repeat_due(&mut self) -> bool {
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
fn video_loop(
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
                    if matches!(cause, Some(CaptureError::ShareEnded)) {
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
                    if matches!(cause, Some(CaptureError::ShareEnded)) {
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

/// An audio capture that ran this long counts as good: the retry delay
/// starts over.
const AUDIO_PROVEN: Duration = Duration::from_secs(10);
/// How often the audio thread looks at the stop flag and the capture.
const AUDIO_POLL: Duration = Duration::from_millis(100);

/// Runs the PipeWire audio capture until the pipeline stops. A failed
/// start (PipeWire is not up yet at login) or a capture that stops by
/// itself starts again after the [`Backoff`] delay. Until then the tracks
/// stay silent.
fn audio_capture(routing: &RoutingRules, chunks: &SyncSender<AudioChunk>, flags: &Flags) {
    let stopped = || flags.stop.load(Ordering::Relaxed);
    let mut backoff = Backoff::default();
    while !stopped() {
        if backoff.ready(Instant::now()) {
            match AudioCapture::start(routing.clone(), chunks.clone()) {
                Ok(capture) => {
                    let started = Instant::now();
                    while !stopped() && capture.is_running() {
                        std::thread::sleep(AUDIO_POLL);
                    }
                    if stopped() {
                        capture.stop();
                        return;
                    }
                    if started.elapsed() >= AUDIO_PROVEN {
                        backoff.reset();
                    }
                    let delay = backoff.fail(Instant::now());
                    log::warn!("audio capture stopped; next try in {} s", delay.as_secs());
                }
                Err(e) => {
                    let delay = backoff.fail(Instant::now());
                    log::warn!(
                        "audio capture: {e}; audio tracks stay silent; next try in {} s",
                        delay.as_secs()
                    );
                }
            }
        }
        std::thread::sleep(AUDIO_POLL);
    }
}

/// Silent blocks in a row before a track reuses its last silent packet.
/// In this time the Opus encoder state settles on silence (the encoder
/// looks 6.5 ms ahead), so all later silent packets are the same.
const SILENCE_SETTLE_BLOCKS: u32 = 5;

/// Time without sound after which a dynamic track's encoder closes. The
/// track goes on with silent packets and opens again on its old stream
/// when the app plays again.
const AUDIO_IDLE_CLOSE: Duration = Duration::from_secs(5 * 60);

/// One audio track and its encoder. Every block gives one packet, so the
/// track has no gaps: a player that plays the packets back to back stays
/// in sync with the video.
struct AudioTrack {
    track: Track,
    /// `None` while the encoder of a quiet dynamic track is closed.
    enc: Option<AudioEncoder>,
    /// When the track last had sound.
    last_sound: Instant,
    /// Silent blocks in a row.
    silent_run: u32,
    /// Packet `pts` minus block time (µs): the encoder delay.
    delay: Option<i64>,
    /// A packet of the settled encoder for a silent block. A silent block
    /// reuses it with no encode: a track with no sound costs almost no CPU.
    silence: Option<EncodedPacket>,
}

impl AudioTrack {
    fn new(track: Track, enc: Option<AudioEncoder>) -> Self {
        Self {
            track,
            enc,
            last_sound: Instant::now(),
            silent_run: 0,
            delay: None,
            silence: None,
        }
    }

    fn encode(&mut self, pts_ns: i64, samples: &[f32]) -> Result<Vec<EncodedPacket>, String> {
        if samples.iter().all(|s| *s == 0.0) {
            self.silent_run = self.silent_run.saturating_add(1);
        } else {
            self.silent_run = 0;
            self.last_sound = Instant::now();
        }
        let settled = self.silent_run > SILENCE_SETTLE_BLOCKS || self.enc.is_none();
        let mut packets = match (&self.silence, self.enc.as_mut()) {
            (Some(p), _) if settled => vec![p.clone()],
            (_, Some(enc)) => enc.encode(pts_ns, samples).map_err(|e| e.to_string())?,
            (_, None) => return Ok(Vec::new()),
        };
        // The packet of a block starts the encoder delay before the block.
        // The encoder stamps it right only for gapless input: after a
        // silent run it stamps the first packet at the end of its last
        // input, back in time.
        if let [p] = packets.as_mut_slice() {
            let block_us = pts_ns / 1000;
            let shift = block_us + *self.delay.get_or_insert(p.pts - block_us) - p.pts;
            p.pts += shift;
            p.dts += shift;
            if self.silent_run >= SILENCE_SETTLE_BLOCKS && self.silence.is_none() {
                self.silence = Some(p.clone());
            }
        }
        Ok(packets)
    }
}

/// Opens the encoder of a dynamic track on its first sound. A track that
/// closed before continues its old stream, so a clip has one stream per app.
fn open_dynamic(
    handle: &BufferHandle,
    stream_of: &mut HashMap<Track, usize>,
    track: &Track,
    bitrate: u32,
) -> Result<AudioEncoder, nyxov_encode::EncodeError> {
    let mut streams = lock(&handle.streams);
    let next = streams.len();
    let stream_index = *stream_of.get(track).unwrap_or(&next);
    let enc = AudioEncoder::open_live(bitrate, stream_index, track.title())?;
    if stream_index == next {
        streams.push(Some(enc.stream_params().clone()));
        lock(&handle.audible).push(i64::MIN);
        lock(&handle.levels).push(0.0);
        stream_of.insert(track.clone(), stream_index);
    }
    log::info!(
        "audio: opened track '{}' (stream {stream_index})",
        track.title()
    );
    Ok(enc)
}

struct AudioOpts {
    bitrate: u32,
    dynamic: bool,
    mic_noise_suppression: bool,
}

fn audio_loop(
    rx: &Receiver<AudioChunk>,
    tracks: &[Track],
    encoders: Vec<(Track, AudioEncoder)>,
    opts: AudioOpts,
    handle: &BufferHandle,
    flags: &Flags,
) {
    let mut mixer =
        Mixer::new(tracks, nyxov_audio::monotonic_ns(), MIX_LATENCY_NS).with_dynamic(opts.dynamic);
    let mut denoiser = opts
        .mic_noise_suppression
        .then(nyxov_audio::MicDenoiser::new);
    let mut outs: Vec<AudioTrack> = encoders
        .into_iter()
        .map(|(track, enc)| AudioTrack::new(track, Some(enc)))
        .collect();
    // The stream of each dynamic track opened so far.
    let mut stream_of = HashMap::new();
    let mut err_log = RateLog::new(Duration::from_secs(5));
    while !flags.stop.load(Ordering::Relaxed) {
        // Sleep until the next block is ready, then take all chunks that
        // came. One wake-up for each block, not one for each chunk. The
        // channel holds more chunks than come in one block time. Without a
        // source, the tracks stay silent but continuous.
        let wait = mixer.next_ready_ns() - nyxov_audio::monotonic_ns();
        std::thread::sleep(Duration::from_nanos(wait.clamp(0, 200_000_000) as u64));
        while let Ok(mut c) = rx.try_recv() {
            if c.track == Track::Mic
                && let Some(d) = denoiser.as_mut()
            {
                d.process(&mut c.samples);
            }
            mixer.push(c.node_id, c.track, c.pts_ns, &c.samples);
        }
        for block in mixer.pop_ready(nyxov_audio::monotonic_ns()) {
            let audible = block.samples.iter().any(|s| *s != 0.0);
            let ix = match outs.iter().position(|t| t.track == block.track) {
                Some(ix) => ix,
                // A dynamic track starts on its first sound.
                None if opts.dynamic && audible => {
                    outs.push(AudioTrack::new(block.track.clone(), None));
                    outs.len() - 1
                }
                None => continue,
            };
            // A dynamic track opens its encoder (again) on sound.
            if audible && outs[ix].enc.is_none() {
                match open_dynamic(handle, &mut stream_of, &block.track, opts.bitrate) {
                    Ok(enc) => outs[ix].enc = Some(enc),
                    Err(e) => err_log.log(|n| {
                        log::warn!(
                            "audio: open track '{}': {e} (+{n} more)",
                            block.track.title()
                        )
                    }),
                }
            }
            if opts.dynamic {
                let ms = if audible {
                    block.samples.iter().map(|s| s * s).sum::<f32>() / block.samples.len() as f32
                } else {
                    0.0
                };
                if let Some(&stream) = stream_of.get(&block.track)
                    && let Some(l) = lock(&handle.levels).get_mut(stream)
                {
                    // 20 ms blocks: about one second to settle.
                    *l += (ms - *l) / 50.0;
                }
            }
            match outs[ix].encode(block.pts_ns, &block.samples) {
                Ok(packets) => {
                    if audible
                        && let Some(p) = packets.last()
                        && let Some(t) = lock(&handle.audible).get_mut(p.stream_index)
                    {
                        *t = (*t).max(p.pts);
                    }
                    packets.into_iter().for_each(|p| handle.buffer.push(p));
                }
                Err(e) => err_log.log(|n| log::warn!("audio: encode: {e} (+{n} more)")),
            }
        }
        // Close the encoders of dynamic tracks that stayed silent too long.
        // They go on with the silent packet.
        for t in &mut outs {
            if t.enc.is_some()
                && t.silence.is_some()
                && !tracks.contains(&t.track)
                && t.last_sound.elapsed() >= AUDIO_IDLE_CLOSE
            {
                t.enc = None;
                log::info!(
                    "audio: closed the encoder of '{}' after {} min without sound",
                    t.track.title(),
                    AUDIO_IDLE_CLOSE.as_secs() / 60
                );
            }
        }
    }
}

/// Fill an NV12 frame with moving diagonal bars and a sliding block.
pub fn pattern_nv12(w: usize, h: usize, i: u64, out: &mut Vec<u8>) {
    out.clear();
    out.resize(w * h + w * h.div_ceil(2), 0);
    let shift = (i * 4) as usize;
    let (y, uv) = out.split_at_mut(w * h);
    let block_x = (i as usize * 8) % w.max(1);
    for (r, row) in y.chunks_mut(w).enumerate() {
        for (c, px) in row.iter_mut().enumerate() {
            let in_block = c >= block_x && c < block_x + w / 8 && r > h / 3 && r < 2 * h / 3;
            *px = if in_block {
                235
            } else {
                (((c + r + shift) / 16 % 2) * 120 + 40) as u8
            };
        }
    }
    for (r, row) in uv.chunks_mut(w).enumerate() {
        for pair in row.as_chunks_mut::<2>().0 {
            pair[0] = (64 + (r + shift / 2) % 128) as u8;
            pair[1] = (192 - (i as usize % 128)) as u8;
        }
    }
}

fn synthetic_video(v: SyntheticVideo, tx: &FrameTx<CapturedFrame>, flags: &Flags) {
    let period = Duration::from_nanos(1_000_000_000 / u64::from(v.fps.max(1)));
    let (w, h) = (v.width as usize, v.height as usize);
    let mut next = Instant::now();
    let mut drop_log = RateLog::new(Duration::from_secs(5));
    for i in 0u64.. {
        if flags.stop.load(Ordering::Relaxed) {
            return;
        }
        let mut bytes = Vec::new();
        pattern_nv12(w, h, i, &mut bytes);
        let frame = CapturedFrame {
            width: v.width,
            height: v.height,
            format: drm::NV12,
            spa_format: None,
            pts_ns: monotonic_ns(),
            data: FrameData::Shm {
                bytes: Arc::new(bytes),
                stride: v.width,
            },
        };
        match tx.try_send(frame) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                let total = flags.channel_full.fetch_add(1, Ordering::Relaxed) + 1;
                drop_log.log(|_| log::warn!("video: encoder is late, {total} frames dropped"));
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

fn synthetic_audio(tracks: &[Track], tx: &SyncSender<AudioChunk>, flags: &Flags) {
    const CHUNK: usize = 480; // 10 ms
    let rate = nyxov_audio::SAMPLE_RATE as f32;
    let mut pos = 0u64;
    let start = nyxov_audio::monotonic_ns();
    let mut next = Instant::now();
    while !flags.stop.load(Ordering::Relaxed) {
        let pts = start + (pos as i64 * 1_000_000_000) / i64::from(nyxov_audio::SAMPLE_RATE);
        // `All` has no source: the mixer adds every source to it.
        for (i, track) in tracks.iter().enumerate().filter(|(_, t)| **t != Track::All) {
            let freq = 220.0 * (i as f32 + 2.0);
            let samples: Vec<f32> = (0..CHUNK)
                .flat_map(|n| {
                    let t = (pos + n as u64) as f32 / rate;
                    let s = 0.2 * (2.0 * std::f32::consts::PI * freq * t).sin();
                    [s, s]
                })
                .collect();
            let chunk = AudioChunk {
                node_id: i as u32 + 1,
                track: track.clone(),
                pts_ns: pts,
                samples,
            };
            if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(chunk) {
                return;
            }
        }
        pos += CHUNK as u64;
        next += Duration::from_millis(10);
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
    }
}

/// Cuts every stream to the shortest end so audio and video finish together.
/// Stream ends are `max(pts + duration)`. Audio streams whose end trails the
/// newest by over 1 s (a dynamic app track gone quiet) are ignored, or
/// they would cut the whole clip. Audio at or past the cut is dropped. Video
/// is dropped from the decode-order tail while its pts is at or past the cut,
/// which never removes a reference of a kept packet. Does nothing without
/// video, or if the cut would leave no video.
fn trim_end(packets: &mut Vec<StoredPacket>) {
    // Times use the fixed time base: TIME_BASE_DEN ticks per second.
    let stale = i64::from(nyxov_encode::TIME_BASE_DEN);
    let mut ends: HashMap<usize, i64> = HashMap::new();
    for p in packets.iter() {
        let end = ends.entry(p.stream_index).or_insert(i64::MIN);
        *end = (*end).max(p.pts + p.duration);
    }
    let (Some(&video_end), Some(&newest)) = (ends.get(&0), ends.values().max()) else {
        return;
    };
    let cut = ends
        .iter()
        .filter(|&(&i, &end)| i == 0 || end >= newest - stale)
        .map(|(_, &end)| end)
        .min()
        .unwrap_or(video_end);
    let video_drop: Vec<usize> = packets
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, p)| p.stream_index == 0)
        .take_while(|(_, p)| p.pts >= cut)
        .map(|(i, _)| i)
        .collect();
    if video_drop.len() == packets.iter().filter(|p| p.stream_index == 0).count() {
        return;
    }
    let mut i = 0;
    packets.retain(|p| {
        i += 1;
        if p.stream_index == 0 {
            !video_drop.contains(&(i - 1))
        } else {
            p.pts < cut
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(stream_index: usize, pts: i64, duration: i64) -> StoredPacket {
        EncodedPacket {
            stream_index,
            data: Arc::from(vec![0u8; 1]),
            pts,
            dts: pts,
            duration,
            keyframe: pts == 0,
        }
        .into()
    }

    fn pts_of(packets: &[StoredPacket], stream: usize) -> Vec<i64> {
        packets
            .iter()
            .filter(|p| p.stream_index == stream)
            .map(|p| p.pts)
            .collect()
    }

    #[test]
    fn trim_end_cuts_long_audio_to_video_end() {
        let mut v = vec![
            pkt(0, 0, 10),
            pkt(1, 0, 10),
            pkt(0, 10, 10),
            pkt(1, 10, 10),
            pkt(1, 20, 10),
        ];
        trim_end(&mut v);
        assert_eq!(pts_of(&v, 0), vec![0, 10]);
        assert_eq!(pts_of(&v, 1), vec![0, 10]);
    }

    #[test]
    fn trim_end_cuts_long_video_tail_in_decode_order() {
        // Decode order with B-frames: pts 0, 30, 10, 20, 40(b), 50.
        let mut v = vec![
            pkt(0, 0, 10),
            pkt(0, 30, 10),
            pkt(0, 10, 10),
            pkt(1, 0, 10),
            pkt(1, 10, 10),
            pkt(1, 20, 10),
            pkt(0, 20, 10),
            pkt(0, 50, 10),
            pkt(0, 40, 10),
        ];
        trim_end(&mut v);
        assert_eq!(pts_of(&v, 0), vec![0, 30, 10, 20]);
        assert_eq!(pts_of(&v, 1), vec![0, 10, 20]);
    }

    #[test]
    fn trim_end_ignores_stale_quiet_track() {
        let sec = i64::from(nyxov_encode::TIME_BASE_DEN);
        let mut v = vec![pkt(0, 0, 10 * sec), pkt(1, 0, 10 * sec), pkt(2, 0, sec)];
        trim_end(&mut v);
        assert_eq!(v.len(), 3);
    }

    #[test]
    fn trim_end_without_video_or_packets_is_a_noop() {
        let mut v: Vec<StoredPacket> = Vec::new();
        trim_end(&mut v);
        assert!(v.is_empty());
        let mut v = vec![pkt(1, 0, 10), pkt(2, 0, 5)];
        trim_end(&mut v);
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn snapshot_leaves_out_silent_dynamic_tracks() {
        let params = |i| {
            Some(
                AudioEncoder::open(128_000, i, "t")
                    .unwrap()
                    .stream_params()
                    .clone(),
            )
        };
        let buffer = Arc::new(ReplayBuffer::new(10, 0));
        // Video, the fixed track 1, the dynamic tracks 2 (silent) and 3.
        let h = BufferHandle::new(Arc::clone(&buffer), vec![params(0), params(1)]);
        lock(&h.streams).extend([params(2), params(3)]);
        lock(&h.audible).extend([i64::MIN, 1_000]);
        for (stream_index, pts) in [(0, 0), (1, 0), (2, 0), (3, 1_000)] {
            buffer.push(EncodedPacket {
                stream_index,
                data: Arc::from(vec![0u8; 4]),
                pts,
                dts: pts,
                duration: 20_000,
                keyframe: true,
            });
        }
        let (snap, streams) = h.snapshot().unwrap();
        assert_eq!(streams.len(), 3);
        let mut idx: Vec<_> = snap.packets.iter().map(|p| p.stream_index).collect();
        idx.sort();
        assert_eq!(idx, vec![0, 1, 2]);
    }

    #[test]
    fn loudest_app_is_the_loudest_recent_app_track() {
        let h = BufferHandle::new(Arc::new(ReplayBuffer::new(10, 0)), vec![None]);
        let mut stream_of = HashMap::new();
        assert_eq!(h.loudest_app(), None);
        for name in ["Spotify", "Eldenring"] {
            open_dynamic(&h, &mut stream_of, &Track::App(name.into()), 128_000).unwrap();
        }
        // Only quiet noise: no app counts as playing.
        lock(&h.levels).copy_from_slice(&[0.0, 1e-8, 1e-9]);
        assert_eq!(h.loudest_app(), None);
        lock(&h.levels).copy_from_slice(&[0.0, 0.001, 0.02]);
        assert_eq!(h.loudest_app().as_deref(), Some("Eldenring"));
    }

    #[test]
    fn reopened_dynamic_track_continues_its_stream() {
        let buffer = Arc::new(ReplayBuffer::new(10, 0));
        let h = BufferHandle::new(buffer, vec![None]);
        let mut stream_of = HashMap::new();
        let spotify = Track::App("Spotify".into());
        let discord = Track::App("Discord".into());
        let first = open_dynamic(&h, &mut stream_of, &spotify, 128_000).unwrap();
        let mut other = open_dynamic(&h, &mut stream_of, &discord, 128_000).unwrap();
        // Spotify's encoder closed after a silence; it plays again.
        drop(first);
        let mut again = open_dynamic(&h, &mut stream_of, &spotify, 128_000).unwrap();
        assert_eq!(lock(&h.streams).len(), 3);
        assert_eq!(lock(&h.audible).len(), 3);
        let indices = |enc: &mut AudioEncoder| {
            (0..5)
                .flat_map(|i| enc.encode(i * 20_000_000, &[0.1; 1920]).unwrap())
                .map(|p| p.stream_index)
                .collect::<std::collections::HashSet<_>>()
        };
        assert_eq!(indices(&mut again), [1].into());
        assert_eq!(indices(&mut other), [2].into());
    }

    #[test]
    fn audio_track_pts_stay_gapless_over_silence_and_reopen() {
        let mut t = AudioTrack::new(Track::Mic, AudioEncoder::open(128_000, 1, "t").ok());
        let mut pts = Vec::new();
        let sound = [0.1f32; 1920];
        for k in 0..120i64 {
            if k == 60 {
                // The idle close, then sound opens a new encoder.
                t.enc = None;
            }
            let quiet = (3..40).contains(&k) || (60..90).contains(&k);
            let samples: &[f32] = if quiet { &[0.0; 1920] } else { &sound };
            if !quiet && t.enc.is_none() {
                t.enc = AudioEncoder::open(128_000, 1, "t").ok();
            }
            let packets = t.encode(k * 20_000_000, samples).unwrap();
            assert_eq!(packets.len(), 1, "block {k}");
            pts.extend(packets.iter().map(|p| p.pts));
        }
        let delay = pts[0];
        assert!((-20_000..=0).contains(&delay), "{delay}");
        let want: Vec<i64> = (0..120).map(|k| k * 20_000 + delay).collect();
        assert_eq!(pts, want);
    }

    #[test]
    fn drop_report_lists_only_new_drops() {
        assert_eq!(drop_report(&[1, 0, 2, 0, 0, 0], &[1, 0, 2, 0, 0, 0]), None);
        assert_eq!(
            drop_report(&[1, 0, 2, 0, 0, 0], &[4, 0, 2, 0, 1, 0]).as_deref(),
            Some("acquire_timeout=3 encoder_err=1")
        );
    }

    fn test_loop<'a>(handle: &'a BufferHandle, flags: &'a Flags) -> VideoLoop<'a> {
        VideoLoop {
            sink: VideoSink {
                candidates: &[],
                fps: 60,
                max_resolution: None,
                encoder: None,
                handle,
                err_log: RateLog::new(Duration::from_secs(5)),
                fail_run: 0,
            },
            importer: None,
            #[cfg(target_os = "linux")]
            vendor: nyxov_core::profile::Vendor::Nvidia,
            #[cfg(target_os = "linux")]
            importer_device: None,
            flags,
            capture: None,
            pacer: FramePacer::new(60),
            gate: None,
            held: None,
            out_slot: None,
            clock: None,
            scratch: Vec::new(),
            import_streak: 0,
            err_log: RateLog::new(Duration::from_secs(5)),
            late_log: RateLog::new(Duration::from_secs(5)),
        }
    }

    fn shm_frame(pts_ns: u64) -> CapturedFrame {
        CapturedFrame {
            width: 2,
            height: 2,
            format: drm::BGRX8888,
            spa_format: None,
            pts_ns,
            data: FrameData::Shm {
                bytes: Arc::new(vec![0; 16]),
                stride: 8,
            },
        }
    }

    #[test]
    fn a_queued_frame_takes_its_slot_before_a_due_repeat() {
        let handle = BufferHandle::new(Arc::new(ReplayBuffer::new(3, 0)), Vec::new());
        let flags = Flags::default();
        let mut vl = test_loop(&handle, &flags);
        let period = vl.pacer.period_ns();
        let out = 600;
        assert_eq!(vl.pacer.accept(vl.pacer.slot_ns(out)), Some(out));
        vl.out_slot = Some(out);
        vl.held = Some(Held::Cpu(shm_frame(vl.pacer.slot_ns(out))));
        // The last frame took ~100 ms: the repeat of slot `out + 1` is due.
        vl.clock = Some((vl.pacer.slot_ns(out + 1) + 5 * period, Instant::now()));
        let (tx, rx) = crossbeam_channel::bounded(3);
        // A second frame of slot `out` (the pacer drops it), then the frame
        // of slot `out + 1`, which came in time.
        tx.send(shm_frame(vl.pacer.slot_ns(out) + 1_000_000))
            .unwrap();
        tx.send(shm_frame(vl.pacer.slot_ns(out + 1))).unwrap();
        assert_eq!(vl.step(&rx), Some(true));
        assert_eq!(vl.out_slot, Some(out), "no repeat while a frame waits");
        // The frame takes its slot (no encoder here: the encode is fatal).
        assert_eq!(vl.step(&rx), Some(false));
        assert_eq!(vl.out_slot, Some(out + 1));
        assert_eq!(flags.pacer_late.load(Ordering::Relaxed), 0);
        drop(tx);
        assert_eq!(vl.step(&rx), None);
    }

    #[test]
    fn a_repeat_waits_the_grace_slots() {
        let handle = BufferHandle::new(Arc::new(ReplayBuffer::new(3, 0)), Vec::new());
        let flags = Flags::default();
        let mut vl = test_loop(&handle, &flags);
        let period = vl.pacer.period_ns();
        let out = 600;
        vl.out_slot = Some(out);
        vl.held = Some(Held::Cpu(shm_frame(vl.pacer.slot_ns(out))));
        vl.clock = Some((vl.pacer.slot_ns(out), Instant::now()));
        // The repeat of slot `out + 1` is due 4 periods after that slot
        // starts: 5 periods from now (66 ms of grace at 60 fps).
        let wait = vl.wait().as_nanos() as u64;
        // Slot times are exact (5 slots = 83_333_333 ns at 60 fps), `period`
        // is truncated: allow those few ns. On Windows the coarse clock can
        // read 0 elapsed, so the wait can land right on the slot edge.
        assert!(
            wait <= 5 * period + 5 && wait > 5 * period - 10_000_000,
            "{wait}"
        );
        // 3 periods into slot `out + 1`, a late frame still finds it free.
        vl.clock = Some((vl.pacer.slot_ns(out + 1) + 3 * period, Instant::now()));
        assert!(vl.repeat_due());
        assert_eq!(vl.out_slot, Some(out));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_acquire_timeout_releases_the_buffer_and_gives_the_slot_back() {
        use nyxov_capture::{AcquirePoint, BufferHold};
        use std::sync::atomic::AtomicU32;

        struct Hold(Arc<AtomicBool>);
        impl Drop for Hold {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let waits = Arc::new(AtomicU32::new(0));
        let frame = |ready: bool, released: &Arc<AtomicBool>| {
            let w = Arc::clone(&waits);
            CapturedFrame {
                width: 2,
                height: 2,
                format: drm::XRGB8888,
                spa_format: None,
                pts_ns: 10_000_000_000,
                data: FrameData::DmaBuf {
                    fds: Vec::new(),
                    offsets: Vec::new(),
                    strides: Vec::new(),
                    modifier: 0,
                    hold: Some(BufferHold::new(Box::new(Hold(Arc::clone(released))))),
                    acquire: Some(AcquirePoint::new(move |ms| {
                        assert_eq!(ms, ACQUIRE_WAIT_MS);
                        w.fetch_add(1, Ordering::Relaxed);
                        if ready { Ok(()) } else { Err(libc::ETIME) }
                    })),
                },
            }
        };
        let handle = BufferHandle::new(Arc::new(ReplayBuffer::new(3, 0)), Vec::new());
        let flags = Flags::default();
        let mut vl = test_loop(&handle, &flags);

        let released = Arc::new(AtomicBool::new(false));
        assert!(vl.on_frame(frame(false, &released)));
        assert!(released.load(Ordering::Relaxed));
        assert_eq!(flags.acquire_timeout.load(Ordering::Relaxed), 1);
        assert_eq!(vl.pacer.last_slot(), None);

        // The next buffer of the same slot takes it. It waits and goes to
        // the import (no importer here: an import failure).
        let released = Arc::new(AtomicBool::new(false));
        assert!(vl.on_frame(frame(true, &released)));
        assert!(released.load(Ordering::Relaxed));
        assert_eq!(waits.load(Ordering::Relaxed), 2);
        assert_eq!(flags.acquire_timeout.load(Ordering::Relaxed), 1);
        assert_eq!(flags.import_fail.load(Ordering::Relaxed), 1);
        assert_eq!(vl.pacer.last_slot(), Some(600));

        // A frame of a slot that has a frame is dropped before the wait.
        assert!(vl.on_frame(frame(false, &released)));
        assert_eq!(waits.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn pattern_has_nv12_size_and_moves() {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        pattern_nv12(64, 36, 0, &mut a);
        pattern_nv12(64, 36, 5, &mut b);
        assert_eq!(a.len(), 64 * 36 * 3 / 2);
        assert_ne!(a, b);
    }

    #[test]
    fn only_a_rejected_buffer_drops_the_modifier() {
        assert_eq!(import_action(true, 1), ImportAction::DropModifier);
        // A transient failure keeps the modifier ...
        assert_eq!(import_action(false, 1), ImportAction::Skip);
        assert_eq!(
            import_action(false, TRANSIENT_FAILURES - 1),
            ImportAction::Skip
        );
        // ... until it repeats so often that the importer is broken.
        assert_eq!(
            import_action(false, TRANSIENT_FAILURES),
            ImportAction::DropAll
        );
    }

    #[test]
    fn five_seconds_of_encode_errors_stop_the_pipeline() {
        assert!(!encoder_is_stuck(299, 60));
        assert!(encoder_is_stuck(300, 60));
        assert!(encoder_is_stuck(150, 30));
        // A bad fps value still ends.
        assert!(encoder_is_stuck(5, 0));
    }

    #[test]
    fn a_thread_that_ends_before_the_stop_fails_the_pipeline() {
        let flags = Arc::new(Flags::default());
        // A panic: the guard drops while the thread unwinds.
        let t = spawn_guarded("test-panic", &flags, || panic!("boom")).unwrap();
        assert!(t.join().is_err());
        assert!(flags.failed.load(Ordering::Relaxed));

        let flags = Arc::new(Flags::default());
        let t = spawn_guarded("test-return", &flags, || {}).unwrap();
        t.join().unwrap();
        assert!(flags.failed.load(Ordering::Relaxed));

        // After the stop, an end is not a failure.
        let flags = Arc::new(Flags::default());
        flags.stop.store(true, Ordering::Relaxed);
        spawn_guarded("test-stop", &flags, || {})
            .unwrap()
            .join()
            .unwrap();
        assert!(!flags.failed.load(Ordering::Relaxed));
    }

    #[test]
    fn rate_log_suppresses() {
        let mut l = RateLog::new(Duration::from_secs(60));
        let mut calls = Vec::new();
        for _ in 0..5 {
            l.log(|n| calls.push(n));
        }
        assert_eq!(calls, vec![0]);
        assert_eq!(l.suppressed, 4);
    }

    #[test]
    fn start_error_treats_no_stream_as_cancelled() {
        assert!(matches!(
            StartError::from(CaptureError::NoStream),
            StartError::Cancelled(_)
        ));
        assert!(matches!(
            StartError::from(CaptureError::Portal("Portal request was cancelled".into())),
            StartError::Cancelled(_)
        ));
        assert!(matches!(
            StartError::from(CaptureError::Portal("other portal error".into())),
            StartError::Failed(_)
        ));
    }
}
