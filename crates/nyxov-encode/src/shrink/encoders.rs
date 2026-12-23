//! Encoder options, candidates and opening.

use super::*;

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

/// Keys that set rate control or quality, and the live capture thread cap.
/// `with_rate` removes them from a candidate option set, so the set cannot
/// fight the job rate control and Shrink uses every core.
const RATE_KEYS: [&str; 20] = [
    "rc",
    "rc_mode",
    "qp",
    "qp_i",
    "qp_p",
    "qp_b",
    "init_qpI",
    "init_qpP",
    "init_qpB",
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
        // LOOP_FILTER: AMF turns the deblocking filter off without it.
        enc.set_flags(codec::Flags::GLOBAL_HEADER | codec::Flags::LOOP_FILTER);
        let mut dict = Dictionary::new();
        let level = level_option(c.encoder, options, width, height, f64::from(fps));
        for (k, v) in options.iter().chain(&level) {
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

pub(super) fn container_header(c: Container) -> Dictionary<'static> {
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
pub(super) fn video_candidates(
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
pub(super) fn usable_for(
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
