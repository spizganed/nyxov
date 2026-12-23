//! Audio of the preview player.
//!
//! One mixer thread decodes the audio tracks of the clip, resamples them to
//! 48 kHz F32 stereo, adds them at the gains of the editor and puts the sum
//! in a small ring. One PipeWire thread plays the stream and takes its
//! samples from the ring. The ring counts the frames that PipeWire took.
//! That count is the audio clock: the player shows the video at
//! `base + played / RATE`, so the picture follows the sound.
//!
//! The mix is the same as the one that Save writes: the tracks are added
//! at their gains and a soft limiter bends the peaks. A seek empties the
//! ring and moves the base; the mixer sees the new epoch and seeks its
//! inputs. Each track is placed by its timestamps on the clock of the
//! video stream: a gap in a track, or a track that starts late, plays
//! silence (see [`place`]).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ff::format::Sample;
use ff::format::sample::Type as SampleType;
use ff::software::resampling;
use ff::{ChannelLayout, Rational, codec, decoder, frame, media};
use ffmpeg_next as ff;
#[cfg(target_os = "linux")]
use pipewire as pw;
#[cfg(target_os = "linux")]
use pw::properties::properties;
#[cfg(target_os = "linux")]
use pw::spa;
#[cfg(target_os = "linux")]
use pw::spa::pod::Pod;

/// Output sample rate.
pub const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
/// Frames that the mixer keeps in the ring (100 ms). A gain change is
/// audible after this delay.
const TARGET: usize = RATE as usize / 10;
/// Frames that the mixer adds in one step.
const CHUNK: usize = 1024;
/// Timestamps closer than this to the end of a track (2 ms) join it:
/// rounding in the container is not a gap.
const JITTER: i64 = RATE as i64 / 500;
/// How far a track may lag behind the packets of the other streams in the
/// file (3 s). A track with no packet up to `demuxed - SLACK` is silent
/// up to there. More than the interleave of coarse MP4 files (about 1 s
/// chunks), where real audio arrives later and must not be dropped.
const SLACK: i64 = 3 * RATE as i64;
/// Most silence that one step adds (10 s). Only a broken timestamp jumps
/// further; then the track loses sync instead of taking all memory.
const MAX_PAD: i64 = 10 * RATE as i64;

/// Which tracks in `titles` are a redundant derived `"All"` mix.
/// `"All"` is only redundant when at least one non-`"Mic"` separate track
/// exists (actual per-app split tracks). On clips with only `["All", "Mic"]`,
/// `"All"` is the desktop audio and must stay visible and playable.
pub fn derived_all_tracks<S: AsRef<str>>(titles: &[S]) -> Vec<bool> {
    let derived = nyxov_encode::derived_all(titles);
    let has_split_track = titles
        .iter()
        .enumerate()
        .any(|(i, t)| !derived[i] && !t.as_ref().trim().eq_ignore_ascii_case("mic"));
    if has_split_track {
        derived
    } else {
        vec![false; titles.len()]
    }
}

/// The audio tracks that the preview plays: the indices into `titles`.
/// A track titled "All" is the derived sum of the others, so it is left out
/// when separate per-app tracks exist. A clip with only `["All"]` or
/// `["All", "Mic"]` keeps `"All"`.
pub fn select_tracks<S: AsRef<str>>(titles: &[S]) -> Vec<usize> {
    let separate: Vec<usize> = derived_all_tracks(titles)
        .into_iter()
        .enumerate()
        .filter_map(|(i, derived)| (!derived).then_some(i))
        .collect();
    if separate.is_empty() {
        (0..titles.len()).collect()
    } else {
        separate
    }
}

/// Add `tracks` (interleaved stereo, all as long as `out`) at `gains`.
fn mix_into(out: &mut [f32], tracks: &[Vec<f32>], gains: &[f32]) {
    out.fill(0.0);
    for (track, gain) in tracks.iter().zip(gains) {
        if *gain == 0.0 {
            continue;
        }
        for (o, s) in out.iter_mut().zip(track) {
            *o += s * gain;
        }
    }
    for o in out.iter_mut() {
        *o = nyxov_core::limit::soft_limit(*o);
    }
}

/// Slider position (0 to 1) to a linear gain. The square follows the
/// loudness that people hear better than a linear scale.
pub fn volume_gain(volume: f32, muted: bool) -> f32 {
    if muted {
        0.0
    } else {
        let v = volume.clamp(0.0, 1.0);
        v * v
    }
}

/// Samples that PipeWire has not taken yet, and the clock.
struct Ring {
    /// Interleaved stereo.
    buf: VecDeque<f32>,
    /// Media time of the first frame after the last seek.
    base: Duration,
    /// Source frames consumed since `base` (fractional while speed != 1.0).
    src_frames: f64,
    /// Fractional offset into the front source frame (`0.0..1.0`) when speed != 1.0.
    src_frac: f64,
    /// Counts the seeks. The mixer drops work of an older epoch.
    epoch: u64,
}

/// True when `speed` is effectively normal 1x playback (zero-overhead path).
#[inline]
fn is_normal_speed(speed: f32) -> bool {
    (speed - 1.0).abs() <= 1e-3
}

