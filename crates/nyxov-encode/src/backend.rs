//! Encoder backend selection and option mapping.
//!
//! The functions in this module are pure. They turn a GPU profile into an
//! ordered list of encoder candidates with FFmpeg option sets. No encoder
//! opens here; `Encoder::open` tries the candidates in order.

use nyxov_core::{GpuProfile, Recommended, Vendor, effective_b_frames};

use crate::EncodeError;

/// Video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    /// Parse the `codec` field of a profile.
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "h264" => Some(Self::H264),
            "hevc" | "h265" => Some(Self::Hevc),
            "av1" => Some(Self::Av1),
            _ => None,
        }
    }
}

/// Encoder backend family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Backend {
    Nvenc,
    Vaapi,
    /// AMD Advanced Media Framework (Windows).
    Amf,
    /// Intel Quick Sync Video (Windows).
    Qsv,
    /// libx264 / libx265. Fallback on Windows, or tests and development.
    Software,
}

/// Which backend family the caller wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendPreference {
    /// The hardware backend for the profile vendor. On Windows, falls back to
    /// software (`libx265` / `libx264`) if the hardware encoder fails to open.
    #[default]
    Auto,
    /// Software encoders only. Only when the user config asks for it.
    Software,
}

/// Rate control mode of a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateControl {
    Cqp,
    Vbr,
    Cbr,
}

impl RateControl {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "cqp" => Some(Self::Cqp),
            "vbr" => Some(Self::Vbr),
            "cbr" => Some(Self::Cbr),
            _ => None,
        }
    }
}

/// FFmpeg encoder options as `(key, value)` pairs, in order.
pub type EncoderOptions = Vec<(&'static str, String)>;

/// One encoder to try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// FFmpeg encoder name, for example `hevc_nvenc`.
    pub encoder: &'static str,
    pub backend: Backend,
    pub codec: Codec,
    pub vendor: Vendor,
    /// Option sets to try in order. The first set that opens wins.
    pub option_sets: Vec<EncoderOptions>,
}

/// Default QP when the profile has no `cqp_value`.
const DEFAULT_QP: u32 = 23;

/// AV1 quantizer index (0-255) for each H.264 or HEVC QP (0-51), by equal
/// step size: 2^((qp-4)/6) pixels against the 8-bit AC table of AV1.
/// Never 0: that is lossless AV1.
const AV1_QINDEX: [u8; 52] = [
    1, 1, 1, 1, 1, 2, 3, 4, 6, 7, 9, 11, 13, 16, 18, 22, 25, 29, 33, 38, 44, 50, 57, 65, 74, 84,
    95, 101, 108, 116, 123, 130, 137, 143, 150, 156, 163, 169, 176, 182, 188, 194, 201, 207, 213,
    219, 225, 231, 237, 243, 249, 255,
];

/// The constant QP of a profile on the scale of `codec`. The profile has
/// the scale of H.264 and HEVC.
fn constant_qp(rec: &Recommended, codec: Codec) -> String {
    let qp = rec.cqp_value.unwrap_or(DEFAULT_QP);
    match codec {
        Codec::Av1 => av1_qindex(qp as f32),
        Codec::H264 | Codec::Hevc => qp.to_string(),
    }
}

fn av1_qindex(qp: f32) -> String {
    AV1_QINDEX[(qp.round() as usize).min(51)].to_string()
}

/// FFmpeg encoder name for a backend and codec.
pub fn encoder_name(backend: Backend, codec: Codec) -> Option<&'static str> {
    match (backend, codec) {
        (Backend::Nvenc, Codec::H264) => Some("h264_nvenc"),
        (Backend::Nvenc, Codec::Hevc) => Some("hevc_nvenc"),
        (Backend::Nvenc, Codec::Av1) => Some("av1_nvenc"),
        (Backend::Vaapi, Codec::H264) => Some("h264_vaapi"),
        (Backend::Vaapi, Codec::Hevc) => Some("hevc_vaapi"),
        (Backend::Vaapi, Codec::Av1) => Some("av1_vaapi"),
        (Backend::Amf, Codec::H264) => Some("h264_amf"),
        (Backend::Amf, Codec::Hevc) => Some("hevc_amf"),
        (Backend::Amf, Codec::Av1) => Some("av1_amf"),
        (Backend::Qsv, Codec::H264) => Some("h264_qsv"),
        (Backend::Qsv, Codec::Hevc) => Some("hevc_qsv"),
        (Backend::Qsv, Codec::Av1) => Some("av1_qsv"),
        (Backend::Software, Codec::H264) => Some("libx264"),
        (Backend::Software, Codec::Hevc) => Some("libx265"),
        (Backend::Software, Codec::Av1) => None,
    }
}

/// Hardware backend for a GPU vendor on the given platform.
pub(crate) fn hw_backend_for_platform(vendor: Vendor, windows: bool) -> Backend {
    match vendor {
        Vendor::Nvidia => Backend::Nvenc,
        Vendor::Amd => {
            if windows {
                Backend::Amf
            } else {
                Backend::Vaapi
            }
        }
        Vendor::Intel => {
            if windows {
                Backend::Qsv
            } else {
                Backend::Vaapi
            }
        }
    }
}

/// Hardware backend for a GPU vendor on the current operating system.
pub fn hw_backend(vendor: Vendor) -> Backend {
    hw_backend_for_platform(vendor, cfg!(target_os = "windows"))
}

