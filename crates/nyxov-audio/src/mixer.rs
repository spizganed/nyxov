//! Track mixer: sums the captured streams of each track into fixed blocks.
//!
//! The mixer has no I/O. Time comes in as `pts_ns` on `CLOCK_MONOTONIC`
//! (see [`crate::monotonic_ns`]), the same clock as the video frames.

use std::collections::{HashMap, VecDeque};

use crate::rules::Track;

/// Sample rate of all tracks.
pub const SAMPLE_RATE: u32 = 48_000;
/// Interleaved channels (stereo).
pub const CHANNELS: usize = 2;
/// Frames in one block: 20 ms, one Opus frame.
pub const BLOCK_FRAMES: usize = 960;
/// Length of one block in nanoseconds.
pub const BLOCK_NS: i64 = 20_000_000;

/// A source that jumps by more than this many frames from its expected
/// position (a gap in the stream, a device restart) starts again at its new
/// pts.
const RESYNC_FRAMES: i64 = BLOCK_FRAMES as i64;
/// Between this many frames (10 ms, above normal timestamp jitter) and [`RESYNC_FRAMES`] off, a source is
/// pulled back by one frame per chunk instead of a jump. This follows clock
/// drift without a hole or an overlap. Smaller jitter is ignored.
const DRIFT_FRAMES: i64 = 480;
/// Samples further than this ahead of the next block are dropped. This
/// limits memory when a pts is wrong.
const MAX_AHEAD_FRAMES: i64 = 2 * SAMPLE_RATE as i64;

/// Samples of one block. `Silent` holds nothing and derefs to zeros.
#[derive(Debug, Clone, PartialEq)]
pub enum Samples {
    Silent,
    Data(Vec<f32>),
}

static ZEROS: [f32; BLOCK_FRAMES * CHANNELS] = [0.0; BLOCK_FRAMES * CHANNELS];

impl std::ops::Deref for Samples {
    type Target = [f32];
    fn deref(&self) -> &[f32] {
        match self {
            Samples::Silent => &ZEROS,
            Samples::Data(v) => v,
        }
    }
}

impl Samples {
    /// True when the block is known to be all zeros without scanning it.
    pub fn is_silent(&self) -> bool {
        matches!(self, Samples::Silent)
    }
}

/// One mixed block of one track.
#[derive(Debug, Clone, PartialEq)]
pub struct MixedBlock {
    pub track: Track,
    /// Time of the first frame, on `CLOCK_MONOTONIC`.
    pub pts_ns: i64,
    /// `BLOCK_FRAMES * CHANNELS` interleaved samples in `[-1, 1]`.
    pub samples: Samples,
}

/// The longest hole that silence fills: 10 s. After a longer one the PC
/// slept (the clock of Windows goes on in that time), and the video has a
/// hole there too: all tracks go on now.
const MAX_CATCH_UP_BLOCKS: i64 = 10_000_000_000 / BLOCK_NS;

#[derive(Debug)]
struct TrackMix {
    track: Track,
    /// Index of the next block to emit.
    next_block: i64,
    /// Summed samples from the start of `next_block`.
    acc: VecDeque<f32>,
}

impl TrackMix {
    /// Add `samples` that start at frame `first` of the mixer.
    fn add(&mut self, first: i64, samples: &[f32]) {
        let frames = (samples.len() / CHANNELS) as i64;
        let base = self.next_block * BLOCK_FRAMES as i64;
        // Frame offsets from `base`: frames before the next block are
        // late, frames from `MAX_AHEAD_FRAMES` on are too far ahead.
        let start = (first - base).max(0);
        let end = (first + frames - base).min(MAX_AHEAD_FRAMES);
        if end <= start {
            return;
        }
        let (lo, hi) = (start as usize * CHANNELS, end as usize * CHANNELS);
        if self.acc.len() < hi {
            self.acc.resize(hi, 0.0);
        }
        let skip = (base + start - first) as usize * CHANNELS;
        for (d, s) in self.acc.range_mut(lo..hi).zip(&samples[skip..]) {
            *d += s;
        }
    }
}

#[derive(Debug)]
struct Source {
    track: Track,
    /// Frame index where the next chunk of this source starts.
    next_frame: i64,
}