/// Pull up to `max_frames` stereo frames from `ring` at rate `speed` using
/// linear interpolation. Returns the number of output frames written into `out`
/// (which must hold at least `max_frames * CHANNELS` floats).
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows", test)),
    allow(dead_code)
)]
fn pull_resamp(ring: &mut Ring, max_frames: usize, speed: f64, out: &mut [f32]) -> usize {
    let mut produced = 0usize;
    let mut frac = ring.src_frac;
    let mut consumed = 0.0f64;
    while produced < max_frames {
        let avail_frames = ring.buf.len() / CHANNELS;
        if avail_frames < 2 {
            break;
        }
        let l0 = ring.buf[0];
        let r0 = ring.buf[1];
        let l1 = ring.buf[2];
        let r1 = ring.buf[3];
        let t = frac as f32;
        out[produced * CHANNELS] = l0 + (l1 - l0) * t;
        out[produced * CHANNELS + 1] = r0 + (r1 - r0) * t;
        produced += 1;

        frac += speed;
        let advance = frac.floor() as usize;
        if advance > 0 {
            let drop_frames = advance.min(avail_frames);
            ring.buf.drain(..drop_frames * CHANNELS);
            frac -= advance as f64;
            if frac < 0.0 {
                frac = 0.0;
            }
        }
        consumed += speed;
    }
    ring.src_frac = frac;
    ring.src_frames += consumed;
    produced
}

struct Shared {
    ring: Mutex<Ring>,
    /// The mixer waits here for room in the ring.
    room: Condvar,
    /// Gain of each track, in the order of `Player::open`.
    gains: Mutex<Vec<f32>>,
    /// RMS of the last mixed chunk of each track (before its gain), in the
    /// order of `Player::open`. The activity dots read it.
    levels: Mutex<Vec<f32>>,
    playing: AtomicBool,
    /// Master gain as `f32` bits.
    volume: AtomicU32,
    /// Playback speed multiplier as `f32` bits (clamped to `MIN_SPEED..=MAX_SPEED`).
    speed: AtomicU32,
    /// The PipeWire stream runs.
    streaming: AtomicBool,
    stop: AtomicBool,
    /// No track could be opened: there is no audio clock.
    dead: AtomicBool,
    /// Time in ns that a frame needs from the ring to the speaker: the
    /// delay to the device and the frames queued in the stream.
    out_delay_ns: AtomicI64,
}

/// The audio of one open clip. Drop stops the threads.
pub struct Player {
    shared: Arc<Shared>,
    /// Turns the stepped audio position into a smooth clock (see `Smooth`).
    clock: Mutex<Smooth>,
    #[cfg(target_os = "linux")]
    quit: Option<pw::channel::Sender<()>>,
}

/// The audio output takes samples in bursts (an 8 ms chunk on Windows, a
/// PipeWire quantum of about 21 ms on Linux, several at once), so the
/// counted position moves in steps. Video timed by the steps shows two
/// frames between two paints and drops one. `Smooth` runs on the wall
/// clock from the last anchor, pulls toward the audio by a tenth of the
/// gap per call, never goes back while playing, and anchors again when
/// the gap passes `RESYNC` (a seek, a stall, a start).
#[derive(Default)]
struct Smooth {
    /// Wall time and media time of the anchor.
    anchor: Option<(Instant, Duration)>,
    /// The last time returned, so the clock never runs backwards.
    last: Duration,
}

const RESYNC: f64 = 0.05;

impl Smooth {
    fn at(&mut self, raw: Duration, playing: bool, speed: f32, now: Instant) -> Duration {
        let Some((at, pos)) = self.anchor.filter(|_| playing) else {
            self.anchor = playing.then_some((now, raw));
            self.last = raw;
            return raw;
        };
        let smooth = pos + now.saturating_duration_since(at).mul_f32(speed);
        let gap = raw.as_secs_f64() - smooth.as_secs_f64();
        if gap.abs() > RESYNC {
            self.anchor = Some((now, raw));
            self.last = raw;
            return raw;
        }
        // Move the anchor a tenth of the gap toward the audio.
        let nudge = gap / 10.0;
        let pos = if nudge >= 0.0 {
            pos + Duration::from_secs_f64(nudge)
        } else {
            pos.saturating_sub(Duration::from_secs_f64(-nudge))
        };
        self.anchor = Some((at, pos));
        let out = (pos + now.saturating_duration_since(at).mul_f32(speed)).max(self.last);
        self.last = out;
        out
    }
}

