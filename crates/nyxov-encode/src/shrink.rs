//! Shrink / Compress: re-encode a clip to a target size.
//!
//! The target is a size in MB (1 MB = 1 000 000 bytes). `plan_bitrate`
//! turns it into a video bitrate, then the job encodes with the backend of
//! the GPU profile:
//!
//! - High-efficiency mode (`high_efficiency: true`): real 2-pass software
//!   encoding (`libx264`, `slow` preset) with a stats file in a temporary
//!   directory, falling back to GPU if software is unavailable.
//! - Fast mode (`high_efficiency: false`): GPU encoder of the profile —
//!   NVENC one-pass VBR (`multipass=qres`) or VA-API one-pass VBR.
//! - Smart downscaling: in size-target mode, high-resolution inputs are
//!   downscaled (Lanczos, aspect-preserving, even dimensions) when the target
//!   video bitrate would starve native resolution.
//!
//! The video is H.264 in MP4 or MKV (it plays in Discord, browsers and
//! phones) and AV1 in WebM (`video_candidates`). The audio is one mixed
//! track "All" that adds all input tracks (`mix.rs`): AAC-LC 128 kbit/s in
//! MP4 by default (broadest playback on Discord, Safari and phones), Opus
//! 96 kbit/s in MKV and WebM.
//!
//! Kept parts and track gains (`segments`, `audio`) go through the editor
//! export first (`edit::export`: stream copy where the cuts allow) into a
//! hidden file next to the output. The size target then applies to that
//! file, so the plan and the 2-pass stats see only the kept video. The encoder
//! candidates come from `video_candidates`. Each option set of a
//! candidate gets the job rate control on top (`with_rate`). Fast `Auto`
//! never falls back to software; high-efficiency `Auto` prefers software
//! 2-pass for maximum quality per bit.
//!
//! VA-API uses a hardware frames context (`gpu::vaapi_upload_frames`) and
//! uploads decoded CPU frames in NV12 format.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ff::format::Pixel;
use ff::software::scaling;
use ff::{Dictionary, Rational, Rescale, codec, decoder, encoder, format, frame, media};
use ffmpeg_next as ff;
use nyxov_core::GpuProfile;

use crate::audio::AudioCodec;
use crate::backend::{Backend, BackendPreference, Candidate, Codec, EncoderOptions, candidates};
use crate::edit::{TrackEdit, TrimSegment};
use crate::effects::{VideoEffects, apply_censors_rgba, crop_rgba};
use crate::encoder::ColorTags;
use crate::frame::{EncodedPacket, TIME_BASE_DEN};
use crate::gpu::{self, BufRef};
use crate::mix::{ALL_TITLE, Mixer, derived_streams};
use crate::mux::{
    Container, Pick, Selector, add_copy_stream, copied_metadata, stream_metadata, to_ns,
};
use crate::{EncodeError, init};

/// Share of the target size the streams may use. The rest is for the
/// container (index, headers) and for rate control error.
const SIZE_MARGIN: f64 = 0.97;
/// A retry aims at this share of the target size. Smaller than
/// `SIZE_MARGIN`, because the first try already missed.
const RETRY_MARGIN: f64 = 0.95;
/// Most extra video encodes after a size target is missed.
const MAX_RETRIES: usize = 2;
/// A first try below this share of the target runs once more at a higher
/// bitrate. VBR undershoots: a CS2 clip at 1080p60 came out at 57 % of
/// 10 MB on NVENC and SVT-AV1 (2026-12-19).
const UNDERSHOOT_RETRY: f64 = 0.80;
/// Share of the progress range for each try (first try, then each retry).
const TRY_SPANS: [(f32, f32); MAX_RETRIES + 1] = [(0.0, 0.7), (0.7, 0.15), (0.85, 0.15)];
/// Lowest video bitrate in kbit/s. A lower target is an error.
pub const MIN_VIDEO_KBPS: u32 = 150;
/// Opus bitrate of the mixed audio track in kbit/s.
pub const MIX_AUDIO_KBPS: u32 = 96;
/// Opus bitrate of the mix when `MIX_AUDIO_KBPS` is more than a quarter of
/// the stream budget.
pub const FALLBACK_AUDIO_KBPS: u32 = 48;
/// AAC-LC bitrate of the mixed audio track in kbit/s (default for MP4).
pub const AAC_AUDIO_KBPS: u32 = 128;
/// AAC-LC bitrate of the mix when `AAC_AUDIO_KBPS` is more than a quarter of
/// the stream budget.
pub const FALLBACK_AAC_KBPS: u32 = 64;
/// The mix gets `MIX_AUDIO_KBPS` only when it uses at most this share of the
/// stream budget.
const MAX_MIX_SHARE: f64 = 0.25;
/// Bytes in one MB of the target.
const MB: f64 = 1_000_000.0;
/// Time base of the video encoder.
pub(crate) const ENC_TB: Rational = Rational(1, 90_000);

/// What the user wants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ShrinkTarget {
    /// Output at most this many MB.
    SizeMb(f64),
}

/// Bitrates for a size target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitratePlan {
    pub video_kbps: u32,
    /// Bitrate of the mixed Opus track. 0 when the input has no audio.
    pub audio_kbps: u32,
}

/// Shrink error.
#[derive(Debug)]
pub enum ShrinkError {
    Encode(EncodeError),
    /// The target is below the smallest possible output.
    TargetTooSmall {
        target_bytes: u64,
        min_bytes: u64,
    },
    BadTarget(String),
    /// The output is still over the target after the retries.
    TargetMissed {
        bytes: u64,
        target_bytes: u64,
    },
    /// The input has no video stream, or no duration.
    BadInput(String),
    Cancelled,
}

impl std::fmt::Display for ShrinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Encode(e) => write!(f, "{e}"),
            Self::TargetTooSmall {
                target_bytes,
                min_bytes,
            } => write!(
                f,
                "target {target_bytes} bytes is too small, the minimum is {min_bytes} bytes"
            ),
            Self::TargetMissed {
                bytes,
                target_bytes,
            } => write!(
                f,
                "output is {bytes} bytes, over the target of {target_bytes} bytes"
            ),
            Self::BadTarget(m) => write!(f, "bad target: {m}"),
            Self::BadInput(m) => write!(f, "bad input: {m}"),
            Self::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for ShrinkError {}

impl From<EncodeError> for ShrinkError {
    fn from(e: EncodeError) -> Self {
        Self::Encode(e)
    }
}

impl From<ff::Error> for ShrinkError {
    fn from(e: ff::Error) -> Self {
        Self::Encode(e.into())
    }
}

/// Video and audio bitrates for a size target using Opus audio. Pure.
///
/// The streams may use 97 % of `target_bytes`. The audio is one mixed Opus
/// track (`has_audio`): 96 kbit/s, or 48 kbit/s when 96 is more than a
/// quarter of the budget. The video keeps at least `MIN_VIDEO_KBPS`.
/// Otherwise the target is impossible and the result is `TargetTooSmall`.
pub fn plan_bitrate(
    target_bytes: u64,
    duration_s: f64,
    has_audio: bool,
) -> Result<BitratePlan, ShrinkError> {
    plan_bitrate_for(target_bytes, duration_s, has_audio, AudioCodec::Opus)
}

/// Video and audio bitrates for a size target using `audio_codec`. Pure.
///
/// Uses `MIX_AUDIO_KBPS`/`FALLBACK_AUDIO_KBPS` (96/48 kbit/s) for Opus and
/// `AAC_AUDIO_KBPS`/`FALLBACK_AAC_KBPS` (128/64 kbit/s) for AAC-LC.
pub fn plan_bitrate_for(
    target_bytes: u64,
    duration_s: f64,
    has_audio: bool,
    audio_codec: AudioCodec,
) -> Result<BitratePlan, ShrinkError> {
    if !duration_s.is_finite() || duration_s <= 0.0 {
        return Err(ShrinkError::BadInput("duration is not positive".into()));
    }
    let (full, fallback) = match audio_codec {
        AudioCodec::Opus => (MIX_AUDIO_KBPS, FALLBACK_AUDIO_KBPS),
        AudioCodec::Aac => (AAC_AUDIO_KBPS, FALLBACK_AAC_KBPS),
    };
    let budget = target_bytes as f64 * 8.0 * SIZE_MARGIN / duration_s / 1000.0;
    let floor = f64::from(MIN_VIDEO_KBPS);
    let audio = match (has_audio, f64::from(full) <= budget * MAX_MIX_SHARE) {
        (false, _) => 0,
        (true, true) => full,
        (true, false) => fallback,
    };
    if budget - f64::from(audio) >= floor {
        return Ok(BitratePlan {
            video_kbps: (budget - f64::from(audio)) as u32,
            audio_kbps: audio,
        });
    }
    let min_bytes =
        ((floor + f64::from(audio)) * 1000.0 * duration_s / 8.0 / SIZE_MARGIN).ceil() as u64;
    Err(ShrinkError::TargetTooSmall {
        target_bytes,
        min_bytes,
    })
}

/// Bitrate thresholds (kbit/s) below which size-targeted Shrink downscales
/// high-resolution sources so tight targets stay crisp instead of turning into
/// blocky native-resolution output.
const DOWNSCALE_1080P_KBPS: u32 = 5_000;
const DOWNSCALE_720P_KBPS: u32 = 2_200;
const DOWNSCALE_480P_KBPS: u32 = 750;

/// Aspect-preserving output resolution (even dimensions) for a size-targeted
/// video bitrate. Never upscales. Pure.
pub fn plan_resolution(width: u32, height: u32, video_kbps: u32) -> (u32, u32) {
    let max_short = if video_kbps < DOWNSCALE_480P_KBPS {
        480
    } else if video_kbps < DOWNSCALE_720P_KBPS {
        720
    } else if video_kbps < DOWNSCALE_1080P_KBPS {
        1080
    } else {
        u32::MAX
    };
    let short = width.min(height);
    if short == 0 || short <= max_short {
        return (width & !1, height & !1);
    }
    let scale = f64::from(max_short) / f64::from(short);
    let round_even = |v: f64| (((v / 2.0).round() as u32) * 2).max(2);
    (
        round_even(f64::from(width) * scale),
        round_even(f64::from(height) * scale),
    )
}

/// Next lower step on the `plan_resolution` ladder (1080, 720, 480 short
/// side) for a size that missed its target. `None` at or below the lowest
/// step. Pure.
fn step_down_resolution(width: u32, height: u32) -> Option<(u32, u32)> {
    let short = width.min(height);
    let kbps = if short > 1080 {
        DOWNSCALE_1080P_KBPS
    } else if short > 720 {
        DOWNSCALE_720P_KBPS
    } else if short > 480 {
        DOWNSCALE_480P_KBPS
    } else {
        return None;
    };
    Some(plan_resolution(width, height, kbps - 1))
}

/// Highest video bitrate in kbit/s (500 Mbit/s). The encoder options
/// `maxrate` and `bufsize` (2 s of data) are in bit/s and must stay below
/// `i32::MAX`. A very short clip makes a size budget of many Gbit/s.
const MAX_VIDEO_KBPS: u32 = 500_000;