/// Sums the streams of each track.
///
/// Block `k` of every track starts at `origin_ns + k * BLOCK_NS`.
/// `pop_ready` emits a block when `now` is `latency` past its end. Tracks
/// without a source give silence, so all tracks stay continuous and in
/// sync with video. A dynamic app track also gives silence while its app
/// is quiet: a gap in its timestamps would shift its later sound in a
/// player that plays the packets back to back.
#[derive(Debug)]
pub struct Mixer {
    origin_ns: i64,
    latency_frames: i64,
    dynamic: bool,
    tracks: Vec<TrackMix>,
    sources: HashMap<u32, Source>,
}

impl Mixer {
    /// `tracks` in file order. `origin_ns` is the start of block 0.
    /// `latency_ns` is how long the mixer waits for late chunks.
    pub fn new(tracks: &[Track], origin_ns: i64, latency_ns: i64) -> Self {
        Self {
            origin_ns,
            latency_frames: ns_to_frames(latency_ns.max(0)),
            dynamic: false,
            tracks: tracks
                .iter()
                .map(|track| TrackMix {
                    track: track.clone(),
                    next_block: 0,
                    acc: VecDeque::new(),
                })
                .collect(),
            sources: HashMap::new(),
        }
    }

    /// Allow new `Track::App(_)` tracks to be created automatically on demand.
    pub fn with_dynamic(mut self, dynamic: bool) -> Self {
        self.dynamic = dynamic;
        self
    }

    fn frame_of(&self, pts_ns: i64) -> i64 {
        ns_to_frames(pts_ns - self.origin_ns)
    }

    /// Add interleaved stereo samples of source `id`. `pts_ns` is the time
    /// of the first frame. Samples for blocks that are already out are
    /// dropped (late join). If the mixer has a [`Track::All`] track, the
    /// samples go into it too. No samples: the source pauses, and its next
    /// sound starts at its own time, also after a gap that is too short to
    /// tell from clock drift.
    pub fn push(&mut self, id: u32, track: Track, pts_ns: i64, samples: &[f32]) {
        if samples.is_empty() {
            self.sources.remove(&id);
            return;
        }
        let t = match self.tracks.iter().position(|m| m.track == track) {
            Some(ix) => Some(ix),
            None if self.dynamic && matches!(track, Track::App(_) | Track::Desktop) => {
                let sync_block = self
                    .tracks
                    .first()
                    .map_or(0, |m| m.next_block)
                    .max(self.frame_of(pts_ns).div_euclid(BLOCK_FRAMES as i64).max(0));
                self.tracks.push(TrackMix {
                    track: track.clone(),
                    next_block: sync_block,
                    acc: VecDeque::new(),
                });
                Some(self.tracks.len() - 1)
            }
            None if !self.dynamic
                && self.tracks.len() == 1
                && self.tracks[0].track == Track::All =>
            {
                None
            }
            None => return,
        };
        let frames = (samples.len() / CHANNELS) as i64;
        let at = self.frame_of(pts_ns);
        let src = self.sources.entry(id).or_insert_with(|| Source {
            track: track.clone(),
            next_frame: at,
        });
        if src.track != track || (at - src.next_frame).abs() > RESYNC_FRAMES {
            *src = Source {
                track: track.clone(),
                next_frame: at,
            };
        }
        // The source is late (pts ahead of its frame count): leave a one
        // frame gap. It is early: drop its first frame.
        let off = at - src.next_frame;
        let (skip, gap) = match off {
            o if o > DRIFT_FRAMES => (0, 1),
            o if o < -DRIFT_FRAMES && frames > 1 => (1, 0),
            _ => (0, 0),
        };
        let samples = &samples[skip * CHANNELS..];
        let first = src.next_frame + gap;
        src.next_frame = first + samples.len() as i64 / CHANNELS as i64;
        if let Some(ix) = t {
            self.tracks[ix].add(first, samples);
        }
        if track != Track::All
            && let Some(all) = self.tracks.iter_mut().find(|m| m.track == Track::All)
        {
            all.add(first, samples);
        }
    }