impl Player {
    /// Play `streams` (stream indices of the file) of `path` from `start`.
    /// `gains` has one entry for each stream. The player is paused.
    pub fn open(path: PathBuf, streams: Vec<usize>, gains: Vec<f32>, start: Duration) -> Self {
        let shared = Arc::new(Shared {
            ring: Mutex::new(Ring {
                buf: VecDeque::new(),
                base: start,
                src_frames: 0.0,
                src_frac: 0.0,
                epoch: 1,
            }),
            room: Condvar::new(),
            gains: Mutex::new(gains),
            levels: Mutex::new(Vec::new()),
            playing: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            speed: AtomicU32::new(1.0f32.to_bits()),
            streaming: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            out_delay_ns: AtomicI64::new(0),
        });
        let s = shared.clone();
        let _ = std::thread::Builder::new()
            .name("nyxov-ui-mix".into())
            .spawn(move || mix_loop(&path, &streams, &s));
        #[cfg(target_os = "linux")]
        {
            let (quit_tx, quit_rx) = pw::channel::channel::<()>();
            let s = shared.clone();
            let spawned = std::thread::Builder::new()
                .name("nyxov-ui-pw".into())
                .spawn(move || {
                    if let Err(e) = pw_loop(&s, quit_rx) {
                        log::warn!("preview audio: {e}");
                    }
                    s.streaming.store(false, Ordering::Relaxed);
                });
            Self {
                shared,
                clock: Mutex::default(),
                quit: spawned.is_ok().then_some(quit_tx),
            }
        }
        #[cfg(target_os = "windows")]
        {
            let s = shared.clone();
            let _ = std::thread::Builder::new()
                .name("nyxov-ui-rodio".into())
                .spawn(move || {
                    if let Err(e) = rodio_loop(&s) {
                        log::warn!("preview audio: {e}");
                    }
                    s.streaming.store(false, Ordering::Relaxed);
                });
            Self {
                shared,
                clock: Mutex::default(),
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            Self {
                shared,
                clock: Mutex::default(),
            }
        }
    }

    /// True while PipeWire plays the stream. Then `position` is the clock.
    pub fn ready(&self) -> bool {
        self.shared.streaming.load(Ordering::Relaxed) && !self.shared.dead.load(Ordering::Relaxed)
    }

    /// The audio clock: the media time at the speaker. The ring counts the
    /// source frames that PipeWire took, so the output delay is subtracted.
    pub fn position(&self) -> Duration {
        let speed = f32::from_bits(self.shared.speed.load(Ordering::Relaxed));
        let raw = {
            let ring = self.shared.ring.lock().expect("ring lock");
            let played = ring.src_frames / f64::from(RATE);
            let delay =
                self.shared.out_delay_ns.load(Ordering::Relaxed) as f64 / 1e9 * f64::from(speed);
            ring.base + Duration::from_secs_f64((played - delay).max(0.0))
        };
        let playing = self.shared.playing.load(Ordering::Relaxed);
        self.clock
            .lock()
            .expect("clock lock")
            .at(raw, playing, speed, Instant::now())
    }

    pub fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Relaxed);
    }

    /// Set playback speed multiplier (`MIN_SPEED..=MAX_SPEED`).
    /// Normal `1.0` uses the zero-overhead direct drain path.
    pub fn set_speed(&self, speed: f32) {
        let clamped = if speed.is_finite() {
            speed.clamp(
                nyxov_core::effects::MIN_SPEED,
                nyxov_core::effects::MAX_SPEED,
            )
        } else {
            1.0
        };
        self.shared
            .speed
            .store(clamped.to_bits(), Ordering::Relaxed);
        if is_normal_speed(clamped)
            && let Ok(mut ring) = self.shared.ring.lock()
        {
            ring.src_frac = 0.0;
        }
        if let Ok(mut clock) = self.clock.lock() {
            *clock = Smooth::default();
        }
    }

    /// Move to `to`: drop the queued samples and start the clock there.
    pub fn seek(&self, to: Duration) {
        let mut ring = self.shared.ring.lock().expect("ring lock");
        ring.buf.clear();
        ring.base = to;
        ring.src_frames = 0.0;
        ring.src_frac = 0.0;
        ring.epoch += 1;
        self.shared.room.notify_all();
        *self.clock.lock().expect("clock lock") = Smooth::default();
    }

    /// RMS level of each track in the order of `open`, from the samples
    /// the mixer decoded last. Empty while paused.
    pub fn levels(&self) -> Vec<f32> {
        if !self.shared.playing.load(Ordering::Relaxed) {
            return Vec::new();
        }
        self.shared.levels.lock().expect("levels lock").clone()
    }

    pub fn set_gains(&self, gains: Vec<f32>) {
        *self.shared.gains.lock().expect("gains lock") = gains;
    }

    /// Master gain (see `volume_gain`).
    pub fn set_volume(&self, gain: f32) {
        self.shared.volume.store(gain.to_bits(), Ordering::Relaxed);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Silence at once: the stream may outlive the drop by a few cycles.
        self.shared.playing.store(false, Ordering::Relaxed);
        {
            // Under the lock, so the mixer cannot miss it before it waits.
            let _ring = self.shared.ring.lock();
            self.shared.stop.store(true, Ordering::Relaxed);
        }
        self.shared.room.notify_all();
        #[cfg(target_os = "linux")]
        if let Some(quit) = &self.quit {
            let _ = quit.send(());
        }
    }
}

/// One audio stream: decoder and resampler. The demuxer is shared, see
/// [`fill_all`].
struct TrackInput {
    index: usize,
    decoder: decoder::Audio,
    time_base: Rational,
    /// Media time 0 (the start of the video stream) in seconds.
    origin: f64,
    rs: Option<resampling::Context>,
    /// Interleaved stereo at `RATE`.
    buf: VecDeque<f32>,
    /// Media frame (at `RATE`) right after the end of `buf`.
    next: i64,
    eof_sent: bool,
    done: bool,
}

/// Media frame (at `RATE`) of timestamp `ts` in `tb`, from `origin` (s).
/// `None` for a broken time base.
fn frame_of(ts: i64, tb: Rational, origin: f64) -> Option<i64> {
    let frame = (ts as f64 * f64::from(tb) - origin) * f64::from(RATE);
    frame.is_finite().then(|| frame.round() as i64)
}