/// Caps a planned video bitrate. Video above the bitrate of the input
/// file gains no quality, and the encoder options need `MAX_VIDEO_KBPS`.
/// The cap never goes below `MIN_VIDEO_KBPS`. Pure.
fn cap_video_kbps(kbps: u32, input_bytes: u64, duration_s: f64) -> u32 {
    let input_kbps = input_bytes as f64 * 8.0 / duration_s / 1000.0;
    let cap = input_kbps.clamp(f64::from(MIN_VIDEO_KBPS), f64::from(MAX_VIDEO_KBPS));
    kbps.min(cap as u32)
}

/// Video bitrate in kbit/s for a retry after an output of `actual_bytes`
/// missed `target_bytes`. Pure.
///
/// The audio and the container use `audio_kbps` of the bytes and stay the
/// same. The video part scales so that the whole file lands on
/// `RETRY_MARGIN` of the target. `None` when the result is below
/// `MIN_VIDEO_KBPS`.
fn retry_video_kbps(
    prev_kbps: u32,
    target_bytes: u64,
    actual_bytes: u64,
    audio_kbps: f64,
    duration_s: f64,
) -> Option<u32> {
    let other = audio_kbps * 1000.0 * duration_s / 8.0;
    let video = (actual_bytes as f64 - other).max(1.0);
    let room = target_bytes as f64 * RETRY_MARGIN - other;
    let kbps = f64::from(prev_kbps) * room / video;
    (kbps >= f64::from(MIN_VIDEO_KBPS)).then_some(kbps as u32)
}

/// Video bitrate in kbit/s when the audio uses `audio_kbps`. Pure.
///
/// `plan_bitrate` guesses the Opus size from the nominal bitrate. Opus runs
/// in VBR mode, so the real size differs. `shrink` measures the real size
/// with an audio-only pass and calls this function with it.
pub fn video_kbps_after_audio(
    target_bytes: u64,
    duration_s: f64,
    audio_kbps: f64,
) -> Result<u32, ShrinkError> {
    let budget = target_bytes as f64 * 8.0 * SIZE_MARGIN / duration_s / 1000.0;
    let floor = f64::from(MIN_VIDEO_KBPS);
    if budget - audio_kbps >= floor {
        return Ok((budget - audio_kbps) as u32);
    }
    let min_bytes = ((floor + audio_kbps) * 1000.0 * duration_s / 8.0 / SIZE_MARGIN).ceil() as u64;
    Err(ShrinkError::TargetTooSmall {
        target_bytes,
        min_bytes,
    })
}

/// Validate `opts.segments`: empty returns `Ok(None)` (whole file);
/// non-empty verifies each segment is positive and non-overlapping.
fn validate_segments(segs: &[TrimSegment]) -> Result<Option<Vec<TrimSegment>>, ShrinkError> {
    if segs.is_empty() {
        return Ok(None);
    }
    let mut prev_end = i64::MIN;
    for seg in segs {
        if seg.start_ns < 0 || seg.end_ns <= seg.start_ns {
            return Err(EncodeError::BadRange(seg.start_ns, seg.end_ns).into());
        }
        if seg.start_ns < prev_end {
            return Err(EncodeError::BadRange(prev_end, seg.start_ns).into());
        }
        prev_end = seg.end_ns;
    }
    Ok(Some(segs.to_vec()))
}

fn effective_duration_s(
    probe: &Probe,
    segs: Option<&[TrimSegment]>,
    effects: &VideoEffects,
) -> f64 {
    let raw = match segs {
        Some(list) => list.iter().map(TrimSegment::duration_ns).sum::<i64>() as f64 / 1e9,
        None => probe.duration_s,
    };
    let speed = if effects.has_speed_change() {
        f64::from(effects.effective_speed())
    } else {
        1.0
    };
    (raw / speed).max(0.001)
}

/// A mixer with every kept non-derived audio stream at its configured gain,
/// or `None` when the input has no kept audio.
fn open_mixer(
    ictx: &format::context::Input,
    probe: &Probe,
    opts: &ShrinkOptions,
    audio_codec: AudioCodec,
    kbps: u32,
) -> Result<Option<Mixer>, ShrinkError> {
    for e in &opts.audio {
        match ictx.stream(e.stream) {
            Some(s) if s.parameters().medium() == media::Type::Audio => {}
            _ => return Err(EncodeError::UnknownStream(e.stream).into()),
        }
        if e.gain.is_nan() || e.gain.is_infinite() || e.gain < 0.0 {
            return Err(EncodeError::Profile(format!("bad gain {}", e.gain)).into());
        }
    }
    if probe.audio.is_empty() {
        return Ok(None);
    }
    let gain_of = |i: usize| {
        opts.audio
            .iter()
            .rfind(|e| e.stream == i)
            .map_or(1.0, |e| e.gain)
    };
    // An "All" track of the input is derived: the mix adds the others.
    let derived = derived_streams(ictx, &probe.audio);
    let kept: Vec<(usize, f32)> = probe
        .audio
        .iter()
        .copied()
        .filter(|i| !derived.contains(i))
        .filter_map(|i| {
            let g = gain_of(i);
            (g > 0.0).then_some((i, g))
        })
        .collect();
    if kept.is_empty() {
        return Ok(None);
    }
    let mut mixer = Mixer::open_with(audio_codec, kbps * 1000, ALL_TITLE)?;
    if opts.effects.has_speed_change() {
        mixer.set_speed(opts.effects.effective_speed());
    }
    for (ai, gain) in kept {
        let st = ictx
            .stream(ai)
            .ok_or_else(|| ShrinkError::BadInput("audio stream vanished".into()))?;
        mixer.add(ai, st.parameters(), st.time_base(), gain)?;
    }
    Ok(Some(mixer))
}

/// Bitrate in kbit/s of the mixed audio track, plus whether any audio track is kept.
#[allow(clippy::too_many_arguments)]
fn measure_mix(
    input: &Path,
    probe: &Probe,
    opts: &ShrinkOptions,
    segs: Option<&[TrimSegment]>,
    eff_dur_s: f64,
    audio_codec: AudioCodec,
    kbps: u32,
    cancel: &AtomicBool,
) -> Result<(f64, bool), ShrinkError> {
    let mut ictx = crate::open_local(input)?;
    let Some(mut mixer) = open_mixer(&ictx, probe, opts, audio_codec, kbps)? else {
        return Ok((0.0, false));
    };
    let mut bytes = 0u64;
    match segs {
        None => {
            for (s, pkt) in ictx.packets() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ShrinkError::Cancelled);
                }
                for p in mixer.send(s.index(), &pkt, probe.origin_ns)? {
                    bytes += p.data.len() as u64;
                }
            }
            for p in mixer.finish(probe.origin_ns)? {
                bytes += p.data.len() as u64;
            }
        }
        Some(segs) => {
            let tbs: Vec<Rational> = ictx.streams().map(|s| s.time_base()).collect();
            let mut kept = vec![false; tbs.len()];
            kept[probe.video] = true;
            for &ai in &probe.audio {
                kept[ai] = true;
            }
            let mut out_offset_ns: i64 = 0;
            for (seg_idx, seg) in segs.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ShrinkError::Cancelled);
                }
                let seg_dur = seg.duration_ns();
                let out_end_ns = out_offset_ns + seg_dur;
                if seg.start_ns > 0 || seg_idx > 0 {
                    let ts = seg.start_ns / 1000;
                    ictx.seek(ts, ..ts)?;
                }
                let mut select = Selector::exact((seg.start_ns, seg.end_ns), probe.video, &kept);
                for (s, pkt) in ictx.packets() {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ShrinkError::Cancelled);
                    }
                    let i = s.index();
                    let tb = tbs[i];
                    let pts_ns = pkt.pts().map(|t| to_ns(t, tb));
                    let dts_ns = pkt.dts().map(|t| to_ns(t, tb));
                    let straddles = probe.audio.contains(&i)
                        && pts_ns.is_some_and(|t| {
                            t < seg.start_ns && t + to_ns(pkt.duration(), tb) > seg.start_ns
                        });
                    match select.pick(i, pkt.is_key(), pts_ns, dts_ns) {
                        Pick::Skip if straddles => {}
                        Pick::Skip | Pick::Hold | Pick::NoStart => continue,
                        Pick::Stop => break,
                        Pick::Write => {}
                    }
                    if probe.audio.contains(&i) {
                        for p in
                            mixer.send_segment(i, &pkt, seg.start_ns, out_offset_ns, out_end_ns)?
                        {
                            bytes += p.data.len() as u64;
                        }
                    }
                }
                for p in mixer.end_segment(seg.start_ns, out_offset_ns, out_end_ns)? {
                    bytes += p.data.len() as u64;
                }
                out_offset_ns = out_end_ns;
            }
            for p in mixer.finish_segments()? {
                bytes += p.data.len() as u64;
            }
        }
    }
    Ok((bytes as f64 * 8.0 / eff_dur_s / 1000.0, true))
}

/// Rate control of the video encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rate {
    Vbr { kbps: u32 },
}

/// Pass of a video encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    Single,
    First,
    Second,
}

/// Escapes `\` and `:` so FFmpeg's `x264-params` / `x265-params` parser
/// (`av_dict_parse_string` with `:` as pair separator) preserves Windows paths
/// like `C:\...`.
fn escape_param_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | ':' | '\'') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// FFmpeg options of the video encoder. Pure.
///
/// `stats` is the 2-pass stats file. Only software encoders use it.
pub fn video_options(
    backend: Backend,
    codec: Codec,
    rate: Rate,
    pass: Pass,
    high_efficiency: bool,
    gop: u32,
    stats: Option<&str>,
) -> EncoderOptions {
    let mut o: EncoderOptions = Vec::new();
    let Rate::Vbr { kbps } = rate;
    let vbr = |o: &mut EncoderOptions| {
        o.push(("b", format!("{kbps}k")));
        o.push(("maxrate", format!("{}k", kbps + kbps / 4)));
        o.push(("bufsize", format!("{}k", kbps * 2)));
    };
    match backend {
        // libsvtav1: presets 0 (slowest) to 13 (fastest). One pass only.
        Backend::Software if codec == Codec::Av1 => {
            o.push(("preset", if high_efficiency { "8" } else { "10" }.into()));
            o.push(("b", format!("{kbps}k")));
        }
        Backend::Software => {
            let preset = if high_efficiency { "slow" } else { "veryfast" };
            o.push(("preset", preset.into()));
            o.push(("b", format!("{kbps}k")));
            let key = if codec == Codec::Hevc {
                "x265-params"
            } else {
                "x264-params"
            };
            let mut params = Vec::new();
            if codec == Codec::Hevc {
                params.push("log-level=error".to_string());
            }
            match (pass, stats) {
                (Pass::First, Some(s)) => {
                    params.push(format!("pass=1:stats={}", escape_param_value(s)));
                }
                (Pass::Second, Some(s)) => {
                    params.push(format!("pass=2:stats={}", escape_param_value(s)));
                }
                _ => {}
            }
            if !params.is_empty() {
                o.push((key, params.join(":")));
            }
        }
        Backend::Nvenc => {
            o.push(("preset", if high_efficiency { "p7" } else { "p5" }.into()));
            o.push(("tune", "hq".into()));
            o.push(("rc", "vbr".into()));
            vbr(&mut o);
            let mp = if high_efficiency { "fullres" } else { "qres" };
            o.push(("multipass", mp.into()));
            o.push(("spatial-aq", "1".into()));
        }
        Backend::Vaapi => {
            o.push(("rc_mode", "VBR".into()));
            o.push(("b", format!("{kbps}k")));
            o.push(("maxrate", format!("{}k", kbps + kbps / 4)));
        }
        Backend::Amf => {
            o.push((
                "quality",
                if high_efficiency {
                    "quality"
                } else {
                    "balanced"
                }
                .into(),
            ));
            o.push(("rc", "vbr_peak".into()));
            vbr(&mut o);
        }
        Backend::Qsv => {
            o.push((
                "preset",
                if high_efficiency { "slow" } else { "medium" }.into(),
            ));
            vbr(&mut o);
        }
    }
    o.push(("g", gop.to_string()));
    o
}