    /// The time when the next block is ready (see [`Mixer::pop_ready`]).
    pub fn next_ready_ns(&self) -> i64 {
        let next = self.tracks.iter().map(|m| m.next_block).min().unwrap_or(0);
        let ready_frame = (next + 1) * BLOCK_FRAMES as i64 + self.latency_frames;
        self.origin_ns + frames_to_ns(ready_frame)
    }

    /// Forget a source. Its next chunk starts again at its own pts.
    pub fn remove_source(&mut self, id: u32) {
        self.sources.remove(&id);
    }

    /// Emit all blocks that end at least `latency` before `now_ns`.
    /// Blocks come in time order for each track.
    pub fn pop_ready(&mut self, now_ns: i64) -> Vec<MixedBlock> {
        let ready_end = self.frame_of(now_ns) - self.latency_frames;
        let mut out = Vec::new();
        let ready = ready_end.div_euclid(BLOCK_FRAMES as i64);
        for mix in &mut self.tracks {
            if ready - mix.next_block > MAX_CATCH_UP_BLOCKS {
                mix.next_block = ready;
                mix.acc.clear();
            }
            while (mix.next_block + 1) * BLOCK_FRAMES as i64 <= ready_end {
                let n = BLOCK_FRAMES * CHANNELS;
                let take = n.min(mix.acc.len());
                let samples = if take == 0 {
                    Samples::Silent
                } else {
                    let mut v: Vec<f32> = mix
                        .acc
                        .drain(..take)
                        .map(nyxov_core::limit::soft_limit)
                        .collect();
                    v.resize(n, 0.0);
                    Samples::Data(v)
                };
                out.push(MixedBlock {
                    track: mix.track.clone(),
                    pts_ns: self.origin_ns + mix.next_block * BLOCK_NS,
                    samples,
                });
                mix.next_block += 1;
            }
        }
        out
    }
}

/// The time of frame `frames`, rounded up, so that `ns_to_frames` of the
/// result is `frames`.
fn frames_to_ns(frames: i64) -> i64 {
    let rate = i128::from(SAMPLE_RATE);
    ((i128::from(frames) * 1_000_000_000 + rate - 1).div_euclid(rate)) as i64
}