/// Put interleaved stereo `data` that starts at media frame `at` after
/// `buf`, which ends at frame `next`. A gap before `at` is silence; frames
/// before `next` (the time before a seek target, an overlap) are dropped.
fn place(buf: &mut VecDeque<f32>, next: &mut i64, at: i64, data: &[f32]) {
    let at = if at.abs_diff(*next) <= JITTER as u64 {
        *next
    } else {
        at
    };
    if at > *next {
        let pad = at.saturating_sub(*next).min(MAX_PAD) as usize;
        buf.resize(buf.len() + pad * CHANNELS, 0.0);
        *next = at;
    }
    let frames = (data.len() / CHANNELS) as i64;
    let cut = next.saturating_sub(at).min(frames);
    buf.extend(&data[cut as usize * CHANNELS..frames as usize * CHANNELS]);
    *next = (*next).max(at.saturating_add(frames));
}

impl TrackInput {
    fn open(
        ictx: &ff::format::context::Input,
        stream: usize,
        origin: f64,
    ) -> Result<Self, ff::Error> {
        let (decoder, time_base) = {
            let s = ictx.stream(stream).ok_or(ff::Error::StreamNotFound)?;
            if s.parameters().medium() != media::Type::Audio {
                return Err(ff::Error::StreamNotFound);
            }
            let dec = codec::context::Context::from_parameters(s.parameters())?
                .decoder()
                .audio()?;
            (dec, s.time_base())
        };
        Ok(Self {
            index: stream,
            decoder,
            time_base,
            origin,
            rs: None,
            buf: VecDeque::new(),
            next: 0,
            eof_sent: false,
            done: false,
        })
    }

    /// Reset after the demuxer seeked to `to`. `failed` is the seek result.
    fn seek(&mut self, to: Duration, failed: bool) {
        self.done = failed;
        self.decoder.flush();
        self.rs = None;
        self.buf.clear();
        self.next = (to.as_secs_f64() * f64::from(RATE)).round() as i64;
        self.eof_sent = false;
    }

    /// The other streams of the file reached media frame `demuxed`: this
    /// track has no sound up to `demuxed - SLACK`.
    fn silent_until(&mut self, demuxed: i64) {
        let to = demuxed.saturating_sub(SLACK);
        if !self.done && to > self.next {
            place(&mut self.buf, &mut self.next, to, &[]);
        }
    }

    /// Take the decoded frames until `buf` holds `frames` frames or the
    /// decoder wants a packet.
    fn drain(&mut self, frames: usize) {
        let mut f = frame::Audio::empty();
        while self.buf.len() < frames * CHANNELS && !self.done {
            match self.decoder.receive_frame(&mut f) {
                Ok(()) => {
                    if self.push(&mut f).is_err() {
                        self.done = true;
                    }
                }
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    self.done = self.eof_sent;
                    break;
                }
                Err(_) => self.done = true,
            }
        }
    }

    fn push(&mut self, f: &mut frame::Audio) -> Result<(), ff::Error> {
        if f.channel_layout().bits() == 0 {
            f.set_channel_layout(ChannelLayout::default(i32::from(f.channels())));
        }
        let at = f
            .timestamp()
            .or(f.pts())
            .and_then(|ts| frame_of(ts, self.time_base, self.origin))
            .unwrap_or(self.next);
        if self.rs.is_none() {
            self.rs = Some(resampling::Context::get(
                f.format(),
                f.channel_layout(),
                f.rate(),
                Sample::F32(SampleType::Packed),
                ChannelLayout::STEREO,
                RATE,
            )?);
        }
        let rs = self.rs.as_mut().expect("resampler set above");
        let delay = rs.delay().map_or(0, |d| d.output).max(0) as usize;
        let cap = f.samples() * RATE as usize / f.rate().max(1) as usize + delay + 256;
        let mut conv =
            frame::Audio::new(Sample::F32(SampleType::Packed), cap, ChannelLayout::STEREO);
        conv.set_rate(RATE);
        rs.run(f, &mut conv)?;
        let n = conv.samples();
        if n == 0 {
            return Ok(());
        }
        place(
            &mut self.buf,
            &mut self.next,
            at,
            &conv.plane::<f32>(0)[..n * CHANNELS],
        );
        Ok(())
    }

    /// Take `frames` frames. A track that ended gives silence.
    fn take(&mut self, frames: usize) -> Vec<f32> {
        let n = (frames * CHANNELS).min(self.buf.len());
        let mut out: Vec<f32> = self.buf.drain(..n).collect();
        out.resize(frames * CHANNELS, 0.0);
        out
    }
}

/// Decode until every live track holds `frames` frames. One demuxer feeds
/// all decoders.
fn fill_all(
    ictx: &mut ff::format::context::Input,
    inputs: &mut [(usize, TrackInput)],
    frames: usize,
) {
    loop {
        let mut need = false;
        for (_, t) in inputs.iter_mut() {
            t.drain(frames);
            need |= !t.done && t.buf.len() < frames * CHANNELS;
        }
        if !need {
            return;
        }
        let mut packet = ff::Packet::empty();
        match packet.read(ictx) {
            Ok(()) => {
                if let Some(s) = ictx.stream(packet.stream())
                    && let Some(ts) = packet.dts().or(packet.pts())
                    && let Some((_, t)) = inputs.first()
                    && let Some(demuxed) = frame_of(ts, s.time_base(), t.origin)
                {
                    inputs.iter_mut().for_each(|(_, t)| t.silent_until(demuxed));
                }
                if let Some((_, t)) = inputs.iter_mut().find(|(_, t)| t.index == packet.stream()) {
                    let _ = t.decoder.send_packet(&packet);
                    // Take every frame now, even past `frames`: a decoder
                    // left holding one refuses the next packet (EAGAIN).
                    t.drain(usize::MAX / CHANNELS);
                }
            }
            Err(ff::Error::Eof) => {
                for (_, t) in inputs.iter_mut() {
                    let _ = t.decoder.send_eof();
                    t.eof_sent = true;
                }
            }
            Err(_) => inputs.iter_mut().for_each(|(_, t)| t.done = true),
        }
    }
}