/// Settings of one shrink job.
#[derive(Debug, Clone)]
pub struct ShrinkOptions {
    pub target: ShrinkTarget,
    /// MP4 by default, for sharing. MP4 and MKV get H.264, WebM gets AV1.
    pub container: Container,
    /// Audio codec of the mixed "All" track. `None` picks the container
    /// default: AAC-LC for MP4, Opus for MKV and WebM. WebM always uses Opus.
    pub audio_codec: Option<AudioCodec>,
    /// Picks the encoder backend and codec order.
    pub profile: GpuProfile,
    pub backend: BackendPreference,
    /// Slower, higher-quality mode: prefers real 2-pass software (`slow`
    /// preset) in `Auto`, falling back to NVENC `fullres`/p7 if unavailable.
    pub high_efficiency: bool,
    /// Kept parts of the input, as in `ExportOptions::segments`. Empty:
    /// the whole clip.
    pub segments: Vec<TrimSegment>,
    /// Track gains, as in `ExportOptions::audio`.
    pub audio: Vec<TrackEdit>,
    /// Video effects (censors, crop/zoom, speed).
    pub effects: VideoEffects,
}

impl ShrinkOptions {
    pub fn new(profile: GpuProfile, target: ShrinkTarget) -> Self {
        Self {
            target,
            container: Container::Mp4,
            audio_codec: None,
            profile,
            backend: BackendPreference::Auto,
            high_efficiency: false,
            segments: Vec::new(),
            audio: Vec::new(),
            effects: VideoEffects::default(),
        }
    }
}

/// What a finished job did.
#[derive(Debug, Clone, PartialEq)]
pub struct ShrinkReport {
    pub output_bytes: u64,
    pub encoder: &'static str,
    pub two_pass: bool,
    /// Video re-encodes after the output was over the size target.
    pub retries: u32,
    /// The bitrate plan of the size target.
    pub plan: Option<BitratePlan>,
}

/// Facts about the input from one demux scan.
struct Probe {
    duration_s: f64,
    /// Start of the earliest stream, in ns. Output times start at 0.
    origin_ns: i64,
    video: usize,
    fps: Rational,
    /// Padding the container marks on the coded video picture.
    crop: Crop,
    audio: Vec<usize>,
}

pub(crate) const NS: Rational = Rational(1, 1_000_000_000);

/// Pixels to cut from the coded picture: the container frame cropping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Crop {
    top: u32,
    bottom: u32,
    left: u32,
    right: u32,
}

impl Crop {
    /// Read the frame-cropping side data of stream parameters.
    pub(crate) fn from_parameters(par: &codec::Parameters) -> Self {
        use ff::ffi::AVPacketSideDataType::AV_PKT_DATA_FRAME_CROPPING;
        // SAFETY: `as_ptr` gives the valid `AVCodecParameters` of `par`.
        // `coded_side_data` points to `nb_coded_side_data` entries, and each
        // `data` points to `size` valid bytes.
        unsafe {
            let p = par.as_ptr();
            if (*p).coded_side_data.is_null() {
                return Self::default();
            }
            let list = std::slice::from_raw_parts(
                (*p).coded_side_data,
                usize::try_from((*p).nb_coded_side_data).unwrap_or(0),
            );
            for sd in list {
                if sd.type_ == AV_PKT_DATA_FRAME_CROPPING && sd.size >= 16 && !sd.data.is_null() {
                    let d = std::slice::from_raw_parts(sd.data, 16);
                    let n = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
                    // Layout: top, bottom, left, right.
                    return Self {
                        top: n(0),
                        bottom: n(4),
                        left: n(8),
                        right: n(12),
                    };
                }
            }
        }
        Self::default()
    }

    fn is_none(self) -> bool {
        self == Self::default()
    }

    /// Size left after the crop, or `None` when nothing is left.
    pub(crate) fn apply_to(self, width: u32, height: u32) -> Option<(u32, u32)> {
        let w = width.checked_sub(self.left.checked_add(self.right)?)?;
        let h = height.checked_sub(self.top.checked_add(self.bottom)?)?;
        (w > 0 && h > 0).then_some((w, h))
    }
}

/// The frame rate of a video stream. A stream with no rate gets 30 fps.
pub(crate) fn stream_fps(st: &format::stream::Stream<'_>) -> Rational {
    let positive = |f: Rational| f.numerator() > 0 && f.denominator() > 0;
    [st.avg_frame_rate(), st.rate()]
        .into_iter()
        .find(|f| positive(*f))
        .unwrap_or(Rational(30, 1))
}

fn scan(input: &Path) -> Result<Probe, ShrinkError> {
    let mut ictx = crate::open_local(input)?;
    let video = ictx
        .streams()
        .best(media::Type::Video)
        .ok_or_else(|| ShrinkError::BadInput("no video stream".into()))?;
    let crop = Crop::from_parameters(&video.parameters());
    let (video_idx, fps) = (video.index(), stream_fps(&video));
    let tbs: Vec<Rational> = ictx.streams().map(|s| s.time_base()).collect();
    let audio: Vec<usize> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == media::Type::Audio)
        .map(|s| s.index())
        .collect();
    let container_us = ictx.duration();
    let mut first = i64::MAX;
    let mut last = i64::MIN;
    for (s, pkt) in ictx.packets() {
        let i = s.index();
        if i != video_idx && !audio.contains(&i) {
            continue;
        }
        if let Some(p) = pkt.pts().or(pkt.dts()) {
            let start = p.rescale(tbs[i], NS);
            // Audio before 0 is encoder priming: the decoder drops it.
            first = first.min(if i == video_idx { start } else { start.max(0) });
            last = last.max(start + pkt.duration().max(0).rescale(tbs[i], NS));
        }
    }
    let origin_ns = if first == i64::MAX {
        0
    } else {
        first.min(0).max(first)
    };
    let span_s = if last > first {
        (last - first) as f64 / 1e9
    } else {
        0.0
    };
    let duration_s = if container_us > 0 {
        container_us as f64 / 1e6
    } else {
        span_s
    };
    if duration_s <= 0.0 {
        return Err(ShrinkError::BadInput("no duration".into()));
    }
    Ok(Probe {
        duration_s,
        origin_ns,
        video: video_idx,
        fps,
        crop,
        audio,
    })
}

fn again(e: &ff::Error) -> bool {
    matches!(e, ff::Error::Other { errno } if *errno == ff::util::error::EAGAIN)
        || matches!(e, ff::Error::Eof)
}

/// Output file with its stream time bases (known after the header).
pub(crate) struct Out {
    pub(crate) octx: format::context::Output,
    pub(crate) tb: Vec<Rational>,
}

impl Out {
    /// Write a packet of the mix to output stream `index`. The encoder
    /// priming comes before the first sample, so its time can be negative.
    /// The muxer needs that time to mark the priming (MP4 edit list,
    /// Matroska `CodecDelay`).
    pub(crate) fn write_audio(&mut self, index: usize, p: &EncodedPacket) -> Result<(), ff::Error> {
        let mut pkt = ff::Packet::copy(&p.data);
        pkt.set_pts(Some(p.pts));
        pkt.set_dts(Some(p.dts));
        pkt.set_duration(p.duration.max(0));
        if p.keyframe {
            pkt.set_flags(ff::packet::Flags::KEY);
        }
        pkt.set_stream(index);
        pkt.rescale_ts(Rational(1, TIME_BASE_DEN), self.tb[index]);
        pkt.write_interleaved(&mut self.octx)
    }
}

/// Video: decoder, scaler, optional VA-API uploader and encoder.
pub(crate) struct VideoPipe<'a> {
    dec: decoder::Video,
    /// Active hardware decoder API and surface pixel format, if any.
    hw: Option<(crate::hwdec::HwDecode, Pixel)>,
    /// Reusable CPU frame for `av_hwframe_transfer_data`.
    download: frame::Video,
    pub(crate) enc: encoder::Video,
    /// VA-API frames context for CPU-frame upload when encoding with VA-API.
    upload: Option<&'a BufRef>,
    /// The scaler and the input (format, width, height) it was built for.
    scaler: Option<((Pixel, u32, u32), scaling::Context)>,
    in_tb: Rational,
    origin_pts: i64,
    width: u32,
    height: u32,
    fmt: Pixel,
    /// Container crop and the coded size it applies to.
    crop: Crop,
    coded: (u32, u32),
    /// Time of the last frame in ns, for progress.
    pub(crate) last_ns: i64,
    /// Frames outside `[from, to)` ns of the output timeline are dropped.
    /// A trim sets it: the decoder starts at a keyframe before the start.
    window_ns: Option<(i64, i64)>,
    /// The last frame before the window start. It is on screen at the
    /// start, so it opens the window at time 0 when no frame starts there.
    held: Option<frame::Video>,
    /// Index of the video stream in the output file.
    out_index: usize,
    /// Offset added to output timestamps for multi-segment concatenation.
    out_offset_ns: i64,
    /// Last PTS sent to `enc` (in `ENC_TB`), ensuring strictly increasing input PTS.
    last_in_pts: Option<i64>,
    /// Last written output DTS in `o.tb` units for monotonic clamping.
    last_dts: Option<i64>,
    /// Optional video effects (censors, crop, speed). Empty: zero overhead.
    effects: VideoEffects,
    /// Cached scaler from decoded pixel format to RGBA for effect processing.
    fx_to_rgba: Option<((Pixel, u32, u32), scaling::Context)>,
    /// Reusable buffer for cropped RGBA rows.
    fx_crop_buf: Vec<u8>,
}

