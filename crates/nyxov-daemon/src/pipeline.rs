//! The capture, encode and buffer pipeline.
//!
//! Threads:
//! - video source: `CaptureSource` (or the synthetic pattern) sends
//!   frames over a bounded channel. When the channel is full, the source
//!   drops the frame and counts it, so capture never blocks.
//! - video encode: paces the frames to the target frame rate (see
//!   `VideoLoop`), converts each frame, opens the encoder on the first
//!   frame (and again when the frame kind changes), pushes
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

mod audio;
mod handle;
mod import;
mod synthetic;
mod video;

use audio::*;
use handle::*;
pub use handle::{BufferHandle, RateLog};
use import::*;
use synthetic::*;
pub use synthetic::{SyntheticVideo, pattern_nv12};
use video::*;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver as FrameRx, RecvTimeoutError, Sender as FrameTx, TrySendError};
use nyxov_audio::{AudioCapture, AudioChunk, MicStatus, Mixer, RoutingRules, Track};
pub use nyxov_capture::Cancel;
#[cfg(target_os = "linux")]
use nyxov_capture::DmaBufFormats;
use nyxov_capture::frame::{drm, monotonic_ns};
use nyxov_capture::{
    CaptureConfig, CaptureError, CaptureSource, CapturedFrame, FrameData, FramePacer, PaceGate,
};
#[cfg(target_os = "linux")]
use nyxov_capture::{frame::fourcc_name, kms::KmsCapture, x11::X11Capture};
use nyxov_core::{BufferStorage, GpuProfile};
#[cfg(target_os = "linux")]
use nyxov_encode::gpu::PendingRead;
use nyxov_encode::{
    AudioEncoder, BackendPreference, EncodedPacket, Encoder, GpuFrame, Importer, ReplayBuffer,
    Snapshot, StoredPacket, StreamParams, VideoFrame, candidates,
};

use crate::backoff::Backoff;
#[cfg(target_os = "linux")]
use crate::convert::to_dmabuf;
use crate::convert::to_video_frame;
use crate::monitor::MonitorSelect;

/// Frames that wait for the encoder. More frames are dropped. On Windows the
/// encoder stands still for up to ~100 ms while other apps open and close
/// windows. The capture makes the textures only when the queue fills.
/// Raise `POOL_MAX` and `TEXTURES_MAX` in nyxov-capture with it.
const VIDEO_QUEUE: usize = if cfg!(windows) { 8 } else { 3 };
/// Audio chunks that wait for the mixer.
const AUDIO_QUEUE: usize = 256;
/// How long the mixer waits for late chunks.
const MIX_LATENCY_NS: i64 = 100_000_000;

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
    /// `direct_capture` is on: `capture.monitor` as text (Linux).
    pub direct: Option<String>,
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
        if ended_by_user(&e) {
            Self::Cancelled(e.to_string())
        } else {
            Self::Failed(e.to_string())
        }
    }
}