fn mix_loop(path: &Path, streams: &[usize], sh: &Shared) {
    crate::media::init();
    let mut ictx = match nyxov_encode::open_local(path) {
        Ok(ictx) => ictx,
        Err(e) => {
            log::warn!("preview audio: {e}");
            sh.dead.store(true, Ordering::Relaxed);
            return;
        }
    };
    // Media time 0 is the start of the video stream, as in the picture.
    let origin = ictx
        .streams()
        .best(media::Type::Video)
        .or_else(|| ictx.stream(*streams.first()?))
        .map(|s| s.start_time().max(0) as f64 * f64::from(s.time_base()))
        .filter(|o| o.is_finite())
        .unwrap_or(0.0);
    let mut inputs: Vec<(usize, TrackInput)> = Vec::new();
    for (n, &stream) in streams.iter().enumerate() {
        match TrackInput::open(&ictx, stream, origin) {
            Ok(input) => inputs.push((n, input)),
            Err(e) => log::warn!("preview audio: stream {stream} not played: {e}"),
        }
    }
    if inputs.is_empty() {
        sh.dead.store(true, Ordering::Relaxed);
        return;
    }
    let mut epoch = 0;
    let mut out = vec![0.0f32; CHUNK * CHANNELS];
    loop {
        let base = {
            let mut ring = sh.ring.lock().expect("ring lock");
            loop {
                if sh.stop.load(Ordering::Relaxed) {
                    return;
                }
                if ring.epoch != epoch || ring.buf.len() < TARGET * CHANNELS {
                    break;
                }
                ring = sh.room.wait(ring).expect("ring lock");
            }
            if ring.epoch != epoch {
                epoch = ring.epoch;
                Some(ring.base)
            } else {
                None
            }
        };
        if let Some(base) = base {
            let ts = ((origin + base.as_secs_f64()) * 1e6) as i64;
            let failed = ictx.seek(ts, ..ts).is_err();
            for (_, input) in &mut inputs {
                input.seek(base, failed);
            }
        }
        fill_all(&mut ictx, &mut inputs, CHUNK);
        let tracks: Vec<Vec<f32>> = inputs.iter_mut().map(|(_, i)| i.take(CHUNK)).collect();
        {
            let mut levels = sh.levels.lock().expect("levels lock");
            levels.resize(streams.len(), 0.0);
            for ((n, _), track) in inputs.iter().zip(&tracks) {
                levels[*n] = rms(track);
            }
        }
        let gains: Vec<f32> = {
            let all = sh.gains.lock().expect("gains lock");
            inputs
                .iter()
                .map(|(n, _)| all.get(*n).copied().unwrap_or(1.0))
                .collect()
        };
        mix_into(&mut out, &tracks, &gains);
        let mut ring = sh.ring.lock().expect("ring lock");
        if ring.epoch == epoch {
            ring.buf.extend(&out);
        }
    }
}

/// Root mean square of `samples`, 0 for none.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