impl<'a> VideoPipe<'a> {
    /// A pipe from the decoder of `vst` into `enc`. Output times start at
    /// `origin_ns` of the input clock. `fmt` is the pixel format that the
    /// encoder takes (or the software format of the VA-API frames).
    /// `out_index` is the output stream of the video.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open(
        vst: &format::stream::Stream<'_>,
        enc: encoder::Video,
        upload: Option<&'a BufRef>,
        fmt: Pixel,
        crop: Crop,
        origin_ns: i64,
        window_ns: Option<(i64, i64)>,
        out_index: usize,
    ) -> Result<Self, EncodeError> {
        let (dec, hw) =
            crate::hwdec::open_video_decoder(vst, &crate::hwdec::HwDecode::order(), &enc)?;
        let coded = (dec.width(), dec.height());
        let (width, height) = (enc.width(), enc.height());
        Ok(Self {
            dec,
            hw,
            download: frame::Video::empty(),
            enc,
            upload,
            scaler: None,
            in_tb: vst.time_base(),
            origin_pts: origin_ns.rescale(NS, vst.time_base()),
            width,
            height,
            fmt,
            crop,
            coded,
            last_ns: 0,
            window_ns,
            held: None,
            out_index,
            out_offset_ns: 0,
            last_in_pts: None,
            last_dts: None,
            effects: VideoEffects::default(),
            fx_to_rgba: None,
            fx_crop_buf: Vec::new(),
        })
    }

    /// Attach video effects (censors, crop, speed) to this pipe.
    pub(crate) fn set_effects(&mut self, effects: VideoEffects) {
        self.effects = effects;
    }

    /// Start a new input segment `[from_ns, to_ns)` placed at `out_offset_ns`
    /// on the output timeline. Reopens the decoder cleanly while keeping the
    /// encoder, scaler, and output stream continuous.
    pub(crate) fn begin_segment(
        &mut self,
        vst: &format::stream::Stream<'_>,
        from_ns: i64,
        to_ns: i64,
        out_offset_ns: i64,
    ) -> Result<(), EncodeError> {
        let (dec, hw) =
            crate::hwdec::open_video_decoder(vst, &crate::hwdec::HwDecode::order(), &self.enc)?;
        self.dec = dec;
        self.hw = hw;
        self.in_tb = vst.time_base();
        self.origin_pts = from_ns.rescale(NS, vst.time_base());
        self.window_ns = Some((0, to_ns - from_ns));
        self.out_offset_ns = out_offset_ns;
        self.held = None;
        self.last_ns = 0;
        Ok(())
    }

    /// Flush the decoder at the end of a segment without closing the encoder.
    pub(crate) fn end_segment(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        self.dec.send_eof()?;
        self.drain_dec(out)?;
        self.flush_held(out)
    }

    /// Flush the encoder after all segments have been ended with `end_segment`.
    pub(crate) fn finish_encoder(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        self.enc.send_eof()?;
        self.drain_enc(out)
    }

    pub(crate) fn send(
        &mut self,
        pkt: &ff::Packet,
        out: &mut Option<Out>,
    ) -> Result<(), EncodeError> {
        self.dec.send_packet(pkt)?;
        self.drain_dec(out)
    }

    pub(crate) fn finish(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        self.dec.send_eof()?;
        self.drain_dec(out)?;
        self.flush_held(out)?;
        self.enc.send_eof()?;
        self.drain_enc(out)
    }

    fn drain_dec(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        let mut f = frame::Video::empty();
        loop {
            match self.dec.receive_frame(&mut f) {
                Ok(()) => {
                    let mut dl = std::mem::replace(&mut self.download, frame::Video::empty());
                    let res = if crate::hwdec::transfer_hw(self.hw, &f, &mut dl)? {
                        self.encode(&mut dl, out)
                    } else {
                        self.encode(&mut f, out)
                    };
                    self.download = dl;
                    res?;
                }
                Err(e) if again(&e) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Cut the container padding from a decoded frame. A frame of another
    /// size is left alone: the decoder has cropped it already. Returns
    /// whether the frame changed. The cropped planes may be unaligned, so
    /// the caller sends such a frame through the scaler.
    fn cut_padding(&self, f: &mut frame::Video) -> Result<bool, EncodeError> {
        if self.crop.is_none() || (f.width(), f.height()) != self.coded {
            return Ok(false);
        }
        // SAFETY: `as_mut_ptr` gives the valid `AVFrame` that `f` owns. The
        // crop fields are plain integers. `av_frame_apply_cropping` only
        // moves the plane pointers inside the frame buffers.
        let r = unsafe {
            let p = f.as_mut_ptr();
            (*p).crop_top = self.crop.top as usize;
            (*p).crop_bottom = self.crop.bottom as usize;
            (*p).crop_left = self.crop.left as usize;
            (*p).crop_right = self.crop.right as usize;
            ff::ffi::av_frame_apply_cropping(p, ff::ffi::AV_FRAME_CROP_UNALIGNED as i32)
        };
        if r < 0 {
            return Err(ff::Error::from(r).into());
        }
        Ok(true)
    }

    fn encode(&mut self, f: &mut frame::Video, out: &mut Option<Out>) -> Result<(), EncodeError> {
        let ts = f.timestamp().or(f.pts()).unwrap_or(0);
        let src_pts_ns = ts.rescale(self.in_tb, NS);
        self.last_ns = src_pts_ns - self.origin_pts.rescale(self.in_tb, NS);
        if let Some((from, to)) = self.window_ns {
            if self.last_ns < from {
                self.held = Some(f.clone());
                return Ok(());
            }
            if self.last_ns > from {
                self.flush_held(out)?;
            }
            self.held = None;
            if self.last_ns >= to {
                return Ok(());
            }
        }
        let pts = if self.effects.has_speed_change() {
            let speed = f64::from(self.effects.effective_speed());
            let base_ns = (ts - self.origin_pts).rescale(self.in_tb, NS) + self.out_offset_ns;
            ((base_ns as f64 / speed).round() as i64).rescale(NS, ENC_TB)
        } else {
            (ts - self.origin_pts).rescale(self.in_tb, ENC_TB)
                + self.out_offset_ns.rescale(NS, ENC_TB)
        };
        self.emit(f, pts, src_pts_ns, out)
    }

    /// Encode the held frame at the start of the window.
    fn flush_held(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        if let (Some(mut f), Some((from, _))) = (self.held.take(), self.window_ns) {
            let pts_ns = if self.effects.has_speed_change() {
                let speed = f64::from(self.effects.effective_speed());
                ((from + self.out_offset_ns) as f64 / speed).round() as i64
            } else {
                from + self.out_offset_ns
            };
            let src_pts_ns = (self.origin_pts.rescale(self.in_tb, NS)) + from;
            self.emit(&mut f, pts_ns.rescale(NS, ENC_TB), src_pts_ns, out)?;
        }
        Ok(())
    }

    fn emit(
        &mut self,
        f: &mut frame::Video,
        pts: i64,
        src_pts_ns: i64,
        out: &mut Option<Out>,
    ) -> Result<(), EncodeError> {
        let pts = match self.last_in_pts {
            Some(prev) if pts <= prev => prev + 1,
            _ => pts,
        };
        self.last_in_pts = Some(pts);
        let cropped = self.cut_padding(f)?;

        // Fast path: apply pixel effects only when censors are active or crop applies.
        let need_censors = self.effects.censors.iter().any(|c| c.is_active(src_pts_ns));
        let crop_px = self
            .effects
            .crop
            .and_then(|c| c.to_even_pixels(f.width(), f.height()));
        let mut fx_frame = None;
        if need_censors || crop_px.is_some() {
            let key = (f.format(), f.width(), f.height());
            if self.fx_to_rgba.as_ref().is_none_or(|(k, _)| *k != key) {
                let ctx = scaling::Context::get(
                    key.0,
                    key.1,
                    key.2,
                    Pixel::RGBA,
                    key.1,
                    key.2,
                    scaling::Flags::BILINEAR,
                )?;
                self.fx_to_rgba = Some((key, ctx));
            }
            let mut rgba = frame::Video::empty();
            if let Some((_, s)) = self.fx_to_rgba.as_mut() {
                s.run(f, &mut rgba)?;
            }
            if need_censors {
                let stride = rgba.stride(0);
                let (rw, rh) = (rgba.width(), rgba.height());
                apply_censors_rgba(
                    rgba.data_mut(0),
                    stride,
                    rw,
                    rh,
                    src_pts_ns,
                    &self.effects.censors,
                );
            }
            if let Some((cx, cy, cw, ch)) = crop_px {
                let src_stride = rgba.stride(0);
                crop_rgba(
                    rgba.data(0),
                    src_stride,
                    cx,
                    cy,
                    cw,
                    ch,
                    &mut self.fx_crop_buf,
                );
                let mut cf = frame::Video::new(Pixel::RGBA, cw, ch);
                let dst_stride = cf.stride(0);
                let row_bytes = cw as usize * 4;
                let dst_data = cf.data_mut(0);
                for ly in 0..ch as usize {
                    let s_start = ly * row_bytes;
                    let d_start = ly * dst_stride;
                    dst_data[d_start..d_start + row_bytes]
                        .copy_from_slice(&self.fx_crop_buf[s_start..s_start + row_bytes]);
                }
                fx_frame = Some(cf);
            } else {
                fx_frame = Some(rgba);
            }
        }
        let has_fx = fx_frame.is_some();
        let work_frame: &mut frame::Video = fx_frame.as_mut().unwrap_or(f);
        let same = !cropped
            && !has_fx
            && work_frame.format() == self.fmt
            && work_frame.width() == self.width
            && work_frame.height() == self.height;
        if same {
            if let Some(frames) = self.upload {
                let mut hw = gpu::upload(frames, work_frame).map_err(|e| EncodeError::Hw(e.msg))?;
                hw.set_pts(Some(pts));
                self.enc.send_frame(&hw)?;
            } else {
                work_frame.set_pts(Some(pts));
                // The decoder picture type would force the frame type.
                work_frame.set_kind(ff::picture::Type::None);
                self.enc.send_frame(&*work_frame)?;
            }
        } else {
            let key = (work_frame.format(), work_frame.width(), work_frame.height());
            if self.scaler.as_ref().is_none_or(|(k, _)| *k != key) {
                let flags = if key.1 != self.width || key.2 != self.height {
                    scaling::Flags::LANCZOS
                } else {
                    scaling::Flags::BILINEAR
                };
                let ctx = scaling::Context::get(
                    key.0,
                    key.1,
                    key.2,
                    self.fmt,
                    self.width,
                    self.height,
                    flags,
                )?;
                self.scaler = Some((key, ctx));
            }
            let mut dst = frame::Video::empty();
            if let Some((_, s)) = self.scaler.as_mut() {
                s.run(work_frame, &mut dst)?;
            }
            if let Some(frames) = self.upload {
                let mut hw = gpu::upload(frames, &dst).map_err(|e| EncodeError::Hw(e.msg))?;
                hw.set_pts(Some(pts));
                self.enc.send_frame(&hw)?;
            } else {
                dst.set_pts(Some(pts));
                self.enc.send_frame(&dst)?;
            }
        }
        self.drain_enc(out)
    }

    fn drain_enc(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        let mut pkt = ff::Packet::empty();
        // SAFETY: `enc` owns a valid, open codec context.
        let frame_time = unsafe { Rational::from((*self.enc.as_ptr()).framerate) }.invert();
        loop {
            match self.enc.receive_packet(&mut pkt) {
                Ok(()) => {
                    if let Some(o) = out {
                        pkt.set_stream(self.out_index);
                        pkt.rescale_ts(ENC_TB, o.tb[self.out_index]);
                        // The frames have no duration in `ENC_TB`. Without
                        // one, the MP4 edit list ends at the start of the
                        // last frame and players skip it.
                        pkt.set_duration(1.rescale(frame_time, o.tb[self.out_index]));
                        let mut dts = pkt.dts().unwrap_or(0).max(0);
                        if let Some(prev) = self.last_dts
                            && dts <= prev
                        {
                            dts = prev + 1;
                        }
                        let pts = pkt.pts().unwrap_or(dts).max(dts);
                        self.last_dts = Some(dts);
                        pkt.set_pts(Some(pts));
                        pkt.set_dts(Some(dts));
                        pkt.write_interleaved(&mut o.octx)?;
                    }
                }
                Err(e) if again(&e) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Temporary directory for the 2-pass stats. It goes away on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, ShrinkError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("nyxov-shrink-{pid}-{nanos}-{seq}"));
            match std::fs::create_dir(&p) {
                Ok(()) => return Ok(Self(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(ShrinkError::BadInput(format!("temp dir: {e}"))),
            }
        }
        Err(ShrinkError::BadInput(
            "temp dir: could not allocate unique directory".into(),
        ))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            log::warn!("shrink: cannot remove {}: {e}", self.0.display());
        }
    }
}

/// Is process `pid` gone? Where that cannot be told, a file untouched for a
/// day counts as left behind.
fn leftover(pid: Option<u32>, path: &Path) -> bool {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|p| libc::pid_t::try_from(p).ok()) {
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
        return !alive;
    }
    let _ = pid;
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > std::time::Duration::from_secs(24 * 3600))
}

/// Remove `nyxov-shrink-*` temp dirs and `.<name>.*.part` files next to
/// `output` that a killed job left behind.
fn sweep_leftovers(output: &Path) {
    let pid_of = |s: &str| s.split('.').next().and_then(|p| p.parse::<u32>().ok());
    let mut stale: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(rest) = n.strip_prefix("nyxov-shrink-")
                && leftover(
                    rest.split('-').next().and_then(|p| p.parse().ok()),
                    &e.path(),
                )
                && e.path().is_dir()
            {
                stale.push(e.path());
            }
        }
    }
    let name = output.file_name().map(|n| n.to_string_lossy().into_owned());
    let dir = output.parent().filter(|d| !d.as_os_str().is_empty());
    if let (Some(name), Ok(entries)) = (name, std::fs::read_dir(dir.unwrap_or(Path::new(".")))) {
        let prefix = format!(".{name}.");
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(rest) = n.strip_prefix(&prefix)
                && n.ends_with(".part")
                && leftover(pid_of(rest), &e.path())
            {
                stale.push(e.path());
            }
        }
    }
    for p in stale {
        let r = if p.is_dir() {
            std::fs::remove_dir_all(&p)
        } else {
            std::fs::remove_file(&p)
        };
        if let Err(e) = r {
            log::warn!("shrink: cannot remove {}: {e}", p.display());
        }
    }
}