fn ns_to_frames(ns: i64) -> i64 {
    (i128::from(ns) * i128::from(SAMPLE_RATE)).div_euclid(1_000_000_000) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: i64 = 5_000_000_000;

    fn game() -> Track {
        Track::App("Game".into())
    }

    fn comms() -> Track {
        Track::App("Comms".into())
    }

    fn constant(v: f32, frames: usize) -> Vec<f32> {
        vec![v; frames * CHANNELS]
    }

    fn mixer() -> Mixer {
        Mixer::new(&[game(), comms()], ORIGIN, 0)
    }

    fn of(blocks: &[MixedBlock], t: Track) -> Vec<&MixedBlock> {
        blocks.iter().filter(|b| b.track == t).collect()
    }

    #[test]
    fn hours_of_sleep_are_no_hours_of_silence() {
        let mut m = mixer();
        m.push(1, game(), ORIGIN, &constant(0.25, BLOCK_FRAMES));
        assert_eq!(m.pop_ready(ORIGIN + BLOCK_NS).len(), 2);
        // A short stall gives silence, without a hole.
        assert_eq!(m.pop_ready(ORIGIN + 101 * BLOCK_NS).len(), 200);
        let wake = ORIGIN + 8 * 3600 * 1_000_000_000;
        assert!(m.pop_ready(wake).is_empty());
        m.push(1, game(), wake, &constant(0.5, BLOCK_FRAMES));
        let out = m.pop_ready(wake + BLOCK_NS);
        assert_eq!(out.len(), 2, "both tracks go on together");
        assert!(out.iter().all(|b| b.pts_ns == wake));
        assert!(of(&out, game())[0].samples.iter().any(|s| *s > 0.4));
    }

    #[test]
    fn sums_sources_of_one_track() {
        let mut m = mixer();
        m.push(1, game(), ORIGIN, &constant(0.25, BLOCK_FRAMES));
        m.push(2, game(), ORIGIN, &constant(0.5, BLOCK_FRAMES));
        m.push(3, comms(), ORIGIN, &constant(-0.5, BLOCK_FRAMES));
        let b = m.pop_ready(ORIGIN + BLOCK_NS);
        assert_eq!(b.len(), 2);
        let g = of(&b, game());
        assert!(g[0].samples.iter().all(|s| (*s - 0.75).abs() < 1e-6));
        assert_eq!(g[0].pts_ns, ORIGIN);
        assert_eq!(g[0].samples.len(), BLOCK_FRAMES * CHANNELS);
        assert!(of(&b, comms())[0].samples.iter().all(|s| *s == -0.5));
    }

    #[test]
    fn all_track_sums_every_track() {
        let mut m = Mixer::new(&[Track::All, game(), comms()], ORIGIN, 0);
        m.push(1, game(), ORIGIN, &constant(0.25, BLOCK_FRAMES));
        m.push(2, comms(), ORIGIN, &constant(0.5, BLOCK_FRAMES));
        // A track that the mixer does not have still adds to All.
        m.push(3, Track::Mic, ORIGIN, &constant(0.125, BLOCK_FRAMES));
        let b = m.pop_ready(ORIGIN + BLOCK_NS);
        assert_eq!(b.len(), 3);
        assert_eq!(b[0].track, Track::All);
        assert!(b[0].samples.iter().all(|s| *s == 0.75));
        assert!(of(&b, game())[0].samples.iter().all(|s| *s == 0.25));
    }

    #[test]
    fn next_ready_is_the_first_time_a_block_pops() {
        let mut m = Mixer::new(&[game()], ORIGIN, 30_000_000);
        let t = m.next_ready_ns();
        assert_eq!(t, ORIGIN + BLOCK_NS + 30_000_000);
        assert!(m.pop_ready(t - 1).is_empty());
        assert_eq!(m.pop_ready(t).len(), 1);
        assert_eq!(m.next_ready_ns(), t + BLOCK_NS);
    }

    #[test]
    fn late_and_partial_chunks_add_at_their_offset() {
        let mut m = mixer();
        m.push(1, game(), ORIGIN, &constant(0.5, BLOCK_FRAMES));
        let _ = m.pop_ready(ORIGIN + BLOCK_NS);
        // Half of this chunk is late (block 0 is out); the rest goes to
        // the start of block 1.
        m.push(
            2,
            game(),
            ORIGIN + BLOCK_NS / 2,
            &constant(0.25, BLOCK_FRAMES),
        );
        let b = m.pop_ready(ORIGIN + 2 * BLOCK_NS);
        let g = &of(&b, game())[0].samples;
        let half = BLOCK_FRAMES / 2 * CHANNELS;
        assert!(g[..half].iter().all(|s| *s == 0.25));
        assert!(g[half..].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn soft_limits_the_sum() {
        let mut m = mixer();
        m.push(1, game(), ORIGIN, &constant(0.8, BLOCK_FRAMES));
        m.push(2, game(), ORIGIN, &constant(0.8, BLOCK_FRAMES));
        m.push(3, comms(), ORIGIN, &constant(-0.9, BLOCK_FRAMES));
        m.push(4, comms(), ORIGIN, &constant(-0.9, BLOCK_FRAMES));
        let b = m.pop_ready(ORIGIN + BLOCK_NS);
        let game_lim = nyxov_core::limit::soft_limit(1.6);
        let comms_lim = nyxov_core::limit::soft_limit(-1.8);
        assert!(game_lim < 1.0 && comms_lim > -1.0);
        assert!(of(&b, game())[0].samples.iter().all(|s| *s == game_lim));
        assert!(of(&b, comms())[0].samples.iter().all(|s| *s == comms_lim));
    }

    #[test]
    fn missing_stream_gives_silence() {
        let mut m = mixer();
        m.push(1, game(), ORIGIN, &constant(0.1, 3 * BLOCK_FRAMES));
        let b = m.pop_ready(ORIGIN + 3 * BLOCK_NS);
        let c = of(&b, comms());
        assert_eq!(c.len(), 3);
        assert!(c.iter().all(|b| b.samples.iter().all(|s| *s == 0.0)));
        let pts: Vec<i64> = c.iter().map(|b| b.pts_ns).collect();
        assert_eq!(pts, [ORIGIN, ORIGIN + BLOCK_NS, ORIGIN + 2 * BLOCK_NS]);
        // A track not in the mixer is ignored.
        m.push(9, Track::Mic, ORIGIN, &constant(1.0, BLOCK_FRAMES));
        assert!(m.pop_ready(ORIGIN + 3 * BLOCK_NS).is_empty());
    }

    #[test]
    fn silent_block_has_no_data_but_reads_as_zeros() {
        let mut m = mixer();
        m.push(1, game(), ORIGIN, &constant(0.1, BLOCK_FRAMES));
        let b = m.pop_ready(ORIGIN + BLOCK_NS);
        assert!(!of(&b, game())[0].samples.is_silent());
        let c = &of(&b, comms())[0].samples;
        assert!(c.is_silent());
        assert_eq!(c.len(), BLOCK_FRAMES * CHANNELS);
        assert!(c.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn late_join_lands_at_its_pts() {
        let mut m = mixer();
        assert_eq!(m.pop_ready(ORIGIN + 2 * BLOCK_NS).len(), 4);
        // Starts 10 ms before the next block: that half is already out.
        let start = ORIGIN + 2 * BLOCK_NS - BLOCK_NS / 2;
        m.push(1, game(), start, &constant(0.5, 2 * BLOCK_FRAMES));
        let b = m.pop_ready(ORIGIN + 4 * BLOCK_NS);
        let g = of(&b, game());
        assert_eq!(g.len(), 2);
        assert!(g[0].samples.iter().all(|s| *s == 0.5));
        // The second block holds the last half block of the source.
        let half = BLOCK_FRAMES / 2 * CHANNELS;
        assert!(g[1].samples[..half].iter().all(|s| *s == 0.5));
        assert!(g[1].samples[half..].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn jitter_keeps_source_continuous() {
        let mut m = mixer();
        m.push(1, game(), ORIGIN, &constant(0.5, BLOCK_FRAMES / 2));
        // 3 ms late: still placed right after the first chunk.
        m.push(
            1,
            game(),
            ORIGIN + 13_000_000,
            &constant(0.5, BLOCK_FRAMES / 2),
        );
        let b = m.pop_ready(ORIGIN + BLOCK_NS);
        assert!(of(&b, game())[0].samples.iter().all(|s| *s == 0.5));
    }

    #[test]
    fn drift_is_pulled_back_without_a_jump() {
        // 10 ms chunks, 10 minutes, device clock +500 ppm: its pts run
        // ahead of its frame count by 0.24 frame per chunk.
        let mut m = mixer();
        let chunk = constant(0.5, 480);
        let mut worst_step = 0i64;
        let mut worst_off = 0i64;
        for i in 0..60_000i64 {
            let pts = ORIGIN + i * 10_000_000 + i * 5_000;
            let at = m.frame_of(pts);
            let before = m.sources.get(&1).map(|s| s.next_frame);
            m.push(1, game(), pts, &chunk);
            if let Some(b) = before {
                worst_off = worst_off.max((at - b).abs());
                worst_step = worst_step.max((m.sources[&1].next_frame - b - 480).abs());
            }
        }
        assert!(worst_step <= 1, "step {worst_step}");
        assert!(worst_off <= DRIFT_FRAMES + 2, "offset {worst_off}");
    }

    #[test]
    fn waits_for_latency() {
        let mut m = Mixer::new(&[game()], ORIGIN, 40_000_000);
        assert!(m.pop_ready(ORIGIN + BLOCK_NS).is_empty());
        assert_eq!(m.pop_ready(ORIGIN + 3 * BLOCK_NS).len(), 1);
    }

    #[test]
    fn sound_after_a_short_pause_starts_at_its_time() {
        // 10 and 20 ms: Windows leaves silent packets of 10 ms out.
        for pause in [480, 960] {
            let mut m = Mixer::new(&[Track::All], ORIGIN, 0);
            let chunk = constant(0.5, 480);
            let at = |frame| ORIGIN + frames_to_ns(frame);
            m.push(1, Track::All, at(0), &chunk);
            m.push(1, Track::All, at(480), &[]);
            for i in 0..4 {
                m.push(1, Track::All, at(480 + pause + i * 480), &chunk);
            }
            let mut out = Vec::new();
            for b in m.pop_ready(ORIGIN + 4 * BLOCK_NS) {
                out.extend(b.samples.iter().step_by(CHANNELS).copied());
            }
            let loud = |r: std::ops::Range<usize>| out[r].iter().all(|s| *s > 0.4);
            let start = 480 + pause as usize;
            assert!(loud(0..480) && loud(start..start + 4 * 480), "{pause}");
            assert!(out[480..start].iter().all(|s| *s == 0.0), "{pause}");
        }
    }

    #[test]
    fn dynamic_mixer_accepts_desktop_fallback_and_sums_into_all() {
        let mut m = Mixer::new(&[Track::All, Track::Mic], ORIGIN, 0).with_dynamic(true);
        m.push(1, Track::Desktop, ORIGIN, &constant(0.25, BLOCK_FRAMES));
        m.push(2, Track::Mic, ORIGIN, &constant(0.5, BLOCK_FRAMES));
        let b = m.pop_ready(ORIGIN + BLOCK_NS);
        assert_eq!(b.len(), 3);
        assert!(
            of(&b, Track::All)[0]
                .samples
                .iter()
                .all(|s| (*s - 0.75).abs() < 1e-6)
        );
        assert!(
            of(&b, Track::Mic)[0]
                .samples
                .iter()
                .all(|s| (*s - 0.5).abs() < 1e-6)
        );
        assert!(
            of(&b, Track::Desktop)[0]
                .samples
                .iter()
                .all(|s| (*s - 0.25).abs() < 1e-6)
        );
    }

    #[test]
    fn quiet_dynamic_track_stays_continuous() {
        let mut m = Mixer::new(&[Track::Mic], ORIGIN, 0).with_dynamic(true);
        m.push(1, game(), ORIGIN, &constant(0.5, BLOCK_FRAMES));
        // The game is quiet for 3 s (no chunks), then plays again.
        let quiet = m.pop_ready(ORIGIN + 151 * BLOCK_NS);
        let g = of(&quiet, game());
        assert_eq!(g.len(), 151);
        assert!(g[1..].iter().all(|b| b.samples.is_silent()));
        m.push(
            1,
            game(),
            ORIGIN + 151 * BLOCK_NS,
            &constant(0.5, BLOCK_FRAMES),
        );
        let b = m.pop_ready(ORIGIN + 152 * BLOCK_NS);
        let g = of(&b, game());
        assert_eq!(g[0].pts_ns, ORIGIN + 151 * BLOCK_NS);
        assert!(g[0].samples.iter().all(|s| *s == 0.5));
    }

    #[test]
    fn dynamic_mixer_adds_app_mid_stream_and_sums_into_all() {
        let mut m = Mixer::new(&[Track::All, Track::Mic], ORIGIN, 0).with_dynamic(true);
        m.push(2, Track::Mic, ORIGIN, &constant(0.25, BLOCK_FRAMES));
        let b0 = m.pop_ready(ORIGIN + BLOCK_NS);
        assert_eq!(b0.len(), 2);

        let browser = Track::App("Firefox".into());
        m.push(
            2,
            Track::Mic,
            ORIGIN + BLOCK_NS,
            &constant(0.25, BLOCK_FRAMES),
        );
        m.push(
            0x8000_0400,
            browser.clone(),
            ORIGIN + BLOCK_NS,
            &constant(0.5, BLOCK_FRAMES),
        );
        let b1 = m.pop_ready(ORIGIN + 2 * BLOCK_NS);
        assert_eq!(b1.len(), 3);
        assert!(
            of(&b1, Track::All)[0]
                .samples
                .iter()
                .all(|s| (*s - 0.75).abs() < 1e-6)
        );
        assert!(
            of(&b1, browser)[0]
                .samples
                .iter()
                .all(|s| (*s - 0.5).abs() < 1e-6)
        );
    }

    #[test]
    fn single_track_all_sums_desktop_and_mic() {
        let mut m = Mixer::new(&[Track::All], ORIGIN, 0);
        m.push(1, Track::Desktop, ORIGIN, &constant(0.25, BLOCK_FRAMES));
        m.push(2, Track::Mic, ORIGIN, &constant(0.5, BLOCK_FRAMES));
        let b = m.pop_ready(ORIGIN + BLOCK_NS);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].track, Track::All);
        assert!(b[0].samples.iter().all(|s| (*s - 0.75).abs() < 1e-6));
    }
}
