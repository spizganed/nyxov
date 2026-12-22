//! The size and bitrate plan: resolution, kept parts and the audio mix size.

use super::*;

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
pub(super) fn step_down_resolution(width: u32, height: u32) -> Option<(u32, u32)> {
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
pub(super) const MAX_VIDEO_KBPS: u32 = 500_000;

/// Caps a planned video bitrate. Video above the bitrate of the input
/// file gains no quality, and the encoder options need `MAX_VIDEO_KBPS`.
/// The cap never goes below `MIN_VIDEO_KBPS`. Pure.
pub(super) fn cap_video_kbps(kbps: u32, input_bytes: u64, duration_s: f64) -> u32 {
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
pub(super) fn retry_video_kbps(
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
pub(super) fn validate_segments(
    segs: &[TrimSegment],
) -> Result<Option<Vec<TrimSegment>>, ShrinkError> {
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

pub(super) fn effective_duration_s(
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
pub(super) fn open_mixer(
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
pub(super) fn measure_mix(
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