/// Keys that set rate control or quality, and the live capture thread cap.
/// `with_rate` removes them from a candidate option set, so the set cannot
/// fight the job rate control and Shrink uses every core.
const RATE_KEYS: [&str; 17] = [
    "rc",
    "rc_mode",
    "qp",
    "qp_i",
    "qp_p",
    "qp_b",
    "cq",
    "crf",
    "b",
    "maxrate",
    "bufsize",
    "global_quality",
    "multipass",
    "preset",
    "quality",
    "tune",
    "threads",
];

/// A candidate option set with the Shrink rate control on top. Pure.
///
/// The candidate set keeps its other keys, for example `bf` of the full
/// VA-API set. The keys in `job` replace the keys of the same name.
pub(crate) fn with_rate(set: &EncoderOptions, job: EncoderOptions) -> EncoderOptions {
    let mut out: EncoderOptions = set
        .iter()
        .filter(|(k, _)| !RATE_KEYS.contains(k) && !job.iter().any(|(j, _)| j == k))
        .cloned()
        .collect();
    out.extend(job);
    out
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_video(
    c: &Candidate,
    options: &EncoderOptions,
    width: u32,
    height: u32,
    fps: Rational,
    fmt: Pixel,
    upload: Option<&BufRef>,
    tags: ColorTags,
) -> Result<encoder::Video, ff::Error> {
    let open = |device: Option<BufRef>| {
        let codec = encoder::find_by_name(c.encoder).ok_or(ff::Error::EncoderNotFound)?;
        let mut enc = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()?;
        enc.set_width(width);
        enc.set_height(height);
        match upload {
            Some(frames) => {
                enc.set_format(Pixel::VAAPI);
                let r = frames
                    .new_ref()
                    .map_err(|_| ff::Error::from(ff::ffi::AVERROR(ff::ffi::ENOMEM)))?;
                // SAFETY: the context is valid and not open. It takes ownership
                // of the new reference and frees it on close.
                unsafe { (*enc.as_mut_ptr()).hw_frames_ctx = r.into_raw() };
            }
            None => {
                enc.set_format(fmt);
                if let Some(d) = device {
                    // SAFETY: the context is valid and not open. It takes
                    // ownership of the reference and frees it on close.
                    unsafe { (*enc.as_mut_ptr()).hw_device_ctx = d.into_raw() };
                }
            }
        }
        tags.apply(&mut enc);
        enc.set_time_base(ENC_TB);
        enc.set_frame_rate(Some(fps));
        enc.set_flags(codec::Flags::GLOBAL_HEADER);
        let mut dict = Dictionary::new();
        for (k, v) in options {
            dict.set(k, v);
        }
        enc.open_with(dict)
    };
    if cfg!(target_os = "linux") && c.backend == Backend::Nvenc {
        // The decoder of the job shares this CUDA device (see
        // `open_video_decoder`). Without it, NVENC makes its own context on
        // the first GPU that can do the job.
        match gpu::hw_device(ff::ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, None, &[])
            .map_err(|e| e.to_string())
            .and_then(|d| open(Some(d)).map_err(|e| e.to_string()))
        {
            Ok(enc) => return Ok(enc),
            Err(e) => log::debug!("{} on a shared CUDA device: {e}", c.encoder),
        }
    }
    open(gpu::adapter_device(c.backend))
}

/// Progress of the job: the span of the current pass in 0..1.
struct Progress<'a> {
    cb: &'a mut dyn FnMut(f32),
    base: f32,
    span: f32,
    last: f32,
}

impl Progress<'_> {
    fn report(&mut self, fraction: f64) {
        let v = (self.base + self.span * fraction.clamp(0.0, 1.0) as f32).min(1.0);
        if v > self.last {
            self.last = v;
            (self.cb)(v);
        }
    }
}

/// One run over the input. Without `output` it is a stats pass: video
/// only, no file.
#[allow(clippy::too_many_arguments)]
fn run_pass(
    input: &Path,
    probe: &Probe,
    opts: &ShrinkOptions,
    segs: Option<&[TrimSegment]>,
    venc: encoder::Video,
    upload: Option<&BufRef>,
    output: Option<(&Path, Container)>,
    audio_codec: AudioCodec,
    audio_kbps: u32,
    vfmt: Pixel,
    cancel: &AtomicBool,
    prog: &mut Progress<'_>,
) -> Result<(), ShrinkError> {
    let mut ictx = crate::open_local(input)?;
    let (init_origin_ns, init_window_ns) = match segs {
        Some(list) => (list[0].start_ns, Some((0, list[0].duration_ns()))),
        None => (probe.origin_ns, None),
    };
    let (mut vpipe, mut out, mut mixer) = {
        let vst = ictx
            .stream(probe.video)
            .ok_or_else(|| ShrinkError::BadInput("video stream vanished".into()))?;
        let mut vpipe = VideoPipe::open(
            &vst,
            venc,
            upload,
            vfmt,
            probe.crop,
            init_origin_ns,
            init_window_ns,
            0,
        )?;
        if !opts.effects.is_empty() {
            vpipe.set_effects(opts.effects.clone());
        }
        let mut mixer = None;
        let out = match output {
            None => None,
            Some((path, container)) => {
                let mut octx = format::output_as(path, container.muxer())?;
                let mut ost = octx.add_stream(encoder::find(codec::Id::None))?;
                ost.set_parameters(codec::Parameters::from(&vpipe.enc));
                ost.set_metadata(copied_metadata(&vst));
                // SAFETY: `codecpar` is valid while the stream exists.
                unsafe {
                    (*ost.parameters().as_mut_ptr()).codec_tag = 0;
                }
                // The mix is output stream 1.
                mixer = open_mixer(&ictx, probe, opts, audio_codec, audio_kbps)?;
                if let Some(m) = &mixer {
                    add_copy_stream(
                        &mut octx,
                        m.stream_params().parameters.clone(),
                        stream_metadata(m.stream_params()),
                    )?;
                }
                octx.write_header_with(container_header(container))?;
                let tb = octx.streams().map(|s| s.time_base()).collect();
                Some(Out { octx, tb })
            }
        };
        (vpipe, out, mixer)
    };

    match segs {
        None => {
            let dur_ns = probe.duration_s * 1e9;
            for (s, pkt) in ictx.packets() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ShrinkError::Cancelled);
                }
                let i = s.index();
                if i == probe.video {
                    vpipe.send(&pkt, &mut out)?;
                    prog.report(vpipe.last_ns as f64 / dur_ns);
                } else if let (Some(o), Some(m)) = (out.as_mut(), mixer.as_mut()) {
                    for p in m.send(i, &pkt, probe.origin_ns)? {
                        o.write_audio(1, &p)?;
                    }
                }
            }
            vpipe.finish(&mut out)?;
            if let Some(o) = out.as_mut() {
                if let Some(m) = mixer.as_mut() {
                    for p in m.finish(probe.origin_ns)? {
                        o.write_audio(1, &p)?;
                    }
                }
                o.octx.write_trailer()?;
            }
        }
        Some(segs) => {
            let tbs: Vec<Rational> = ictx.streams().map(|s| s.time_base()).collect();
            let mut kept = vec![false; tbs.len()];
            kept[probe.video] = true;
            for &ai in &probe.audio {
                kept[ai] = true;
            }
            let total_ns = segs
                .iter()
                .map(TrimSegment::duration_ns)
                .sum::<i64>()
                .max(1) as f64;
            let mut out_offset_ns: i64 = 0;
            for (seg_idx, seg) in segs.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ShrinkError::Cancelled);
                }
                let seg_dur = seg.duration_ns();
                let out_end_ns = out_offset_ns + seg_dur;
                if seg_idx > 0 {
                    let vst = ictx
                        .stream(probe.video)
                        .ok_or_else(|| ShrinkError::BadInput("video stream vanished".into()))?;
                    vpipe.begin_segment(&vst, seg.start_ns, seg.end_ns, out_offset_ns)?;
                }
                if seg.start_ns > 0 || seg_idx > 0 {
                    let ts = seg.start_ns / 1000;
                    ictx.seek(ts, ..ts)?;
                }
                let mut select = Selector::exact((seg.start_ns, seg.end_ns), probe.video, &kept);
                for (s, pkt) in ictx.packets() {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ShrinkError::Cancelled);
                    }
                    let i = s.index();
                    let tb = tbs[i];
                    let pts_ns = pkt.pts().map(|t| to_ns(t, tb));
                    let dts_ns = pkt.dts().map(|t| to_ns(t, tb));
                    let straddles = probe.audio.contains(&i)
                        && pts_ns.is_some_and(|t| {
                            t < seg.start_ns && t + to_ns(pkt.duration(), tb) > seg.start_ns
                        });
                    match select.pick(i, pkt.is_key(), pts_ns, dts_ns) {
                        Pick::Skip if straddles => {}
                        Pick::Skip | Pick::Hold | Pick::NoStart => continue,
                        Pick::Stop => break,
                        Pick::Write => {}
                    }
                    if i == probe.video {
                        vpipe.send(&pkt, &mut out)?;
                        let pos = out_offset_ns + vpipe.last_ns.clamp(0, seg_dur);
                        prog.report(pos as f64 / total_ns);
                    } else if let (Some(o), Some(m)) = (out.as_mut(), mixer.as_mut()) {
                        for p in m.send_segment(i, &pkt, seg.start_ns, out_offset_ns, out_end_ns)? {
                            o.write_audio(1, &p)?;
                        }
                    }
                }
                vpipe.end_segment(&mut out)?;
                if let (Some(o), Some(m)) = (out.as_mut(), mixer.as_mut()) {
                    for p in m.end_segment(seg.start_ns, out_offset_ns, out_end_ns)? {
                        o.write_audio(1, &p)?;
                    }
                }
                out_offset_ns = out_end_ns;
            }
            vpipe.finish_encoder(&mut out)?;
            if let Some(o) = out.as_mut() {
                if let Some(m) = mixer.as_mut() {
                    for p in m.finish_segments()? {
                        o.write_audio(1, &p)?;
                    }
                }
                o.octx.write_trailer()?;
            }
        }
    }
    Ok(())
}