/// Codec order: the profile codec first, then HEVC, then H.264.
///
/// AV1 is never a fallback: `EncoderCaps::limit` puts it into the profile
/// of a GPU that opens nothing else.
pub fn codec_order(preferred: Codec) -> Vec<Codec> {
    let mut out = vec![preferred];
    for c in [Codec::Hevc, Codec::H264] {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// GOP length in frames: `fps * keyframe_interval_sec`, at least 1. A
/// product above `u32::MAX` stays at `u32::MAX`.
pub fn gop_frames(rec: &Recommended) -> u32 {
    rec.fps.saturating_mul(rec.keyframe_interval_sec).max(1)
}

fn rate_control(rec: &Recommended) -> Result<RateControl, EncodeError> {
    RateControl::parse(&rec.rate_control)
        .ok_or_else(|| EncodeError::Profile(format!("unknown rate_control {}", rec.rate_control)))
}

/// Average bitrate option value. The profile value is in kbit/s.
fn bitrate(rec: &Recommended) -> Option<String> {
    rec.average_bitrate
        .filter(|&b| b > 0)
        .map(|b| format!("{b}k"))
}

fn flag(v: bool) -> String {
    if v { "1" } else { "0" }.to_string()
}

/// The quality value that gets `PEAK_KBPS`.
const PEAK_QUALITY: u32 = 22;
/// The ceiling at 1080p60. Of six test scenes only the hardest reach it, with
/// VMAF 96 and more (docs/BENCHMARKS.md, "Clip quality and size").
const PEAK_KBPS: f64 = 25_000.0;
/// Marks a bit rate in kbit/s for 1080p60. `scale_rates` replaces it when the
/// encoder opens, because only then the size of the picture is known.
const AT_1080P60: &str = "@1080p60";

/// The bit rate ceiling at 1080p60: twice as much for each 6 quality steps.
fn peak_kbps(quality: u32) -> u32 {
    let steps = f64::from(PEAK_QUALITY) - f64::from(quality.min(51));
    (PEAK_KBPS * 2f64.powf(steps / 6.0)).round() as u32
}

/// VBR without a bit rate, for AMD and Intel: at most the ceiling on average,
/// and never better than the quality value, so calm scenes stay small. Their
/// own quality modes cost more: QVBR needs the pre-analysis on AMD, which
/// loads the graphics cores (AMF docs, Mesa `radeon_vcn_enc.c`).
///
/// `None` when the user set another rate control or a bit rate.
fn limited_vbr(rec: &Recommended, codec: Codec) -> Result<Option<EncoderOptions>, EncodeError> {
    if rate_control(rec)? != RateControl::Vbr || bitrate(rec).is_some() {
        return Ok(None);
    }
    let quality = rec.target_quality.or(rec.cqp_value).unwrap_or(DEFAULT_QP);
    let peak = peak_kbps(quality);
    let floor = match codec {
        Codec::Av1 => av1_qindex(quality as f32),
        Codec::H264 | Codec::Hevc => quality.to_string(),
    };
    Ok(Some(vec![
        ("b", format!("{peak}{AT_1080P60}")),
        ("maxrate", format!("{}{AT_1080P60}", peak + peak / 2)),
        ("qmin", floor),
    ]))
}

/// The same profile with constant quality: for a driver that refuses VBR.
/// Intel needs the HuC firmware for it, for example.
fn constant_quality(rec: &Recommended) -> Recommended {
    Recommended {
        rate_control: "cqp".into(),
        ..rec.clone()
    }
}

/// `options` with each bit rate for 1080p60 as one for this size and frame
/// rate. More pixels and frames look more alike, so the rate grows slower.
pub(crate) fn scale_rates(
    options: &EncoderOptions,
    width: u32,
    height: u32,
    fps: u32,
) -> EncoderOptions {
    let pixels = f64::from(width) * f64::from(height) / f64::from(1920 * 1080);
    let factor = pixels.powf(0.75) * (f64::from(fps) / 60.0).sqrt();
    let scaled = |v: &str| {
        let kbps: f64 = v.strip_suffix(AT_1080P60)?.parse().ok()?;
        Some(format!(
            "{}k",
            (kbps * factor).clamp(500.0, 150_000.0) as u32
        ))
    };
    options
        .iter()
        .map(|(k, v)| (*k, scaled(v).unwrap_or_else(|| v.clone())))
        .collect()
}

/// NVENC options for a profile.
///
/// `b_frames` is the clamped value from `effective_b_frames`.
pub fn nvenc_options(
    rec: &Recommended,
    codec: Codec,
    b_frames: u32,
) -> Result<EncoderOptions, EncodeError> {
    let rc = rate_control(rec)?;
    let mut o: EncoderOptions = Vec::new();
    if let Some(p) = &rec.nvenc_preset {
        o.push(("preset", p.clone()));
    }
    match rc {
        RateControl::Cqp => {
            o.push(("rc", "constqp".into()));
            if codec == Codec::Av1 {
                // FFmpeg makes the QP of I- and B-frames from `qp` with
                // factors for the scale of H.264. So convert each one.
                let qp = rec.cqp_value.unwrap_or(DEFAULT_QP) as f32;
                o.push(("init_qpI", av1_qindex(qp * 0.8)));
                o.push(("init_qpP", av1_qindex(qp)));
                o.push(("init_qpB", av1_qindex(qp * 1.25 + 1.25)));
            } else {
                o.push(("qp", constant_qp(rec, codec)));
            }
        }
        RateControl::Vbr | RateControl::Cbr => {
            o.push((
                "rc",
                if rc == RateControl::Vbr { "vbr" } else { "cbr" }.into(),
            ));
            // `b = 0` with VBR lets `cq` drive quality, up to the ceiling.
            // Without maxrate, NVENC caps at ~16 Mbit/s. With `cq` FFmpeg
            // ignores the bit rate, so a set bit rate wins.
            let quality = rec.target_quality.or(rec.cqp_value).unwrap_or(DEFAULT_QP);
            let peak = format!("{}{AT_1080P60}", peak_kbps(quality));
            match (rc, bitrate(rec)) {
                (_, Some(b)) => o.push(("b", b)),
                (RateControl::Cbr, None) => o.push(("b", peak)),
                (_, None) => {
                    // AV1 has its own scale, 0 to 63. Tests on RTX 40 need 6
                    // to 7 more there than HEVC for the same picture.
                    let cq = match codec {
                        Codec::Av1 => (quality + 6).min(63),
                        Codec::H264 | Codec::Hevc => quality,
                    };
                    o.push(("cq", cq.to_string()));
                    o.push(("b", "0".into()));
                    o.push(("maxrate", peak));
                }
            }
            // Constant QP disables multipass, so only VBR and CBR set it.
            let mp = match rec.two_pass.as_deref() {
                Some("quarter_res") => "qres",
                Some("full_res") => "fullres",
                _ => "disabled",
            };
            o.push(("multipass", mp.into()));
        }
    }
    if let Some(v) = rec.spatial_aq {
        o.push(("spatial-aq", flag(v)));
    }
    if let Some(v) = rec.temporal_aq {
        o.push(("temporal-aq", flag(v)));
    }
    // The driver reserves as many pictures as the level allows: 16 for 1080p
    // above 60 fps, 54 MB more video memory. 4 is what it takes at 60 fps.
    if codec == Codec::H264 {
        o.push(("dpb_size", "4".into()));
    }
    o.push(("bf", b_frames.to_string()));
    // No output queue: each packet is fetched as soon as it is ready. The
    // default queue holds about one output buffer per surface (~80 MB at
    // 1080p with bf 2) and adds ~200 ms of video lag before the replay ring.
    o.push(("delay", "0".into()));
    // FFmpeg takes 12 surfaces with 2 B-frames, for two encoders at once. One
    // group in work and one waiting are enough here: 37 MB less memory. Only
    // our FFmpeg bundle obeys it with B-frames (tools/ffmpeg).
    o.push(("surfaces", (2 * (b_frames + 1)).max(4).to_string()));
    o.push(("g", gop_frames(rec).to_string()));
    Ok(o)
}

/// NVENC option sets: the profile, then without adaptive quantization and
/// B-frames for a driver that refuses one of them.
fn nvenc_option_sets(
    rec: &Recommended,
    codec: Codec,
    b_frames: u32,
) -> Result<Vec<EncoderOptions>, EncodeError> {
    let plain = Recommended {
        spatial_aq: Some(false),
        temporal_aq: Some(false),
        ..rec.clone()
    };
    let mut sets = vec![
        nvenc_options(rec, codec, b_frames)?,
        nvenc_options(&plain, codec, 0)?,
    ];
    sets.dedup();
    Ok(sets)
}

/// VA-API rate control and quality options. Every set includes these.
fn vaapi_core(rec: &Recommended, codec: Codec) -> Result<EncoderOptions, EncodeError> {
    // VA-API refuses VBR and CBR without a bit rate.
    let rc = match rate_control(rec)? {
        _ if bitrate(rec).is_none() => RateControl::Cqp,
        rc => rc,
    };
    let mut o: EncoderOptions = Vec::new();
    if let Some(limited) = limited_vbr(rec, codec)? {
        o.push(("rc_mode", "VBR".into()));
        o.extend(limited);
        o.push(("g", gop_frames(rec).to_string()));
        return Ok(o);
    }
    match rc {
        RateControl::Cqp => {
            o.push(("rc_mode", "CQP".into()));
            let qp = constant_qp(rec, codec);
            // av1_vaapi has no private `qp` option. It reads `global_quality`.
            let key = if codec == Codec::Av1 {
                "global_quality"
            } else {
                "qp"
            };
            o.push((key, qp));
        }
        RateControl::Vbr | RateControl::Cbr => {
            o.push((
                "rc_mode",
                if rc == RateControl::Vbr { "VBR" } else { "CBR" }.into(),
            ));
            if let Some(b) = bitrate(rec) {
                o.push(("b", b));
            }
        }
    }
    o.push(("g", gop_frames(rec).to_string()));
    Ok(o)
}

/// VA-API option sets: with the B-frames of the profile, then without, and
/// each with constant quality last. `bf` is always there, because FFmpeg
/// turns 2 B-frames on without it.
///
/// Intel up to the 14th generation has two encoders. FFmpeg takes the one
/// that uses the graphics cores, so all sets try `low_power` first. Newer
/// chips refuse that option and have only the right one.
pub fn vaapi_option_sets(
    rec: &Recommended,
    codec: Codec,
    b_frames: u32,
    vendor: Vendor,
) -> Result<Vec<EncoderOptions>, EncodeError> {
    let mut sets = Vec::new();
    let constant = constant_quality(rec);
    // Arc A on the `xe` driver opens with VBR and then fails on each frame
    // (intel/media-driver issue 2046). A lost recording is worse than a big
    // file, so Intel gets no limit here.
    let limited = limited_vbr(rec, codec)?.is_some();
    let first = if vendor == Vendor::Intel && limited {
        &constant
    } else {
        rec
    };
    for rec in [first, &constant] {
        let core = vaapi_core(rec, codec)?;
        for bf in [b_frames, 0] {
            let mut o = core.clone();
            o.push(("bf", bf.to_string()));
            if !sets.contains(&o) {
                sets.push(o);
            }
        }
    }
    if vendor == Vendor::Intel {
        let low_power = |o: &EncoderOptions| {
            let mut o = o.clone();
            o.push(("low_power", "1".into()));
            o
        };
        sets = sets.iter().map(low_power).chain(sets.clone()).collect();
    }
    Ok(sets)
}

/// HEVC levels, Main tier: `general_level_idc`, luma samples per picture,
/// luma samples per second and kbit/s (H.265 tables A.8 and A.9).
const HEVC_LEVELS: [(u32, u64, f64, u32); 13] = [
    (30, 36_864, 552_960.0, 128),
    (60, 122_880, 3_686_400.0, 1_500),
    (63, 245_760, 7_372_800.0, 3_000),
    (90, 552_960, 16_588_800.0, 6_000),
    (93, 983_040, 33_177_600.0, 10_000),
    (120, 2_228_224, 66_846_720.0, 12_000),
    (123, 2_228_224, 133_693_440.0, 20_000),
    (150, 8_912_896, 267_386_880.0, 25_000),
    (153, 8_912_896, 534_773_760.0, 40_000),
    (156, 8_912_896, 1_069_547_520.0, 60_000),
    (180, 35_651_584, 1_069_547_520.0, 60_000),
    (183, 35_651_584, 2_139_095_040.0, 120_000),
    (186, 35_651_584, 4_278_190_080.0, 240_000),
];

/// The lowest HEVC level that allows the size, the frame rate and the bit
/// rate (0: not known). `None`: no level does.
pub(crate) fn hevc_level(width: u32, height: u32, fps: f64, kbps: u32) -> Option<u32> {
    // The encoder codes whole blocks.
    let [w, h] = [width, height].map(|v| u64::from(v).next_multiple_of(16));
    let size = w * h;
    HEVC_LEVELS
        .iter()
        .find(|&&(_, picture, rate, max_kbps)| {
            size <= picture
                && w.max(h).pow(2) <= 8 * picture
                && size as f64 * fps <= rate
                && kbps <= max_kbps
        })
        .map(|l| l.0)
}

/// The `level` option of `hevc_vaapi`. FFmpeg picks the level without the
/// frame rate: level 4 for 1080p60, which needs 4.1. The other encoders
/// know the frame rate.
pub(crate) fn level_option(
    encoder: &str,
    options: &EncoderOptions,
    width: u32,
    height: u32,
    fps: f64,
) -> Option<(&'static str, String)> {
    if encoder != "hevc_vaapi" {
        return None;
    }
    let kbps = options
        .iter()
        .find(|(k, _)| *k == "b")
        .and_then(|(_, v)| v.strip_suffix('k')?.parse().ok())
        .unwrap_or(0);
    hevc_level(width, height, fps, kbps).map(|l| ("level", l.to_string()))
}

/// AMD AMF rate control and quality options. Every set includes these.
fn amf_core(rec: &Recommended, codec: Codec) -> Result<EncoderOptions, EncodeError> {
    let rc = rate_control(rec)?;
    // async_depth: frames in flight. FFmpeg's 16 holds about 130 MB of
    // 1080p BGRA textures; 4 keeps the encoder busy.
    let quality = if rec.fps > 60 { "speed" } else { "balanced" };
    let mut o: EncoderOptions = vec![("quality", quality.into()), ("async_depth", "4".into())];
    if let Some(limited) = limited_vbr(rec, codec)? {
        o.push(("rc", "vbr_peak".into()));
        o.extend(limited);
        // Extra analysis passes. Off is AMD's default too.
        o.extend(["preanalysis", "preencode", "vbaq"].map(|k| (k, "0".into())));
        o.push(("g", gop_frames(rec).to_string()));
        return Ok(o);
    }
    match rc {
        RateControl::Cqp => {
            o.push(("rc", "cqp".into()));
            let qp = constant_qp(rec, codec);
            o.push(("qp_i", qp.clone()));
            o.push(("qp_p", qp.clone()));
            // Only `h264_amf` exposes `qp_b`; `hevc_amf` and `av1_amf` do not.
            if codec == Codec::H264 {
                o.push(("qp_b", qp));
            }
        }
        RateControl::Vbr => {
            o.push(("rc", "vbr_peak".into()));
            if let Some(kbps) = rec.average_bitrate.filter(|&b| b > 0) {
                o.push(("b", format!("{kbps}k")));
                // Without it the driver takes its own peak (AMF documents
                // 20 or 30 Mbit/s), also below the average.
                o.push(("maxrate", format!("{}k", kbps.saturating_add(kbps / 2))));
            }
        }
        RateControl::Cbr => {
            o.push(("rc", "cbr".into()));
            if let Some(b) = bitrate(rec) {
                o.push(("b", b));
            }
        }
    }
    o.push(("g", gop_frames(rec).to_string()));
    Ok(o)
}

/// AMD AMF option sets: with `bf`, then without for the cards and codecs that
/// reject B-frames (`hevc_amf`, RDNA2), and each with constant quality last.
pub fn amf_option_sets(
    rec: &Recommended,
    codec: Codec,
    b_frames: u32,
) -> Result<Vec<EncoderOptions>, EncodeError> {
    let mut sets = Vec::new();
    for rec in [rec, &constant_quality(rec)] {
        let minimal = amf_core(rec, codec)?;
        let mut full = minimal.clone();
        full.push(("bf", b_frames.to_string()));
        for o in [full, minimal] {
            if !sets.contains(&o) {
                sets.push(o);
            }
        }
    }
    Ok(sets)
}

/// Intel QSV rate control and quality options. Every set includes these.
fn qsv_core(rec: &Recommended, codec: Codec) -> Result<EncoderOptions, EncodeError> {
    let rc = rate_control(rec)?;
    let mut o: EncoderOptions = Vec::new();
    if let Some(mut limited) = limited_vbr(rec, codec)? {
        // QSV takes `qmin` up to 51 only. The scale of AV1 ends at 255.
        limited.retain(|(k, _)| codec != Codec::Av1 || *k != "qmin");
        o.extend(limited);
        o.push(("g", gop_frames(rec).to_string()));
        return Ok(o);
    }
    match rc {
        RateControl::Cqp => {
            // QSV uses `global_quality` (ICQ) for constant-quality encoding
            // across h264_qsv, hevc_qsv, and av1_qsv.
            let qp = rec.cqp_value.unwrap_or(DEFAULT_QP).to_string();
            o.push(("global_quality", qp));
        }
        RateControl::Vbr => {
            if let Some(b) = bitrate(rec) {
                o.push(("b", b));
            } else if let Some(q) = rec.target_quality {
                o.push(("global_quality", q.to_string()));
            }
        }
        RateControl::Cbr => {
            if let Some(b) = bitrate(rec) {
                o.push(("b", b.clone()));
                o.push(("maxrate", b.clone()));
                o.push(("bufsize", b));
            }
        }
    }
    o.push(("g", gop_frames(rec).to_string()));
    Ok(o)
}

/// Intel QSV option sets: `low_power=1` first (needed on Intel Arc / DG2+
/// and AV1 QSV), then without it for older iGPUs lacking HuC firmware. Those
/// then encode on the graphics cores, so with the fastest preset. Constant
/// quality comes last for each. `bf` is always there, because without it the
/// driver picks B-frames.
pub fn qsv_option_sets(
    rec: &Recommended,
    codec: Codec,
    b_frames: u32,
) -> Result<Vec<EncoderOptions>, EncodeError> {
    let mut sets = Vec::new();
    for (low_power, preset) in [(true, "medium"), (false, "veryfast")] {
        for rec in [rec, &constant_quality(rec)] {
            let mut o = vec![("preset", preset.to_string())];
            o.extend(qsv_core(rec, codec)?);
            o.push(("bf", b_frames.to_string()));
            if low_power {
                o.push(("low_power", "1".into()));
            }
            if !sets.contains(&o) {
                sets.push(o);
            }
        }
    }
    Ok(sets)
}

/// Most encoder threads for live software capture: the game keeps the
/// other cores.
const SOFTWARE_THREADS: usize = 4;

/// Software options (libx264 / libx265) for live capture: the fastest
/// preset, no frame delay (`zerolatency`), at most 4 threads.
pub fn software_options(rec: &Recommended, b_frames: u32) -> Result<EncoderOptions, EncodeError> {
    let rc = rate_control(rec)?;
    let threads = std::thread::available_parallelism()
        .map_or(SOFTWARE_THREADS, |n| n.get().min(SOFTWARE_THREADS));
    let mut o: EncoderOptions = vec![
        ("preset", "ultrafast".into()),
        ("tune", "zerolatency".into()),
        ("threads", threads.to_string()),
    ];
    match rc {
        RateControl::Cqp => o.push(("qp", rec.cqp_value.unwrap_or(DEFAULT_QP).to_string())),
        RateControl::Vbr | RateControl::Cbr => match (bitrate(rec), rec.target_quality) {
            // A set bit rate wins, as with NVENC.
            (Some(b), _) => o.push(("b", b)),
            (None, Some(q)) => o.push(("crf", q.to_string())),
            (None, None) => {}
        },
    }
    o.push(("bf", b_frames.to_string()));
    o.push(("g", gop_frames(rec).to_string()));
    Ok(o)
}

/// Ordered encoder candidates for a profile on the given platform.
pub(crate) fn candidates_for_platform(
    profile: &GpuProfile,
    max_bframes: u32,
    preference: BackendPreference,
    windows: bool,
) -> Result<Vec<Candidate>, EncodeError> {
    let rec = &profile.recommended;
    let preferred = Codec::parse(&rec.codec)
        .ok_or_else(|| EncodeError::Profile(format!("unknown codec {}", rec.codec)))?;
    let bf = effective_b_frames(profile, max_bframes);
    let backends: Vec<Backend> = match preference {
        BackendPreference::Software => vec![Backend::Software],
        BackendPreference::Auto => {
            let hw = hw_backend_for_platform(profile.architecture.vendor, windows);
            if windows {
                vec![hw, Backend::Software]
            } else {
                vec![hw]
            }
        }
    };
    let mut out = Vec::new();
    for backend in backends {
        // libx265 is too slow for live capture: libx264 goes first.
        let codecs = match backend {
            Backend::Software => vec![Codec::H264, Codec::Hevc],
            _ => codec_order(preferred),
        };
        for codec in codecs {
            let Some(encoder) = encoder_name(backend, codec) else {
                continue;
            };
            let option_sets = match backend {
                Backend::Nvenc => nvenc_option_sets(rec, codec, bf)?,
                Backend::Vaapi => vaapi_option_sets(rec, codec, bf, profile.architecture.vendor)?,
                Backend::Amf => amf_option_sets(rec, codec, bf)?,
                Backend::Qsv => qsv_option_sets(rec, codec, bf)?,
                Backend::Software => vec![software_options(rec, bf)?],
            };
            out.push(Candidate {
                encoder,
                backend,
                codec,
                vendor: profile.architecture.vendor,
                option_sets,
            });
        }
    }
    Ok(out)
}

/// Ordered encoder candidates for a profile.
///
/// `max_bframes` is the live encoder limit (`NV_ENC_CAPS_NUM_MAX_BFRAMES`
/// on NVIDIA). Pass `u32::MAX` when no limit is known.
pub fn candidates(
    profile: &GpuProfile,
    max_bframes: u32,
    preference: BackendPreference,
) -> Result<Vec<Candidate>, EncodeError> {
    candidates_for_platform(
        profile,
        max_bframes,
        preference,
        cfg!(target_os = "windows"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(text: &str) -> GpuProfile {
        GpuProfile::from_toml(text).unwrap()
    }

    fn turing() -> GpuProfile {
        profile(
            r#"
            [architecture]
            vendor = "nvidia"
            generation = "turing"
            [recommended]
            codec = "hevc"
            rate_control = "cqp"
            cqp_value = 22
            nvenc_preset = "p5"
            two_pass = "disabled"
            spatial_aq = true
            temporal_aq = true
            b_frames = 2
            keyframe_interval_sec = 2
            max_resolution = "1440p"
            fps = 60
            buffer_seconds = 60
            buffer_storage = "ram"
            "#,
        )
    }

    fn rdna4() -> GpuProfile {
        profile(
            r#"
            [architecture]
            vendor = "amd"
            generation = "rdna4"
            [recommended]
            codec = "av1"
            rate_control = "cqp"
            cqp_value = 24
            b_frames = 1
            keyframe_interval_sec = 2
            max_resolution = "1440p"
            fps = 60
            buffer_seconds = 60
            buffer_storage = "ram"
            "#,
        )
    }

    fn get<'a>(o: &'a EncoderOptions, k: &str) -> Option<&'a str> {
        o.iter().find(|(key, _)| *key == k).map(|(_, v)| v.as_str())
    }

    #[test]
    fn nvenc_cqp_mapping() {
        let o = nvenc_options(&turing().recommended, Codec::Hevc, 2).unwrap();
        assert_eq!(get(&o, "preset"), Some("p5"));
        assert_eq!(get(&o, "rc"), Some("constqp"));
        assert_eq!(get(&o, "qp"), Some("22"));
        assert_eq!(get(&o, "spatial-aq"), Some("1"));
        assert_eq!(get(&o, "temporal-aq"), Some("1"));
        assert_eq!(get(&o, "bf"), Some("2"));
        assert_eq!(get(&o, "delay"), Some("0"));
        assert_eq!(get(&o, "surfaces"), Some("6"));
        assert_eq!(get(&o, "g"), Some("120"));
        assert_eq!(get(&o, "multipass"), None);
    }

    #[test]
    fn nvenc_tries_without_aq_and_b_frames_second() {
        let nvenc_sets = |p: &GpuProfile| {
            let c = candidates_for_platform(p, 2, BackendPreference::Auto, false).unwrap();
            c[0].option_sets.clone()
        };
        let mut p = turing();
        let sets = nvenc_sets(&p);
        assert_eq!(sets.len(), 2);
        assert_eq!(get(&sets[0], "spatial-aq"), Some("1"));
        assert_eq!(get(&sets[0], "bf"), Some("2"));
        assert_eq!(get(&sets[1], "spatial-aq"), Some("0"));
        assert_eq!(get(&sets[1], "temporal-aq"), Some("0"));
        assert_eq!(get(&sets[1], "bf"), Some("0"));
        assert_eq!(get(&sets[1], "qp"), Some("22"));
        // Nothing to leave out: one set.
        p.recommended.spatial_aq = Some(false);
        p.recommended.temporal_aq = Some(false);
        p.recommended.b_frames = 0;
        assert_eq!(nvenc_sets(&p).len(), 1);
    }

    #[test]
    fn nvenc_vbr_sets_multipass() {
        let mut p = turing();
        p.recommended.rate_control = "vbr".into();
        p.recommended.target_quality = Some(22);
        p.recommended.average_bitrate = Some(0);
        p.recommended.two_pass = Some("quarter_res".into());
        let o = nvenc_options(&p.recommended, Codec::Hevc, 2).unwrap();
        assert_eq!(get(&o, "rc"), Some("vbr"));
        assert_eq!(get(&o, "cq"), Some("22"));
        assert_eq!(get(&o, "b"), Some("0"));
        assert_eq!(get(&o, "maxrate"), Some("25000@1080p60"));
        let peak = |w, h, fps| {
            let o = scale_rates(&o, w, h, fps);
            get(&o, "maxrate").unwrap().to_string()
        };
        assert_eq!(peak(1920, 1080, 60), "25000k");
        assert_eq!(peak(1920, 1080, 120), "35355k");
        assert_eq!(peak(2560, 1440, 60), "38490k");
        assert_eq!(get(&o, "multipass"), Some("qres"));
        assert_eq!(get(&o, "qp"), None);
        for (q, cq) in [(22, "28"), (0, "6"), (51, "57")] {
            p.recommended.target_quality = Some(q);
            let o = nvenc_options(&p.recommended, Codec::Av1, 2).unwrap();
            assert_eq!(get(&o, "cq"), Some(cq));
        }
    }

    #[test]
    fn nvenc_vbr_with_bitrate_skips_uncapped_maxrate() {
        let mut p = turing();
        p.recommended.rate_control = "vbr".into();
        p.recommended.target_quality = Some(22);
        p.recommended.average_bitrate = Some(15000);
        let o = nvenc_options(&p.recommended, Codec::Hevc, 2).unwrap();
        assert_eq!(get(&o, "b"), Some("15000k"));
        assert_eq!(get(&o, "cq"), None, "it would turn the bit rate off");
        assert_eq!(get(&o, "maxrate"), None);
        assert_eq!(get(&o, "bufsize"), None);
    }

    #[test]
    fn nvenc_cbr_without_a_bitrate_takes_the_peak() {
        let mut p = turing();
        p.recommended.rate_control = "cbr".into();
        p.recommended.target_quality = Some(16);
        p.recommended.average_bitrate = None;
        let o = nvenc_options(&p.recommended, Codec::Hevc, 2).unwrap();
        assert_eq!(get(&o, "b"), Some("50000@1080p60"));
        assert_eq!(get(&o, "cq"), None);
    }

    #[test]
    fn nvidia_candidates_clamp_b_frames() {
        let c = candidates_for_platform(&turing(), 0, BackendPreference::Auto, false).unwrap();
        let names: Vec<_> = c.iter().map(|c| c.encoder).collect();
        assert_eq!(names, ["hevc_nvenc", "h264_nvenc"]);
        assert_eq!(get(&c[0].option_sets[0], "bf"), Some("0"));
    }

    #[test]
    fn av1_profile_falls_back_to_hevc_then_h264() {
        let c =
            candidates_for_platform(&rdna4(), u32::MAX, BackendPreference::Auto, false).unwrap();
        let names: Vec<_> = c.iter().map(|c| c.encoder).collect();
        assert_eq!(names, ["av1_vaapi", "hevc_vaapi", "h264_vaapi"]);
    }

    #[test]
    fn vaapi_tries_without_b_frames_second() {
        let sets = vaapi_option_sets(&rdna4().recommended, Codec::Av1, 1, Vendor::Amd).unwrap();
        assert_eq!(sets.len(), 2);
        assert_eq!(get(&sets[0], "bf"), Some("1"));
        assert_eq!(get(&sets[0], "global_quality"), Some("74"));
        assert_eq!(get(&sets[1], "bf"), Some("0"));
        assert_eq!(get(&sets[1], "rc_mode"), Some("CQP"));
        assert_eq!(get(&sets[1], "g"), Some("120"));
        let hevc = vaapi_option_sets(&rdna4().recommended, Codec::Hevc, 1, Vendor::Amd).unwrap();
        assert_eq!(get(&hevc[0], "qp"), Some("24"));
        let none = vaapi_option_sets(&rdna4().recommended, Codec::Hevc, 0, Vendor::Amd).unwrap();
        assert_eq!(none.len(), 1);
    }

    #[test]
    fn vaapi_without_a_bit_rate_uses_constant_quality() {
        let mut p = rdna4();
        p.recommended.rate_control = "cbr".into();
        let sets = vaapi_option_sets(&p.recommended, Codec::Hevc, 0, Vendor::Amd).unwrap();
        assert_eq!(get(&sets[0], "rc_mode"), Some("CQP"));
        p.recommended.average_bitrate = Some(12_000);
        let sets = vaapi_option_sets(&p.recommended, Codec::Hevc, 0, Vendor::Amd).unwrap();
        assert_eq!(get(&sets[0], "rc_mode"), Some("CBR"));
        assert_eq!(get(&sets[0], "b"), Some("12000k"));
    }

    #[test]
    fn hevc_vaapi_gets_the_level_of_the_frame_rate() {
        let level = |w, h, fps| hevc_level(w, h, fps, 0);
        assert_eq!(level(1920, 1080, 30.0), Some(120));
        assert_eq!(level(1920, 1080, 60.0), Some(123));
        assert_eq!(level(1920, 1080, 120.0), Some(150));
        assert_eq!(level(1920, 1080, 240.0), Some(153));
        assert_eq!(level(2560, 1440, 60.0), Some(150));
        assert_eq!(level(3840, 2160, 60.0), Some(153));
        assert_eq!(level(16_384, 16_384, 60.0), None);
        // FFmpeg counts the bit rate too, so our level must not be lower.
        let o = vec![("b", "50000k".to_string())];
        let option = |encoder| level_option(encoder, &o, 1920, 1080, 60.0);
        assert_eq!(option("hevc_vaapi"), Some(("level", "156".into())));
        assert_eq!(option("hevc_nvenc"), None);
    }

    #[test]
    fn av1_gets_the_quality_on_its_own_scale() {
        let o = nvenc_options(&turing().recommended, Codec::Av1, 2).unwrap();
        // HEVC QP 22: I 18, P 22, B 29.
        assert_eq!(get(&o, "init_qpI"), Some("33"));
        assert_eq!(get(&o, "init_qpP"), Some("57"));
        assert_eq!(get(&o, "init_qpB"), Some("116"));
        assert_eq!(get(&o, "qp"), None);
        assert!(AV1_QINDEX.is_sorted() && AV1_QINDEX[0] > 0);
        let mut p = turing();
        p.recommended.cqp_value = Some(99);
        assert_eq!(constant_qp(&p.recommended, Codec::Av1), "255");
    }

    #[test]
    fn auto_never_picks_software_on_linux() {
        for p in [turing(), rdna4()] {
            let c = candidates_for_platform(&p, u32::MAX, BackendPreference::Auto, false).unwrap();
            assert!(c.iter().all(|c| c.backend != Backend::Software));
        }
    }

    #[test]
    fn windows_candidates_pick_nvenc_amf_qsv_with_software_fallback() {
        let nv = candidates_for_platform(&turing(), 2, BackendPreference::Auto, true).unwrap();
        let nv_names: Vec<_> = nv.iter().map(|c| c.encoder).collect();
        assert_eq!(nv_names, ["hevc_nvenc", "h264_nvenc", "libx264", "libx265"]);
        assert_eq!(nv[0].backend, Backend::Nvenc);
        assert_eq!(nv[2].backend, Backend::Software);

        let amd =
            candidates_for_platform(&rdna4(), u32::MAX, BackendPreference::Auto, true).unwrap();
        let amd_names: Vec<_> = amd.iter().map(|c| c.encoder).collect();
        assert_eq!(
            amd_names,
            ["av1_amf", "hevc_amf", "h264_amf", "libx264", "libx265"]
        );
        assert_eq!(amd[0].backend, Backend::Amf);
        assert_eq!(amd[3].backend, Backend::Software);

        let mut intel_p = rdna4();
        intel_p.architecture.vendor = Vendor::Intel;
        let intel =
            candidates_for_platform(&intel_p, u32::MAX, BackendPreference::Auto, true).unwrap();
        let intel_names: Vec<_> = intel.iter().map(|c| c.encoder).collect();
        assert_eq!(
            intel_names,
            ["av1_qsv", "hevc_qsv", "h264_qsv", "libx264", "libx265"]
        );
        assert_eq!(intel[0].backend, Backend::Qsv);
        assert_eq!(intel[3].backend, Backend::Software);
    }

    #[test]
    fn amf_cqp_vbr_and_cbr_mapping() {
        let sets = amf_option_sets(&rdna4().recommended, Codec::H264, 1).unwrap();
        assert_eq!(sets.len(), 2);
        assert_eq!(get(&sets[0], "quality"), Some("balanced"));
        assert_eq!(get(&sets[0], "rc"), Some("cqp"));
        assert_eq!(get(&sets[0], "qp_i"), Some("24"));
        assert_eq!(get(&sets[0], "qp_p"), Some("24"));
        assert_eq!(get(&sets[0], "qp_b"), Some("24"));
        assert_eq!(get(&sets[0], "bf"), Some("1"));
        assert_eq!(get(&sets[0], "g"), Some("120"));
        assert_eq!(get(&sets[1], "bf"), None);

        // HEVC / AV1 AMF do not set `qp_b`.
        let av1 = amf_option_sets(&rdna4().recommended, Codec::Av1, 0).unwrap();
        assert_eq!(get(&av1[0], "qp_i"), Some("74"));
        assert_eq!(get(&av1[0], "qp_p"), Some("74"));
        assert_eq!(get(&av1[0], "qp_b"), None);

        let mut vbr = rdna4();
        vbr.recommended.rate_control = "vbr".into();
        vbr.recommended.average_bitrate = Some(12_000);
        let vbr_sets = amf_option_sets(&vbr.recommended, Codec::Hevc, 0).unwrap();
        assert_eq!(get(&vbr_sets[0], "rc"), Some("vbr_peak"));
        assert_eq!(get(&vbr_sets[0], "b"), Some("12000k"));
        assert_eq!(get(&vbr_sets[0], "maxrate"), Some("18000k"));

        vbr.recommended.rate_control = "cbr".into();
        let cbr_sets = amf_option_sets(&vbr.recommended, Codec::Hevc, 0).unwrap();
        assert_eq!(get(&cbr_sets[0], "rc"), Some("cbr"));
        assert_eq!(get(&cbr_sets[0], "b"), Some("12000k"));
    }

    #[test]
    fn qsv_cqp_vbr_and_cbr_mapping() {
        let sets = qsv_option_sets(&rdna4().recommended, Codec::Hevc, 1).unwrap();
        assert_eq!(sets.len(), 2);
        assert_eq!(get(&sets[0], "preset"), Some("medium"));
        assert_eq!(get(&sets[0], "global_quality"), Some("24"));
        assert_eq!(get(&sets[0], "low_power"), Some("1"));
        assert_eq!(get(&sets[0], "bf"), Some("1"));
        assert_eq!(get(&sets[0], "g"), Some("120"));
        assert_eq!(get(&sets[1], "low_power"), None);
        assert_eq!(get(&sets[1], "bf"), Some("1"));

        let mut vbr = rdna4();
        vbr.recommended.rate_control = "vbr".into();
        vbr.recommended.average_bitrate = Some(10_000);
        let vbr_sets = qsv_option_sets(&vbr.recommended, Codec::Hevc, 2).unwrap();
        assert_eq!(get(&vbr_sets[0], "b"), Some("10000k"));
        assert_eq!(get(&vbr_sets[0], "global_quality"), None);

        vbr.recommended.rate_control = "cbr".into();
        let cbr_sets = qsv_option_sets(&vbr.recommended, Codec::Hevc, 2).unwrap();
        assert_eq!(get(&cbr_sets[0], "b"), Some("10000k"));
        assert_eq!(get(&cbr_sets[0], "maxrate"), Some("10000k"));
        assert_eq!(get(&cbr_sets[0], "bufsize"), Some("10000k"));
    }

    #[test]
    fn software_only_when_asked() {
        let c = candidates(&turing(), u32::MAX, BackendPreference::Software).unwrap();
        let names: Vec<_> = c.iter().map(|c| c.encoder).collect();
        assert_eq!(names, ["libx264", "libx265"]);
        let o = &c[0].option_sets[0];
        assert_eq!(get(o, "qp"), Some("22"));
        assert_eq!(get(o, "tune"), Some("zerolatency"));
        let threads: usize = get(o, "threads").unwrap().parse().unwrap();
        assert!((1..=4).contains(&threads), "{threads}");

        let mut rec = turing().recommended;
        rec.rate_control = "vbr".into();
        rec.target_quality = Some(20);
        rec.average_bitrate = Some(0);
        assert_eq!(get(&software_options(&rec, 0).unwrap(), "crf"), Some("20"));
        rec.average_bitrate = Some(8000);
        let o = software_options(&rec, 0).unwrap();
        assert_eq!((get(&o, "b"), get(&o, "crf")), (Some("8000k"), None));
    }

    #[test]
    fn unknown_rate_control_is_an_error() {
        let mut p = turing();
        p.recommended.rate_control = "magic".into();
        assert!(candidates(&p, 2, BackendPreference::Auto).is_err());
    }

    #[test]
    fn candidates_carry_profile_vendor() {
        let nv = candidates(&turing(), u32::MAX, BackendPreference::Auto).unwrap();
        assert!(nv.iter().all(|c| c.vendor == Vendor::Nvidia));

        let amd = candidates(&rdna4(), u32::MAX, BackendPreference::Auto).unwrap();
        assert!(amd.iter().all(|c| c.vendor == Vendor::Amd));

        let mut intel_p = rdna4();
        intel_p.architecture.vendor = Vendor::Intel;
        let intel = candidates(&intel_p, u32::MAX, BackendPreference::Auto).unwrap();
        assert!(intel.iter().all(|c| c.vendor == Vendor::Intel));
    }

    #[test]
    fn amd_and_intel_profiles_have_a_limit_and_fall_back() {
        let set = nyxov_core::ProfileSet::builtin();
        let of = |vendor, generation, windows| {
            let p = set.resolve(vendor, generation, None).unwrap();
            candidates_for_platform(p, u32::MAX, BackendPreference::Auto, windows).unwrap()
        };
        let rc = |o: &EncoderOptions| {
            let rc = get(o, "rc_mode").or(get(o, "rc")).map(str::to_string);
            (rc, get(o, "low_power").is_some())
        };
        for generation in ["gcn", "rdna1", "rdna2", "rdna3", "rdna4", "apu"] {
            for windows in [false, true] {
                let sets = &of(Vendor::Amd, generation, windows)[0].option_sets;
                let o = &sets[0];
                assert_eq!(get(o, "b"), Some("25000@1080p60"));
                assert_eq!(get(o, "maxrate"), Some("37500@1080p60"));
                assert_eq!(get(o, "qmin"), Some("22"));
                // Nothing that runs on the graphics cores.
                if windows {
                    assert_eq!(get(o, "preanalysis"), Some("0"));
                }
                let last = rc(sets.last().unwrap()).0.unwrap();
                assert!(last.eq_ignore_ascii_case("cqp"), "{last}");
            }
        }
        // Linux: the encoder that leaves the graphics cores alone goes first.
        for generation in ["igpu", "qsv"] {
            let sets = &of(Vendor::Intel, generation, false)[0].option_sets;
            let modes: Vec<_> = sets.iter().map(rc).collect();
            let cqp = Some("CQP".to_string());
            assert_eq!(modes, [(cqp.clone(), true), (cqp, false)]);
        }
        let sets = &of(Vendor::Intel, "qsv", true)[0].option_sets;
        assert_eq!(sets.len(), 4);
        assert_eq!(get(&sets[0], "qmin"), Some("22"));
        assert_eq!(get(&sets[1], "global_quality"), Some("24"));
        assert_eq!(get(&sets[2], "preset"), Some("veryfast"));
    }

    #[test]
    fn a_bit_rate_of_the_user_has_no_quality_floor() {
        let mut p = rdna4().recommended;
        p.rate_control = "vbr".into();
        p.average_bitrate = Some(12_000);
        for sets in [
            vaapi_option_sets(&p, Codec::Hevc, 0, Vendor::Intel).unwrap(),
            amf_option_sets(&p, Codec::Hevc, 0).unwrap(),
            qsv_option_sets(&p, Codec::Hevc, 0).unwrap(),
        ] {
            assert_eq!(get(&sets[0], "b"), Some("12000k"));
            assert_eq!(get(&sets[0], "qmin"), None);
        }
    }
}