#[cfg(target_os = "linux")]
fn format_pod() -> Vec<u8> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(CHANNELS as u32);
    let mut pos = [0u32; spa::sys::SPA_AUDIO_MAX_CHANNELS as usize];
    pos[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    pos[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(pos);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .expect("audio format pod serializes")
    .0
    .into_inner()
}

const RETRY_BASE: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(2);
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const RODIO_STALL_TIMEOUT: Duration = Duration::from_millis(500);

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
fn retry_delay(attempt: u32) -> Duration {
    let factor = 1u32.checked_shl(attempt.min(4)).unwrap_or(16);
    RETRY_BASE.saturating_mul(factor).min(RETRY_MAX)
}

#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
fn sleep_or_stop(sh: &Shared, delay: Duration) {
    let mut left = delay;
    let step = Duration::from_millis(20);
    while !left.is_zero() && !sh.stop.load(Ordering::Relaxed) {
        let s = left.min(step);
        std::thread::sleep(s);
        left = left.saturating_sub(s);
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn stream_stalled(stalled_for: Duration, limit: Duration) -> bool {
    stalled_for >= limit
}

#[cfg(target_os = "linux")]
fn pw_loop(sh: &Arc<Shared>, quit_rx: pw::channel::Receiver<()>) -> Result<(), pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let quit = mainloop.clone();
    let _attached = quit_rx.attach(mainloop.loop_(), move |()| quit.quit());
    let mut attempt = 0u32;
    while !sh.stop.load(Ordering::Relaxed) {
        match pw_session(sh, &mainloop) {
            Ok(()) => {
                // Core error or stop request exited the loop.
                if sh.stop.load(Ordering::Relaxed) {
                    break;
                }
                attempt = 0;
            }
            Err(e) => {
                log::warn!("preview audio: {e}");
                attempt = attempt.saturating_add(1);
            }
        }
        sh.streaming.store(false, Ordering::Relaxed);
        sleep_or_stop(sh, retry_delay(attempt));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn pw_session(sh: &Arc<Shared>, mainloop: &pw::main_loop::MainLoopRc) -> Result<(), pw::Error> {
    let context = pw::context::ContextRc::new(mainloop, None)?;
    let core = context.connect_rc(None)?;
    let err_quit = mainloop.clone();
    let _core_listener = core
        .add_listener_local()
        .error(move |id, _seq, res, message| {
            if id == pw::core::PW_ID_CORE {
                log::warn!("preview audio: {message} ({res})");
                err_quit.quit();
            }
        })
        .register();
    let props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Movie",
        *pw::keys::NODE_NAME => "nyxov-preview",
        *pw::keys::APP_NAME => "Nyxov",
    };
    let stream = pw::stream::StreamRc::new(core.clone(), "nyxov-preview", props)?;
    let err_stream_quit = mainloop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(sh.clone())
        .state_changed(move |_, sh, _old, new| {
            let streaming = matches!(new, pw::stream::StreamState::Streaming);
            sh.streaming.store(streaming, Ordering::Relaxed);
            if matches!(new, pw::stream::StreamState::Error(_)) {
                log::warn!("preview audio: stream error state; reconnecting");
                err_stream_quit.quit();
            }
        })
        .process(on_process)
        .register()?;
    let bytes = format_pod();
    let pod = Pod::from_bytes(&bytes).expect("valid pod");
    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut [pod],
    )?;
    mainloop.run();
    Ok(())
}

#[cfg(target_os = "linux")]
fn on_process(stream: &pw::stream::Stream, sh: &mut Arc<Shared>) {
    // Without RT_PROCESS this runs on the main loop thread, the same thread
    // as the other callbacks, so the listener data has one user at a time.
    if let Ok(t) = stream.time() {
        let rate = t.rate();
        if rate.denom > 0 {
            let delay_s = t.delay() as f64 * f64::from(rate.num) / f64::from(rate.denom);
            let queued_s =
                t.queued() as f64 / (CHANNELS * size_of::<f32>()) as f64 / f64::from(RATE);
            let ns = ((delay_s + queued_s).max(0.0) * 1e9) as i64;
            sh.out_delay_ns.store(ns, Ordering::Relaxed);
        }
    }
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let requested = buffer.requested() as usize;
    let Some(data) = buffer.datas_mut().first_mut() else {
        return;
    };
    let stride = CHANNELS * size_of::<f32>();
    let frames = {
        let Some(bytes) = data.data() else { return };
        let cap = bytes.len() / stride;
        let frames = if requested > 0 {
            requested.min(cap)
        } else {
            cap
        };
        let gain = f32::from_bits(sh.volume.load(Ordering::Relaxed));
        let speed = f32::from_bits(sh.speed.load(Ordering::Relaxed));
        let mut taken = 0;
        let mut ring = sh.ring.try_lock().ok();
        let playing = sh.playing.load(Ordering::Relaxed);
        if let (true, Some(ring)) = (playing, ring.as_mut()) {
            if is_normal_speed(speed) {
                taken = frames.min(ring.buf.len() / CHANNELS);
                for (i, s) in ring.buf.drain(..taken * CHANNELS).enumerate() {
                    bytes[i * 4..i * 4 + 4].copy_from_slice(&(s * gain).to_le_bytes());
                }
                ring.src_frames += taken as f64;
            } else {
                let mut tmp = vec![0.0f32; frames * CHANNELS];
                taken = pull_resamp(ring, frames, f64::from(speed), &mut tmp);
                for (i, s) in tmp[..taken * CHANNELS].iter().enumerate() {
                    bytes[i * 4..i * 4 + 4].copy_from_slice(&(s * gain).to_le_bytes());
                }
            }
            sh.room.notify_one();
        }
        bytes[taken * stride..frames * stride].fill(0);
        frames
    };
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = stride as i32;
    *chunk.size_mut() = (frames * stride) as u32;
}

#[cfg(target_os = "windows")]
struct RingSource {
    shared: Arc<Shared>,
    pulls: Arc<AtomicU64>,
    channel: usize,
    /// `playing`, read at the left sample only: a pause between the two
    /// samples of a frame would swap left and right after it.
    on: bool,
    right: bool,
    /// Samples taken from the ring in one lock, so the mixer thread does
    /// not lock per sample.
    chunk: std::collections::VecDeque<f32>,
}

#[cfg(target_os = "windows")]
const RING_CHUNK: usize = 768;

#[cfg(target_os = "windows")]
impl Iterator for RingSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.shared.stop.load(Ordering::Relaxed) {
            return None;
        }
        self.pulls.fetch_add(1, Ordering::Relaxed);
        // Keep the chunk while paused: dropping an odd count would swap
        // the stereo channels.
        if !self.right {
            self.on = self.shared.playing.load(Ordering::Relaxed);
        }
        self.right = !self.right;
        if !self.on {
            return Some(0.0);
        }
        let gain = f32::from_bits(self.shared.volume.load(Ordering::Relaxed));
        // `right` is flipped above: a new chunk starts at a left sample only.
        if self.chunk.is_empty() && self.right {
            let speed = f32::from_bits(self.shared.speed.load(Ordering::Relaxed));
            let mut ring = self.shared.ring.lock().ok()?;
            if is_normal_speed(speed) {
                let take = ring.buf.len().min(RING_CHUNK);
                self.chunk.extend(ring.buf.drain(..take));
                let frames = (self.channel + take) / CHANNELS;
                self.channel = (self.channel + take) % CHANNELS;
                if frames > 0 {
                    ring.src_frames += frames as f64;
                    self.shared.room.notify_one();
                }
            } else {
                let max_frames = RING_CHUNK / CHANNELS;
                let mut tmp = vec![0.0f32; max_frames * CHANNELS];
                let produced = pull_resamp(&mut ring, max_frames, f64::from(speed), &mut tmp);
                if produced > 0 {
                    self.chunk
                        .extend(tmp[..produced * CHANNELS].iter().copied());
                    self.shared.room.notify_one();
                }
            }
        }
        Some(self.chunk.pop_front().map_or(0.0, |s| s * gain))
    }
}