fn container_header(c: Container) -> Dictionary<'static> {
    let mut d = Dictionary::new();
    if c == Container::Mp4 {
        // A finished file with the index at the start plays while it loads.
        d.set("movflags", "+faststart");
    }
    d
}

/// Encoders for the video of `container`, best first.
///
/// MP4 and MKV get H.264: it plays in Discord, browsers and phones. H.264
/// never falls back to a software encoder in `Auto` (except the Windows
/// fallback of `candidates`). WebM holds only VP8, VP9 and AV1: it gets
/// AV1 from the hardware encoder of the profile vendor (NVIDIA Ada+, AMD
/// RDNA3+, Intel Arc), then `libsvtav1`. A GPU without AV1 fails to open
/// its candidate, so the next one runs.
fn video_candidates(
    profile: &GpuProfile,
    preference: BackendPreference,
    container: Container,
) -> Result<Vec<Candidate>, EncodeError> {
    let wanted = if container == Container::WebM {
        Codec::Av1
    } else {
        Codec::H264
    };
    let mut p = profile.clone();
    if wanted == Codec::Av1 {
        // The codec order of a profile has AV1 only when it comes first.
        p.recommended.codec = "av1".into();
    }
    let mut out: Vec<Candidate> = candidates(&p, u32::MAX, preference)?
        .into_iter()
        .filter(|c| c.codec == wanted)
        .collect();
    if wanted == Codec::Av1 {
        out.push(Candidate {
            encoder: "libsvtav1",
            backend: Backend::Software,
            codec: Codec::Av1,
            vendor: p.architecture.vendor,
            option_sets: vec![Vec::new()],
        });
    }
    Ok(out)
}

/// Candidates that can write the video of `container`, or the reason for
/// each one it skips. See `video_candidates`.
pub(crate) fn usable(
    profile: &GpuProfile,
    preference: BackendPreference,
    container: Container,
) -> Result<Vec<Candidate>, EncodeError> {
    let mut skipped = Vec::new();
    let mut out = Vec::new();
    for c in video_candidates(profile, preference, container)? {
        if encoder::find_by_name(c.encoder).is_none() {
            skipped.push(format!("{}: not in this FFmpeg build", c.encoder));
        } else {
            out.push(c);
        }
    }
    if out.is_empty() {
        if skipped.is_empty() {
            skipped.push("no candidate for this profile".into());
        }
        return Err(EncodeError::NoEncoder(skipped));
    }
    Ok(out)
}

/// Candidates for a Shrink job.
///
/// When `high_efficiency` is set and `preference` is `Auto`, real 2-pass
/// software encoding (`libx264`, `slow` preset) is preferred ahead of GPU
/// encoders because it produces dramatically sharper results at tight Discord
/// bitrates (10 MB / 25 MB).
fn usable_for(
    profile: &GpuProfile,
    preference: BackendPreference,
    high_efficiency: bool,
    container: Container,
) -> Result<Vec<Candidate>, EncodeError> {
    if !high_efficiency || preference != BackendPreference::Auto {
        return usable(profile, preference, container);
    }
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for pref in [BackendPreference::Software, BackendPreference::Auto] {
        match usable(profile, pref, container) {
            Ok(cands) => {
                for c in cands {
                    if !out
                        .iter()
                        .any(|existing: &Candidate| existing.encoder == c.encoder)
                    {
                        out.push(c);
                    }
                }
            }
            Err(EncodeError::NoEncoder(reasons)) => skipped.extend(reasons),
            Err(e) => return Err(e),
        }
    }
    if out.is_empty() {
        return Err(EncodeError::NoEncoder(skipped));
    }
    Ok(out)
}

/// Frames between keyframes of an encode: 2 s.
pub(crate) fn default_gop(fps: Rational) -> u32 {
    (fps.numerator() as u32 * 2 / fps.denominator().max(1) as u32).max(1)
}

/// An open video encoder for a single pass.
pub(crate) struct OpenedVideo {
    pub(crate) enc: encoder::Video,
    /// The VA-API frames context that `enc` uploads into.
    pub(crate) upload: Option<BufRef>,
    /// The pixel format that the encoder takes.
    pub(crate) fmt: Pixel,
}

/// Open the first candidate and option set that works, for one pass of a
/// job with rate control `rate`. The size is the output size. `tags` are
/// the colour tags of the source.
pub(crate) fn open_single_pass(
    cands: &[Candidate],
    rate: Rate,
    (w, h): (u32, u32),
    fps: Rational,
    tags: ColorTags,
) -> Result<OpenedVideo, EncodeError> {
    let mut attempts = Vec::new();
    for c in cands {
        let upload = if c.backend == Backend::Vaapi {
            match gpu::vaapi_upload_frames(c.vendor, w, h) {
                Ok(f) => Some(f),
                Err(e) => {
                    attempts.push(format!("{}: {e}", c.encoder));
                    continue;
                }
            }
        } else {
            None
        };
        let fmt = match c.backend {
            Backend::Software => Pixel::YUV420P,
            Backend::Nvenc | Backend::Vaapi | Backend::Amf | Backend::Qsv => Pixel::NV12,
        };
        for set in &c.option_sets {
            let gop = default_gop(fps);
            let o = with_rate(
                set,
                video_options(c.backend, c.codec, rate, Pass::Single, false, gop, None),
            );
            match open_video(c, &o, w, h, fps, fmt, upload.as_ref(), tags) {
                Ok(enc) => return Ok(OpenedVideo { enc, upload, fmt }),
                Err(e) => attempts.push(format!("{} {:?}: {e}", c.encoder, o)),
            }
        }
    }
    Err(EncodeError::NoEncoder(attempts))
}

/// Whether Shrink has an H.264 encoder (MP4, MKV) for `profile`. A cheap
/// check with no file access: callers can reject a job up front.
pub fn has_encoder(profile: &GpuProfile, preference: BackendPreference) -> bool {
    init().is_ok() && usable(profile, preference, Container::Mp4).is_ok()
}

/// Shrink `input` into `output`.
///
/// `progress` gets values from 0.0 to 1.0. Set `cancel` to stop the job:
/// the result is `Cancelled`. A failed job never touches an existing
/// `output`: the job writes a temporary file and renames it on success.
pub fn shrink(
    input: &Path,
    output: &Path,
    opts: &ShrinkOptions,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<ShrinkReport, ShrinkError> {
    // Fail before any file is made when no encoder can run.
    init()?;
    usable_for(
        &opts.profile,
        opts.backend,
        opts.high_efficiency,
        opts.container,
    )?;
    sweep_leftovers(output);
    // Write to a temporary file next to `output`. An existing `output` stays
    // until the job succeeds, and the rename replaces it in one step.
    let tmp = temp_output(output)?;
    let r = shrink_inner(input, &tmp, opts, progress, cancel).and_then(|report| {
        std::fs::rename(&tmp, output)
            .map_err(|e| ShrinkError::BadInput(format!("rename to {}: {e}", output.display())))?;
        Ok(report)
    });
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// A unique hidden temporary file in the folder of `output`. Same file system,
/// so the final rename is atomic.
fn temp_output(output: &Path) -> Result<PathBuf, ShrinkError> {
    let name = output.file_name().map_or_else(
        || "shrink".to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let pid = std::process::id();
    for _ in 0..1024 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = output.with_file_name(format!(".{name}.{pid}.{seq}.part"));
        match OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(ShrinkError::BadInput(format!(
                    "create {}: {e}",
                    p.display()
                )));
            }
        }
    }
    Err(ShrinkError::BadInput(format!(
        "create temp file for {}: already exists",
        output.display()
    )))
}