/// The user closed the portal dialog or stopped the screen share. Also a
/// running capture can end so: direct capture opens the portal later.
fn ended_by_user(e: &CaptureError) -> bool {
    match e {
        // `ashpd` words a closed dialog as "Portal request was cancelled".
        CaptureError::Portal(m) => m.contains("was cancelled"),
        CaptureError::NoStream | CaptureError::ShareEnded => true,
        _ => false,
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
    /// Counts the rounds of the video thread. It never waits longer than
    /// 200 ms, so a count that stands still is a call that hangs.
    beat: AtomicU64,
    /// The user stopped the screen share. A new start would ask again.
    share_ended: AtomicBool,
    /// The audio capture does not start, or ends again and again.
    audio_failing: AtomicBool,
    /// The microphone of the running audio capture.
    mic: Mutex<MicStatus>,
    /// Frames dropped before the encoder, by cause (see [`DROP_CAUSES`]).
    /// The capture backend counts its own drops.
    acquire_timeout: AtomicU64,
    channel_full: AtomicU64,
    pacer_late: AtomicU64,
    import_fail: AtomicU64,
    encoder_err: AtomicU64,
}

/// The video thread hangs when its count stands still this long. A GPU driver
/// that starts again needs some seconds.
const HANG_AFTER: Duration = Duration::from_secs(30);

/// Finds a count that stands still.
#[derive(Debug, Default)]
struct Stall {
    beat: u64,
    last: Option<Instant>,
    still: Duration,
}

impl Stall {
    /// `true` once `beat` stood still for [`HANG_AFTER`]. A long time between
    /// two calls counts as one second only: the PC slept.
    fn check(&mut self, beat: u64, now: Instant) -> bool {
        let passed = self.last.map_or(Duration::ZERO, |l| now - l);
        self.last = Some(now);
        if beat != self.beat {
            self.beat = beat;
            self.still = Duration::ZERO;
        } else {
            self.still += passed.min(Duration::from_secs(1));
        }
        self.still >= HANG_AFTER
    }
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
    stall: Mutex<Stall>,
}

impl Pipeline {
    /// Open the audio encoders, start the sources and the encode threads.
    /// `cancel` ends a capture start that waits for the portal dialog.
    pub fn start(spec: &PipelineSpec, cancel: &Cancel) -> Result<Self, StartError> {
        let dir = nyxov_core::config::cache_dir().join("nyxov-buffer");
        let buffer = Arc::new(match spec.buffer_storage {
            BufferStorage::Ram => ReplayBuffer::with_overflow_dir(spec.buffer_seconds, 0, dir),
            BufferStorage::Disk => {
                log::info!("buffer: disk-backed storage in {}", dir.display());
                ReplayBuffer::with_disk_dir(spec.buffer_seconds, 0, dir)
            }
        });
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
            stall: Mutex::default(),
        };

        let (frame_tx, frame_rx) = crossbeam_channel::bounded(VIDEO_QUEUE);
        let (chunk_tx, chunk_rx) = mpsc::sync_channel(AUDIO_QUEUE);
        let mut importer = None;
        let fps = match spec.source {
            Source::Capture => {
                let fps = spec.profile.recommended.fps;
                let mut cap = match open_direct(spec, fps) {
                    Some((cap, i)) => {
                        importer = Some(i);
                        cap
                    }
                    None => CaptureSource::detect(CaptureConfig { fps })?,
                };
                #[cfg(target_os = "linux")]
                if matches!(cap, CaptureSource::X11(_)) {
                    cap = CaptureSource::X11(X11Capture::with_monitor(fps, spec.monitor));
                } else if matches!(cap, CaptureSource::Wayland(_))
                    && matches!(spec.monitor, MonitorSelect::Index(_))
                {
                    log::warn!("capture.monitor: the portal dialog picks the monitor on Wayland");
                }
                #[cfg(target_os = "windows")]
                if let MonitorSelect::Index(idx) = spec.monitor {
                    cap = CaptureSource::for_monitor(fps, u32::try_from(idx).ok());
                }
                if importer.is_none() {
                    importer = open_importer(spec, &mut cap);
                }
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

    /// True when the video thread hangs in a call, most likely of the GPU
    /// driver. Ask about every half second.
    pub fn hangs(&self) -> bool {
        let beat = self.flags.beat.load(Ordering::Relaxed);
        lock(&self.stall).check(beat, Instant::now())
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

    /// No sound is recorded, for so long that it does not end by itself.
    pub fn audio_failing(&self) -> bool {
        self.flags.audio_failing.load(Ordering::Relaxed)
    }

    pub fn mic_status(&self) -> MicStatus {
        *lock(&self.flags.mic)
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
    fn a_count_that_stands_still_is_a_hang_but_sleep_is_not() {
        let mut stall = Stall::default();
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_millis(s * 500);
        assert!((0..200).all(|i| !stall.check(i + 1, at(i))), "it moves");
        // The PC slept for an hour.
        assert!(!stall.check(200, at(7400)));
        assert!((1..58).all(|i| !stall.check(200, at(7400 + i))));
        assert!((58..62).any(|i| stall.check(200, at(7400 + i))));
        assert!(!stall.check(201, at(7500)), "it goes on");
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
        let (snap, streams) = h.snapshot(None).unwrap();
        assert_eq!(streams.len(), 3);
        let mut idx: Vec<_> = snap.packets.iter().map(|p| p.stream_index).collect();
        idx.sort();
        assert_eq!(idx, vec![0, 1, 2]);
    }

    #[test]
    fn snapshot_of_the_last_seconds_is_never_shorter() {
        let sec = i64::from(nyxov_encode::TIME_BASE_DEN);
        let buffer = Arc::new(ReplayBuffer::new(60, 0));
        let h = BufferHandle::new(Arc::clone(&buffer), Vec::new());
        // 20 s at 10 fps with a keyframe every 2 s; the audio ends 0.5 s
        // before the video, so the clip end is at 19.5 s.
        let step = sec / 10;
        for i in 0..200 {
            for stream_index in 0..2 {
                if stream_index == 1 && i >= 195 {
                    continue;
                }
                buffer.push(EncodedPacket {
                    stream_index,
                    data: Arc::from(vec![0u8; 4]),
                    pts: i * step,
                    dts: i * step,
                    duration: step,
                    keyframe: stream_index == 1 || i % 20 == 0,
                });
            }
        }
        let start = |last| h.snapshot(last).unwrap().0.packets[0].pts;
        // 5 s back from 19.5 s is 14.5 s: the keyframe at 14 s.
        assert_eq!(start(Some(5)), 14 * sec);
        // 4 s back is 15.5 s: 16 s would be too short.
        assert_eq!(start(Some(4)), 14 * sec);
        assert_eq!(start(Some(3)), 16 * sec);
        // More than the buffer holds: all of it.
        for all in [Some(20), Some(u32::MAX), None] {
            assert_eq!(start(all), 0, "{all:?}");
        }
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
        lock(&h.levels).copy_from_slice(&[0.0, 0.02, 0.001]);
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

    /// The time (µs after the first `All` packet) where each audio stream
    /// starts, for an app whose first sound comes after `delay_ms`.
    fn app_track_start(delay_ms: u64) -> i64 {
        let open = |i, t: &Track| AudioEncoder::open_live(128_000, i, t.title()).unwrap();
        let all = open(1, &Track::All);
        let buffer = Arc::new(ReplayBuffer::new(10, 0));
        let h = BufferHandle::new(
            Arc::clone(&buffer),
            vec![None, Some(all.stream_params().clone())],
        );
        // The buffer starts at a video keyframe.
        buffer.push(EncodedPacket {
            stream_index: 0,
            data: Arc::from(vec![0u8; 4]),
            pts: 0,
            dts: 0,
            duration: 16_666,
            keyframe: true,
        });
        let flags = Flags::default();
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        std::thread::scope(|s| {
            let (h, flags) = (&h, &flags);
            s.spawn(move || {
                let opts = AudioOpts {
                    bitrate: 128_000,
                    dynamic: true,
                    mic_noise_suppression: false,
                };
                audio_loop(&rx, &[Track::All], vec![(Track::All, all)], opts, h, flags);
            });
            std::thread::sleep(Duration::from_millis(delay_ms));
            tx.send(AudioChunk {
                node_id: 7,
                track: Track::App("Game".into()),
                pts_ns: nyxov_audio::monotonic_ns(),
                samples: vec![0.1; 1920 * 5],
            })
            .unwrap();
            std::thread::sleep(Duration::from_millis(500));
            flags.stop.store(true, Ordering::Relaxed);
        });
        let packets = buffer.snapshot().packets;
        let (all, app) = (pts_of(&packets, 1), pts_of(&packets, 2));
        // One packet for each 20 ms, no gap and no double.
        assert!(app.windows(2).all(|w| w[1] - w[0] == 20_000), "{app:?}");
        app[0] - all[0]
    }

    #[test]
    fn an_app_that_plays_at_the_start_has_no_late_track() {
        assert_eq!(app_track_start(100), 0);
        // Later apps still start at their first sound.
        assert!(app_track_start(700) >= 680_000);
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
                source: None,
                end: 0,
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

    /// Feeds `n` SHM frames of `w` x `h` from slot `*slot` on.
    fn feed(vl: &mut VideoLoop, slot: &mut u64, n: u64, (w, h): (u32, u32)) {
        for _ in 0..n {
            let mut f = shm_frame(vl.pacer.slot_ns(*slot));
            (f.width, f.height) = (w, h);
            f.data = FrameData::Shm {
                bytes: Arc::new(vec![0; (w * h * 4) as usize]),
                stride: w * 4,
            };
            assert!(vl.on_frame(f));
            *slot += 1;
        }
    }

    /// The size of the video stream.
    fn stream_size(h: &BufferHandle) -> (i32, i32) {
        let streams = lock(&h.streams);
        // SAFETY: `parameters` holds a valid `AVCodecParameters`.
        unsafe {
            let p = streams[0].as_ref().unwrap().parameters.as_ptr();
            ((*p).width, (*p).height)
        }
    }

    #[test]
    fn a_new_picture_size_keeps_the_history() {
        let c = nyxov_encode::Candidate {
            encoder: "libx264",
            backend: nyxov_encode::Backend::Software,
            codec: nyxov_encode::Codec::H264,
            vendor: nyxov_core::Vendor::Nvidia,
            option_sets: vec![vec![
                ("preset", "ultrafast".into()),
                ("tune", "zerolatency".into()),
                ("g", "30".into()),
            ]],
        };
        let buffer = Arc::new(ReplayBuffer::new(60, 0));
        let h = BufferHandle::new(Arc::clone(&buffer), vec![None]);
        let flags = Flags::default();
        let mut vl = test_loop(&h, &flags);
        let candidates = [c];
        vl.sink.candidates = &candidates;
        let slot = &mut 600;
        let (small, large) = ((64, 48), (96, 54));

        // Almost no history: a larger picture opens the encoder again.
        feed(&mut vl, slot, 30, small);
        feed(&mut vl, slot, 30, large);
        assert_eq!(stream_size(&h), (96, 54));
        assert_eq!(buffer.len(), 30);
        // A smaller one never does. Alt-tab in and out keeps the history.
        feed(&mut vl, slot, 30, small);
        feed(&mut vl, slot, 150, large);
        assert_eq!(stream_size(&h), (96, 54));
        assert_eq!(buffer.len(), 210);

        // 3.5 s of history: a larger picture is scaled, too.
        let larger = (128, 72);
        feed(&mut vl, slot, 10, larger);
        assert_eq!(stream_size(&h), (96, 54));
        assert_eq!(buffer.len(), 220);
        // A save of the whole buffer frees the encoder, but not while a
        // recording runs.
        h.mark_saved(vl.sink.end);
        let (tx, _rx) = mpsc::sync_channel(100);
        buffer.set_tap(Some(tx));
        feed(&mut vl, slot, 10, larger);
        assert_eq!(buffer.len(), 230);
        buffer.set_tap(None);
        feed(&mut vl, slot, 10, larger);
        assert_eq!(stream_size(&h), (128, 72));
        assert_eq!(buffer.len(), 10);
        // A picture that turns to portrait always starts again.
        feed(&mut vl, slot, 150, larger);
        feed(&mut vl, slot, 10, (54, 96));
        assert_eq!(stream_size(&h), (54, 96));
        assert_eq!(buffer.len(), 10);
    }

    #[test]
    fn a_larger_picture_with_the_same_capped_size_keeps_the_encoder() {
        let c = nyxov_encode::Candidate {
            encoder: "libx264",
            backend: nyxov_encode::Backend::Software,
            codec: nyxov_encode::Codec::H264,
            vendor: nyxov_core::Vendor::Nvidia,
            option_sets: vec![vec![("tune", "zerolatency".into())]],
        };
        let buffer = Arc::new(ReplayBuffer::new(60, 0));
        let h = BufferHandle::new(Arc::clone(&buffer), vec![None]);
        let flags = Flags::default();
        let mut vl = test_loop(&h, &flags);
        let candidates = [c];
        vl.sink.candidates = &candidates;
        vl.sink.max_resolution = Some((64, 36));
        let slot = &mut 600;
        feed(&mut vl, slot, 5, (64, 36));
        feed(&mut vl, slot, 5, (128, 72));
        assert_eq!(stream_size(&h), (64, 36));
        assert_eq!(buffer.len(), 10);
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
                    cursor: None,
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