#[cfg(target_os = "windows")]
impl rodio::Source for RingSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> std::num::NonZero<u16> {
        std::num::NonZero::new(CHANNELS as u16).expect("non-zero channels")
    }

    fn sample_rate(&self) -> std::num::NonZero<u32> {
        std::num::NonZero::new(RATE).expect("non-zero rate")
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(target_os = "windows")]
fn rodio_loop(sh: &Arc<Shared>) -> Result<(), String> {
    let mut attempt = 0u32;
    let mut warned = false;
    while !sh.stop.load(Ordering::Relaxed) {
        let sink = match rodio::DeviceSinkBuilder::open_default_sink() {
            Ok(s) => s,
            Err(e) => {
                sh.streaming.store(false, Ordering::Relaxed);
                if !warned {
                    log::warn!("preview audio: output unavailable ({e}); retrying");
                    warned = true;
                }
                sleep_or_stop(sh, retry_delay(attempt));
                attempt = attempt.saturating_add(1);
                continue;
            }
        };
        if warned {
            log::info!("preview audio: output recovered");
            warned = false;
        }
        attempt = 0;
        let pulls = Arc::new(AtomicU64::new(0));
        let player = rodio::Player::connect_new(sink.mixer());
        player.append(RingSource {
            shared: sh.clone(),
            pulls: pulls.clone(),
            channel: 0,
            on: false,
            right: false,
            chunk: Default::default(),
        });
        sh.streaming.store(true, Ordering::Relaxed);
        let mut last_count = 0u64;
        let mut last_pull = Instant::now();
        while !sh.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
            let count = pulls.load(Ordering::Relaxed);
            if count != last_count {
                last_count = count;
                last_pull = Instant::now();
            } else if player.empty() || stream_stalled(last_pull.elapsed(), RODIO_STALL_TIMEOUT) {
                sh.streaming.store(false, Ordering::Relaxed);
                log::warn!("preview audio: output stream stalled; reopening default device");
                warned = true;
                break;
            }
        }
        sh.streaming.store(false, Ordering::Relaxed);
        drop(player);
        drop(sink);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_puts_samples_at_their_time() {
        let (mut buf, mut next) = (VecDeque::new(), 1000);
        let tone = |v: f32, frames: usize| vec![v; frames * CHANNELS];
        // Before the seek target: only the part from frame 1000 stays.
        place(&mut buf, &mut next, 800, &tone(0.1, 400));
        assert_eq!((buf.len(), next), (200 * CHANNELS, 1200));
        // 2 ms off: joins the end. Then a 500-frame gap plays silence.
        place(&mut buf, &mut next, 1200 + JITTER, &tone(0.2, 100));
        place(&mut buf, &mut next, 1800, &tone(0.3, 100));
        assert_eq!(next, 1900);
        let frames: Vec<f32> = buf.iter().step_by(CHANNELS).copied().collect();
        assert_eq!(frames.len(), 900);
        assert!(frames[..200].iter().all(|s| *s == 0.1));
        assert!(frames[200..300].iter().all(|s| *s == 0.2));
        assert!(frames[300..800].iter().all(|s| *s == 0.0));
        assert!(frames[800..].iter().all(|s| *s == 0.3));
        // Wholly before the end (an overlap): dropped, the end stays.
        place(&mut buf, &mut next, 0, &tone(0.4, 100));
        assert_eq!((buf.len(), next), (900 * CHANNELS, 1900));
    }

    #[test]
    fn late_track_starts_with_silence() {
        // A track that starts 5 s into the clip, played from 0. The other
        // streams of the file reach 5 s before its first packet comes.
        let (mut buf, mut next) = (VecDeque::new(), 0);
        for demuxed in (960..=240_000).step_by(960) {
            let to = demuxed - SLACK;
            if to > next {
                place(&mut buf, &mut next, to, &[]);
            }
        }
        assert_eq!(next, 240_000 - SLACK);
        place(&mut buf, &mut next, 240_000, &[0.5; 960 * CHANNELS]);
        assert_eq!(buf.len(), (240_000 + 960) * CHANNELS);
        assert!(buf.iter().take(240_000 * CHANNELS).all(|s| *s == 0.0));
        assert!(buf.iter().skip(240_000 * CHANNELS).all(|s| *s == 0.5));
    }

    #[test]
    fn one_second_interleave_lag_keeps_audio() {
        // Video packets reach 1 s before the first audio chunk arrives.
        let (mut buf, mut next) = (VecDeque::new(), 0);
        for demuxed in (960..=48_000).step_by(960) {
            let to = demuxed - SLACK;
            if to > next {
                place(&mut buf, &mut next, to, &[]);
            }
        }
        assert_eq!(next, 0);
        place(&mut buf, &mut next, 0, &[0.5; 48_000 * CHANNELS]);
        assert_eq!(buf.len(), 48_000 * CHANNELS);
        assert!(buf.iter().all(|s| *s == 0.5));
    }

    #[test]
    fn all_track_is_skipped_when_separate_tracks_exist() {
        assert_eq!(select_tracks(&["All", "Game", "Mic"]), [1, 2]);
        assert_eq!(select_tracks(&["Game", " all ", "Mic"]), [0, 1, 2]);
        assert_eq!(select_tracks(&["Game"]), [0]);
    }

    #[test]
    fn only_track_plays_even_when_titled_all() {
        assert_eq!(select_tracks(&["All"]), [0]);
        assert_eq!(select_tracks(&["All", "Mic"]), [0, 1]);
        assert_eq!(select_tracks::<&str>(&[]), Vec::<usize>::new());
    }

    #[test]
    fn mix_adds_tracks_at_their_gains() {
        let mut out = [0.0; 4];
        let a = vec![0.2, 0.2, 0.4, 0.4];
        let b = vec![0.1, -0.1, 0.1, -0.1];
        mix_into(&mut out, &[a, b], &[1.0, 0.5]);
        let want = [0.25, 0.15, 0.45, 0.35];
        for (o, w) in out.iter().zip(want) {
            assert!((o - w).abs() < 1e-6, "{out:?}");
        }
    }

    #[test]
    fn muted_track_is_silent_and_sum_is_limited() {
        let mut out = [0.0; 2];
        mix_into(&mut out, &[vec![0.9, 0.9], vec![0.9, 0.9]], &[1.0, 0.0]);
        assert!((out[0] - nyxov_core::limit::soft_limit(0.9)).abs() < 1e-6);
        mix_into(&mut out, &[vec![3.0, -3.0]], &[1.0]);
        assert!(out[0] <= 1.0 && out[0] > 0.99 && out[1] >= -1.0);
    }

    #[test]
    fn volume_curve() {
        assert_eq!(volume_gain(1.0, false), 1.0);
        assert_eq!(volume_gain(0.5, false), 0.25);
        assert_eq!(volume_gain(1.0, true), 0.0);
        assert_eq!(volume_gain(2.0, false), 1.0);
    }
}