fn shrink_inner(
    input: &Path,
    output: &Path,
    opts: &ShrinkOptions,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<ShrinkReport, ShrinkError> {
    init()?;
    let segs = validate_segments(&opts.segments)?;
    let probe = scan(input)?;
    let eff_dur_s = effective_duration_s(&probe, segs.as_deref(), &opts.effects);
    let ShrinkTarget::SizeMb(mb) = opts.target;
    if !mb.is_finite() || mb <= 0.0 {
        return Err(ShrinkError::BadTarget(format!("{mb} MB")));
    }
    let target = (mb * MB) as u64;
    let audio_codec = AudioCodec::resolve(opts.container, opts.audio_codec);
    // Estimate audio bitrate with tentative plan, then measure real VBR mix.
    let probe_has_audio = !probe.audio.is_empty();
    let tentative = plan_bitrate_for(target, eff_dur_s, probe_has_audio, audio_codec)?;
    let (measured, has_audio) = measure_mix(
        input,
        &probe,
        opts,
        segs.as_deref(),
        eff_dur_s,
        audio_codec,
        tentative.audio_kbps,
        cancel,
    )?;
    let mut plan = if has_audio == probe_has_audio {
        tentative
    } else {
        plan_bitrate_for(target, eff_dur_s, has_audio, audio_codec)?
    };
    let budget_kbps = video_kbps_after_audio(target, eff_dur_s, measured)?;
    plan.video_kbps = if segs.is_none() && opts.effects.is_empty() {
        cap_video_kbps(
            budget_kbps,
            std::fs::metadata(input).map_or(u64::MAX, |m| m.len()),
            eff_dur_s,
        )
    } else {
        budget_kbps.min(MAX_VIDEO_KBPS)
    };
    let audio_kbps = plan.audio_kbps;
    let mut rate = Rate::Vbr {
        kbps: plan.video_kbps,
    };
    let cands = usable_for(
        &opts.profile,
        opts.backend,
        opts.high_efficiency,
        opts.container,
    )?;
    let ((cw0, ch0), tags) = {
        let ictx = crate::open_local(input)?;
        let st = ictx
            .stream(probe.video)
            .ok_or_else(|| ShrinkError::BadInput("video stream vanished".into()))?;
        // The re-encode keeps the colour of the source.
        let tags = ColorTags::of(&st.parameters());
        let d = codec::context::Context::from_parameters(st.parameters())?
            .decoder()
            .video()?;
        // The output has the cropped size. 4:2:0 needs even sizes.
        let (mut w, mut h) = probe
            .crop
            .apply_to(d.width(), d.height())
            .ok_or_else(|| ShrinkError::BadInput("crop leaves no picture".into()))?;
        if let Some((_, _, ew, eh)) = opts.effects.crop.and_then(|c| c.to_even_pixels(w, h)) {
            (w, h) = (ew, eh);
        }
        let (w, h) = (w & !1, h & !1);
        (plan_resolution(w, h, budget_kbps), tags)
    };
    let gop = default_gop(probe.fps);
    let tmp = TempDir::new()?;
    let mut attempts = Vec::new();
    for c in &cands {
        let (mut cw, mut ch) = (cw0, ch0);
        let mut upload = if c.backend == Backend::Vaapi {
            match gpu::vaapi_upload_frames(c.vendor, cw, ch) {
                Ok(f) => Some(f),
                Err(e) => {
                    attempts.push(format!("{}: {e}", c.encoder));
                    continue;
                }
            }
        } else {
            None
        };
        // x264 and x265 run 2 passes; libsvtav1 runs one.
        let two_pass = c.backend == Backend::Software && c.codec != Codec::Av1;
        let fmt = match c.backend {
            Backend::Software => Pixel::YUV420P,
            Backend::Nvenc | Backend::Vaapi | Backend::Amf | Backend::Qsv => Pixel::NV12,
        };
        let first_pass = if two_pass { Pass::First } else { Pass::Single };
        // The first option set that opens wins, as in `Encoder::open`.
        'sets: for set in &c.option_sets {
            let opts_for = |rate, pass, stats: Option<&str>| {
                with_rate(
                    set,
                    video_options(
                        c.backend,
                        c.codec,
                        rate,
                        pass,
                        opts.high_efficiency,
                        gop,
                        stats,
                    ),
                )
            };
            // The first try, kept while a fill-up retry runs: if that one
            // overshoots, the first try is the result.
            let mut first_try: Option<(PathBuf, u64)> = None;
            let mut prog = Progress {
                cb: progress,
                base: 0.0,
                span: 1.0,
                last: 0.0,
            };
            // Bitrate retries first; once they run out, each further try
            // steps the resolution down one rung.
            // The first try as the result, when a fill-up retry fails.
            let use_first = |(kept, bytes): (PathBuf, u64), retry: usize| {
                std::fs::copy(&kept, output)
                    .map_err(|e| ShrinkError::BadInput(format!("restore first try: {e}")))?;
                Ok(ShrinkReport {
                    output_bytes: bytes,
                    encoder: c.encoder,
                    two_pass,
                    retries: retry as u32,
                    plan: Some(plan),
                })
            };
            for retry in 0.. {
                let (base, span) = TRY_SPANS[retry.min(MAX_RETRIES)];
                // Use a fresh stats path per pass: on Windows, libx264's C
                // `rename("*.temp", "pass.log")` fails if the target exists or
                // is transiently held by another handle.
                let stats_seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let stats_path = tmp.0.join(format!("pass-{retry}-{stats_seq}.log"));
                let stats_str = stats_path.to_string_lossy().into_owned();
                let stats_opt = two_pass.then_some(stats_str.as_str());
                let o1 = opts_for(rate, first_pass, stats_opt);
                let venc = match open_video(c, &o1, cw, ch, probe.fps, fmt, upload.as_ref(), tags) {
                    Ok(v) => v,
                    Err(e) if retry == 0 => {
                        attempts.push(format!("{} {:?}: {e}", c.encoder, o1));
                        continue 'sets;
                    }
                    Err(e) => {
                        if let Some(ft) = first_try.take() {
                            (prog.cb)(1.0);
                            return use_first(ft, retry);
                        }
                        return Err(EncodeError::NoEncoder(vec![format!(
                            "{} retry: {e}",
                            c.encoder
                        )])
                        .into());
                    }
                };
                prog.base = base;
                prog.span = if two_pass { span / 2.0 } else { span };
                let passed = (|| -> Result<(), ShrinkError> {
                    if two_pass {
                        run_pass(
                            input,
                            &probe,
                            opts,
                            segs.as_deref(),
                            venc,
                            upload.as_ref(),
                            None,
                            audio_codec,
                            audio_kbps,
                            fmt,
                            cancel,
                            &mut prog,
                        )?;
                        prog.base = base + span / 2.0;
                        let o2 = opts_for(rate, Pass::Second, stats_opt);
                        let venc2 =
                            open_video(c, &o2, cw, ch, probe.fps, fmt, upload.as_ref(), tags)
                                .map_err(|e| {
                                    EncodeError::NoEncoder(vec![format!(
                                        "{} pass 2: {e}",
                                        c.encoder
                                    )])
                                })?;
                        run_pass(
                            input,
                            &probe,
                            opts,
                            segs.as_deref(),
                            venc2,
                            upload.as_ref(),
                            Some((output, opts.container)),
                            audio_codec,
                            audio_kbps,
                            fmt,
                            cancel,
                            &mut prog,
                        )?;
                    } else {
                        run_pass(
                            input,
                            &probe,
                            opts,
                            segs.as_deref(),
                            venc,
                            upload.as_ref(),
                            Some((output, opts.container)),
                            audio_codec,
                            audio_kbps,
                            fmt,
                            cancel,
                            &mut prog,
                        )?;
                    }
                    Ok(())
                })();
                if let Err(e) = passed {
                    return match first_try.take() {
                        Some(ft) if !matches!(e, ShrinkError::Cancelled) => {
                            (prog.cb)(1.0);
                            use_first(ft, retry)
                        }
                        _ => Err(e),
                    };
                }
                let output_bytes = std::fs::metadata(output).map_or(0, |m| m.len());
                // A size target is a hard limit. Encoders overshoot, so
                // encode the video again with a lower bitrate.
                let Rate::Vbr { kbps } = rate;
                if output_bytes > target
                    && let Some((kept, bytes)) = first_try.take()
                {
                    std::fs::copy(&kept, output)
                        .map_err(|e| ShrinkError::BadInput(format!("restore first try: {e}")))?;
                    (prog.cb)(1.0);
                    return Ok(ShrinkReport {
                        output_bytes: bytes,
                        encoder: c.encoder,
                        two_pass,
                        retries: retry as u32,
                        plan: Some(plan),
                    });
                }
                if output_bytes > target {
                    let missed = ShrinkError::TargetMissed {
                        bytes: output_bytes,
                        target_bytes: target,
                    };
                    let next = retry_video_kbps(kbps, target, output_bytes, measured, eff_dur_s);
                    let next = match next {
                        Some(k) if retry < MAX_RETRIES => k,
                        _ => {
                            let Some((w, h)) = step_down_resolution(cw, ch) else {
                                return Err(missed);
                            };
                            (cw, ch) = (w, h);
                            if c.backend == Backend::Vaapi {
                                upload = Some(
                                    gpu::vaapi_upload_frames(c.vendor, cw, ch)
                                        .map_err(|_| missed)?,
                                );
                            }
                            next.unwrap_or(MIN_VIDEO_KBPS)
                        }
                    };
                    rate = Rate::Vbr { kbps: next };
                    continue;
                }
                if retry == 0
                    && kbps == budget_kbps
                    && (output_bytes as f64) < target as f64 * UNDERSHOOT_RETRY
                    && let Some(next) =
                        retry_video_kbps(kbps, target, output_bytes, measured, eff_dur_s)
                {
                    let kept = tmp.0.join("first-try");
                    std::fs::copy(output, &kept)
                        .map_err(|e| ShrinkError::BadInput(format!("keep first try: {e}")))?;
                    first_try = Some((kept, output_bytes));
                    rate = Rate::Vbr {
                        kbps: next.min(MAX_VIDEO_KBPS),
                    };
                    continue;
                }
                (prog.cb)(1.0);
                return Ok(ShrinkReport {
                    output_bytes,
                    encoder: c.encoder,
                    two_pass,
                    retries: retry as u32,
                    plan: Some(plan),
                });
            }
        }
    }
    Err(EncodeError::NoEncoder(attempts).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEN_MB: u64 = 10_000_000;

    #[test]
    fn video_bitrate_is_capped() {
        // 1 s clip of 50 kB under a 10 MB target: the input rate (400 kbit/s)
        // is the cap.
        assert_eq!(cap_video_kbps(80_000, 50_000, 1.0), 400);
        // Input at 1 Mbit/s and a plan below it: no change.
        assert_eq!(cap_video_kbps(800, 125_000, 1.0), 800);
        // A tiny input never takes the video below the minimum.
        assert_eq!(cap_video_kbps(80_000, 100, 1.0), MIN_VIDEO_KBPS);
        // Unknown size or huge input: the hard cap, below INT_MAX in bit/s.
        assert_eq!(cap_video_kbps(u32::MAX, u64::MAX, 0.01), MAX_VIDEO_KBPS);
        assert!(u64::from(MAX_VIDEO_KBPS) * 2000 < i32::MAX as u64);
    }

    #[test]
    fn retry_bitrate_scales_the_video_part() {
        // 60 s, 128 kbit/s audio = 960 000 bytes. Target 10 MB.
        // Video was 4 000 kbit/s = 30 000 000 bytes and gave 10.6 MB.
        let other = 960_000.0;
        let actual = 10_600_000;
        let k = retry_video_kbps(4000, 10_000_000, actual, 128.0, 60.0).unwrap();
        let expect = 4000.0 * (9_500_000.0 - other) / (actual as f64 - other);
        assert_eq!(k, expect as u32);
        assert!(k < 4000);
        // The new size estimate stays under the target.
        let est = other + (actual as f64 - other) * f64::from(k) / 4000.0;
        assert!(est <= 10_000_000.0 * RETRY_MARGIN + 1.0);
        // Below the floor: no retry.
        assert_eq!(retry_video_kbps(160, 1_000_000, 2_000_000, 0.0, 60.0), None);
    }

    #[test]
    fn one_mix_track_at_96_kbps_when_it_fits() {
        // 60 s, budget 1293 kbit/s. The mix of any number of tracks is one
        // track at 96 kbit/s.
        let p = plan_bitrate(TEN_MB, 60.0, true).unwrap();
        assert_eq!(p.audio_kbps, MIX_AUDIO_KBPS);
        assert_eq!(p.video_kbps, 1293 - 96);
    }

    #[test]
    fn mix_drops_to_48_kbps_on_a_small_budget() {
        // 60 s, 2 MB: budget 258 kbit/s, a quarter is 64 kbit/s.
        let p = plan_bitrate(2_000_000, 60.0, true).unwrap();
        assert_eq!(p.audio_kbps, FALLBACK_AUDIO_KBPS);
        assert_eq!(p.video_kbps, 258 - 48);
    }

    #[test]
    fn aac_plan_uses_128_kbps_and_falls_back_to_64() {
        let p = plan_bitrate_for(TEN_MB, 60.0, true, AudioCodec::Aac).unwrap();
        assert_eq!(p.audio_kbps, AAC_AUDIO_KBPS);
        assert_eq!(p.video_kbps, 1293 - 128);
        // 60 s, 3 MB: budget 388 kbit/s, a quarter is 97 kbit/s (< 128).
        let p = plan_bitrate_for(3_000_000, 60.0, true, AudioCodec::Aac).unwrap();
        assert_eq!(p.audio_kbps, FALLBACK_AAC_KBPS);
        assert_eq!(p.video_kbps, 388 - 64);
    }

    #[test]
    fn no_audio_gives_all_to_video() {
        let p = plan_bitrate(TEN_MB, 60.0, false).unwrap();
        assert_eq!(p.audio_kbps, 0);
        assert_eq!(p.video_kbps, 1293);
    }

    #[test]
    fn impossible_target_is_an_error() {
        // 1 MB for 600 s is about 13 kbit/s.
        match plan_bitrate(1_000_000, 600.0, true) {
            Err(ShrinkError::TargetTooSmall {
                target_bytes,
                min_bytes,
            }) => {
                assert_eq!(target_bytes, 1_000_000);
                assert!(min_bytes > target_bytes);
            }
            other => panic!("{other:?}"),
        }
        assert!(plan_bitrate(TEN_MB, 0.0, false).is_err());
    }

    #[test]
    fn with_rate_replaces_rate_keys_and_keeps_the_rest() {
        let set: EncoderOptions = vec![
            ("rc_mode", "CQP".into()),
            ("qp", "24".into()),
            ("g", "120".into()),
            ("bf", "1".into()),
        ];
        let job = video_options(
            Backend::Vaapi,
            Codec::Hevc,
            Rate::Vbr { kbps: 800 },
            Pass::Single,
            false,
            60,
            None,
        );
        let o = with_rate(&set, job);
        assert_eq!(get(&o, "rc_mode"), Some("VBR"));
        assert_eq!(get(&o, "qp"), None);
        assert_eq!(get(&o, "bf"), Some("1"));
        assert_eq!(get(&o, "g"), Some("60"));
        assert_eq!(o.iter().filter(|(k, _)| *k == "g").count(), 1);
    }

    fn get<'a>(o: &'a EncoderOptions, k: &str) -> Option<&'a str> {
        o.iter().find(|(key, _)| *key == k).map(|(_, v)| v.as_str())
    }

    #[test]
    fn nvenc_fast_and_slow_pass() {
        let r = Rate::Vbr { kbps: 1000 };
        let fast = video_options(
            Backend::Nvenc,
            Codec::Hevc,
            r,
            Pass::Single,
            false,
            60,
            None,
        );
        assert_eq!(get(&fast, "multipass"), Some("qres"));
        assert_eq!(get(&fast, "rc"), Some("vbr"));
        assert_eq!(get(&fast, "b"), Some("1000k"));
        assert_eq!(get(&fast, "maxrate"), Some("1250k"));
        assert_eq!(get(&fast, "bufsize"), Some("2000k"));
        let slow = video_options(Backend::Nvenc, Codec::Hevc, r, Pass::Single, true, 60, None);
        assert_eq!(get(&slow, "multipass"), Some("fullres"));
        assert_eq!(get(&slow, "preset"), Some("p7"));
    }

    #[test]
    fn vaapi_and_software_options() {
        let r = Rate::Vbr { kbps: 800 };
        let v = video_options(
            Backend::Vaapi,
            Codec::H264,
            r,
            Pass::Single,
            false,
            60,
            None,
        );
        assert_eq!(get(&v, "rc_mode"), Some("VBR"));
        assert_eq!(get(&v, "multipass"), None);
        let s = video_options(
            Backend::Software,
            Codec::H264,
            r,
            Pass::Second,
            false,
            60,
            Some("/t/p.log"),
        );
        assert_eq!(get(&s, "x264-params"), Some("pass=2:stats=/t/p.log"));
        let w = video_options(
            Backend::Software,
            Codec::H264,
            r,
            Pass::First,
            false,
            60,
            Some(r"C:\Users\test\pass.log"),
        );
        assert_eq!(
            get(&w, "x264-params"),
            Some(r"pass=1:stats=C\:\\Users\\test\\pass.log")
        );
        let s = video_options(
            Backend::Software,
            Codec::H264,
            r,
            Pass::Single,
            false,
            60,
            None,
        );
        assert_eq!(get(&s, "b"), Some("800k"));
        assert_eq!(get(&s, "x264-params"), None);
        // libsvtav1: its own preset scale, one pass, no x264 params.
        let a = video_options(
            Backend::Software,
            Codec::Av1,
            r,
            Pass::Single,
            true,
            60,
            None,
        );
        assert_eq!(get(&a, "preset"), Some("8"));
        assert_eq!(get(&a, "b"), Some("800k"));
        assert_eq!(get(&a, "x264-params"), None);
    }

    #[test]
    fn temp_output_and_temp_dir_are_unique() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("clip.mp4");
        let t1 = temp_output(&out).unwrap();
        let t2 = temp_output(&out).unwrap();
        assert_ne!(t1, t2);
        assert!(t1.exists());
        assert!(t2.exists());

        let d1 = TempDir::new().unwrap();
        let d2 = TempDir::new().unwrap();
        assert_ne!(d1.0, d2.0);
        assert!(d1.0.is_dir());
        assert!(d2.0.is_dir());
    }

    #[test]
    fn x264_accepts_colon_in_escaped_stats_path() {
        let Some(_) = ff::encoder::find_by_name("libx264") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let stats = dir.path().join("C:pass.log");
        let stats_str = stats.to_string_lossy().into_owned();
        let opts = video_options(
            Backend::Software,
            Codec::H264,
            Rate::Vbr { kbps: 500 },
            Pass::First,
            false,
            60,
            Some(&stats_str),
        );
        let cand = Candidate {
            backend: Backend::Software,
            codec: Codec::H264,
            vendor: nyxov_core::Vendor::Intel,
            encoder: "libx264",
            option_sets: vec![Vec::new()],
        };
        if let Err(e) = open_video(
            &cand,
            &opts,
            64,
            64,
            Rational(30, 1),
            Pixel::YUV420P,
            None,
            ColorTags::screen(Backend::Software, Pixel::YUV420P),
        ) {
            panic!("libx264 failed with colon in stats path: {e}");
        }
    }

    #[test]
    fn step_down_walks_the_ladder() {
        assert_eq!(step_down_resolution(3840, 2160), Some((1920, 1080)));
        assert_eq!(step_down_resolution(1920, 1080), Some((1280, 720)));
        assert_eq!(step_down_resolution(1080, 1920), Some((720, 1280)));
        assert_eq!(step_down_resolution(1280, 720), Some((854, 480)));
        assert_eq!(step_down_resolution(854, 480), None);
        assert_eq!(step_down_resolution(640, 360), None);
    }

    #[test]
    fn plan_resolution_downscales_starved_bitrates() {
        // Generous bitrate keeps native resolution.
        assert_eq!(plan_resolution(2560, 1440, 6_000), (2560, 1440));
        assert_eq!(plan_resolution(1920, 1080, 3_500), (1920, 1080));
        // Below 5 Mbps: >1080p downscales to 1080p, preserving aspect ratio.
        assert_eq!(plan_resolution(3840, 2160, 4_000), (1920, 1080));
        assert_eq!(plan_resolution(2560, 1440, 4_000), (1920, 1080));
        assert_eq!(plan_resolution(3440, 1440, 4_000), (2580, 1080));
        // Below 2.2 Mbps: >720p downscales to 720p (including portrait).
        assert_eq!(plan_resolution(1920, 1080, 2_000), (1280, 720));
        assert_eq!(plan_resolution(2560, 1440, 1_500), (1280, 720));
        assert_eq!(plan_resolution(1080, 1920, 1_800), (720, 1280));
        assert_eq!(plan_resolution(1280, 720, 1_500), (1280, 720));
        // Below 750 kbps: >480p downscales to 480p (even width/height).
        assert_eq!(plan_resolution(1280, 720, 600), (854, 480));
        // Never upscales small inputs.
        assert_eq!(plan_resolution(640, 360, 400), (640, 360));
    }

    #[test]
    fn high_efficiency_prefers_software_in_auto() {
        let Some(_) = ff::encoder::find_by_name("libx264") else {
            return;
        };
        let profile = GpuProfile::from_toml(
            r#"
            [architecture]
            vendor = "nvidia"
            generation = "turing"
            [recommended]
            codec = "hevc"
            rate_control = "cqp"
            cqp_value = 22
            b_frames = 2
            keyframe_interval_sec = 2
            max_resolution = "1080p"
            fps = 60
            buffer_seconds = 30
            buffer_storage = "ram"
            "#,
        )
        .unwrap();
        let he = usable_for(&profile, BackendPreference::Auto, true, Container::Mp4).unwrap();
        assert_eq!(he[0].backend, Backend::Software);
        assert_eq!(he[0].encoder, "libx264");
        if let Ok(fast) = usable_for(&profile, BackendPreference::Auto, false, Container::Mkv) {
            #[cfg(not(target_os = "windows"))]
            assert!(fast.iter().all(|c| c.backend != Backend::Software));
            #[cfg(target_os = "windows")]
            if ff::encoder::find_by_name("h264_nvenc").is_some() {
                assert_eq!(fast[0].backend, Backend::Nvenc);
            }
        }
    }

    #[test]
    fn amf_and_qsv_shrink_options() {
        let r = Rate::Vbr { kbps: 1200 };
        let amf_vbr = video_options(Backend::Amf, Codec::H264, r, Pass::Single, false, 60, None);
        assert_eq!(get(&amf_vbr, "quality"), Some("balanced"));
        assert_eq!(get(&amf_vbr, "rc"), Some("vbr_peak"));
        assert_eq!(get(&amf_vbr, "b"), Some("1200k"));
        assert_eq!(get(&amf_vbr, "maxrate"), Some("1500k"));
        assert_eq!(get(&amf_vbr, "bufsize"), Some("2400k"));
        let amf_he = video_options(Backend::Amf, Codec::H264, r, Pass::Single, true, 60, None);
        assert_eq!(get(&amf_he, "quality"), Some("quality"));

        // `with_rate` strips live AMF CQP keys when switching to VBR.
        let amf_cqp: EncoderOptions = vec![
            ("rc", "cqp".into()),
            ("qp_i", "25".into()),
            ("qp_b", "25".into()),
        ];
        let merged = with_rate(&amf_cqp, amf_vbr);
        assert_eq!(get(&merged, "rc"), Some("vbr_peak"));
        assert_eq!(get(&merged, "qp_i"), None);
        assert_eq!(get(&merged, "qp_b"), None);

        let qsv_vbr = video_options(Backend::Qsv, Codec::H264, r, Pass::Single, false, 60, None);
        assert_eq!(get(&qsv_vbr, "preset"), Some("medium"));
        assert_eq!(get(&qsv_vbr, "b"), Some("1200k"));
        assert_eq!(get(&qsv_vbr, "maxrate"), Some("1500k"));
        assert_eq!(get(&qsv_vbr, "bufsize"), Some("2400k"));
        let qsv_he = video_options(Backend::Qsv, Codec::H264, r, Pass::Single, true, 60, None);
        assert_eq!(get(&qsv_he, "preset"), Some("slow"));
    }

    #[test]
    fn webm_gets_hardware_av1_then_svtav1() {
        let profile = GpuProfile::from_toml(
            r#"
            [architecture]
            vendor = "nvidia"
            generation = "ada"
            [recommended]
            codec = "hevc"
            rate_control = "cqp"
            cqp_value = 22
            b_frames = 0
            keyframe_interval_sec = 2
            max_resolution = "1440p"
            fps = 60
            buffer_seconds = 30
            buffer_storage = "ram"
            "#,
        )
        .unwrap();
        let names = |pref, container| -> Vec<&'static str> {
            video_candidates(&profile, pref, container)
                .unwrap()
                .iter()
                .map(|c| c.encoder)
                .collect()
        };
        assert_eq!(
            names(BackendPreference::Auto, Container::WebM),
            ["av1_nvenc", "libsvtav1"]
        );
        assert_eq!(
            names(BackendPreference::Software, Container::WebM),
            ["libsvtav1"]
        );
        let mp4 = names(BackendPreference::Auto, Container::Mp4);
        assert_eq!(mp4[0], "h264_nvenc");
        assert!(!mp4.contains(&"hevc_nvenc"));
    }
}