#[cfg(test)]
mod smooth_tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn steps_become_a_smooth_clock_that_never_runs_back() {
        let t0 = Instant::now();
        let mut c = Smooth::default();
        assert_eq!(c.at(ms(0), true, 1.0, t0), ms(0));
        let mut prev = Duration::ZERO;
        // The audio jumps 24 ms every 24 ms, read every 4 ms.
        for i in 1..=300u64 {
            let wall = ms(i * 4);
            let raw = ms((i * 4) / 24 * 24);
            let out = c.at(raw, true, 1.0, t0 + wall);
            assert!(out >= prev, "ran back at {i}");
            assert!(out.abs_diff(wall) <= ms(30), "{out:?} vs wall {wall:?}");
            assert!(out - prev <= ms(8), "jumped {:?} at {i}", out - prev);
            prev = out;
        }
    }

    #[test]
    fn a_big_gap_or_a_pause_anchors_again() {
        let t0 = Instant::now();
        let mut c = Smooth::default();
        c.at(ms(0), true, 1.0, t0);
        assert_eq!(c.at(ms(5000), true, 1.0, t0 + ms(10)), ms(5000));
        assert_eq!(c.at(ms(700), false, 1.0, t0 + ms(20)), ms(700));
        assert_eq!(c.at(ms(700), true, 1.0, t0 + ms(30)), ms(700));
    }

    #[test]
    fn pull_resamp_interpolates_half_and_double_speed() {
        let mut buf = VecDeque::new();
        for i in 0..20 {
            let v = i as f32;
            buf.push_back(v);
            buf.push_back(v);
        }
        let mut ring = Ring {
            buf,
            base: Duration::ZERO,
            src_frames: 0.0,
            src_frac: 0.0,
            epoch: 1,
        };
        let mut out = [0.0f32; 8];
        let n = pull_resamp(&mut ring, 4, 0.5, &mut out);
        assert_eq!(n, 4);
        assert!((out[0] - 0.0).abs() < 1e-6);
        assert!((out[2] - 0.5).abs() < 1e-6);
        assert!((out[4] - 1.0).abs() < 1e-6);
        assert!((out[6] - 1.5).abs() < 1e-6);
        assert!((ring.src_frames - 2.0).abs() < 1e-6);

        let n2 = pull_resamp(&mut ring, 2, 2.0, &mut out);
        assert_eq!(n2, 2);
        assert!((out[0] - 2.0).abs() < 1e-6);
        assert!((out[2] - 4.0).abs() < 1e-6);
        assert!((ring.src_frames - 6.0).abs() < 1e-6);
    }

    #[test]
    fn retry_delay_backs_off_and_caps() {
        assert_eq!(retry_delay(0), ms(250));
        assert_eq!(retry_delay(1), ms(500));
        assert_eq!(retry_delay(2), ms(1000));
        assert_eq!(retry_delay(3), ms(2000));
        assert_eq!(retry_delay(99), ms(2000));
    }

    #[test]
    fn stream_stalled_triggers_at_limit() {
        assert!(!stream_stalled(ms(499), ms(500)));
        assert!(stream_stalled(ms(500), ms(500)));
        assert!(stream_stalled(ms(900), ms(500)));
    }
}
