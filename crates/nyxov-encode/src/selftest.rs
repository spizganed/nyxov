//! The encoder test of `nyxov doctor --test`.
//!
//! For each codec it encodes a generated picture with the settings of the
//! profile, saves it like a clip, decodes the file on the CPU and compares
//! the result with the source. It finds mistakes on GPUs that we do not
//! own, such as a quality value on the wrong scale. It does not test the
//! capture and its import into the encoder.

use std::path::Path;
use std::time::{Duration, Instant};

use ff::format::Pixel;
use ff::software::scaling;
use ff::util::color::Space;
use ff::{frame, media};
use ffmpeg_next as ff;
use nyxov_core::GpuProfile;

use crate::backend::{Backend, BackendPreference, Candidate, Codec, candidates, hw_backend};
use crate::buffer::ReplayBuffer;
use crate::encoder::Encoder;
use crate::frame::{Colours, PixelFormat, Plane, VideoFrame, colours, set_colours};
use crate::hwdec::open_video_decoder;
use crate::mux::{Container, save};
use crate::shrink::{Crop, TempDir};
use crate::{EncodeError, open_local};

/// The most that a patch may differ from its source, per RGB channel
/// (0-255). A swapped BT.601 and BT.709 matrix gives about 17, a wrong
/// range about 14.
const COLOUR_TOLERANCE: u8 = 10;
/// A PSNR below this is a broken picture, not a low quality.
const MIN_PSNR: f64 = 25.0;
/// HEVC and AV1 with more than this times the bit rate of H.264 get a
/// warning.
const MAX_RATE_RATIO: f64 = 1.5;
/// So does a PSNR this far (dB) from the one of H.264.
const MAX_PSNR_GAP: f64 = 4.0;

/// The flat patches: name and RGB. Not fully saturated, because clipping
/// would hide a colour error.
const PATCHES: [(&str, [u8; 3]); 4] = [
    ("red", [210, 30, 30]),
    ("green", [30, 210, 30]),
    ("blue", [30, 30, 210]),
    ("grey", [128, 128, 128]),
];

/// The size and length of a test clip.
#[derive(Debug, Clone, Copy)]
struct Shape {
    width: u32,
    height: u32,
    fps: u32,
    frames: u32,
}

/// 3 s of 1080p60.
const SHAPE: Shape = Shape {
    width: 1920,
    height: 1080,
    fps: 60,
    frames: 180,
};

impl Shape {
    /// The frames that are compared with the source.
    fn samples(self) -> [u32; 3] {
        [self.frames / 6, self.frames / 2, self.frames * 5 / 6]
    }

    /// `(x, y, width, height)` of patch `i`, which ends at the last row.
    fn patch(self, i: usize) -> (usize, usize, usize, usize) {
        let (w, h) = (self.width as usize, self.height as usize);
        let (pw, ph) = (w / 10, h / 10);
        (w * (2 * i + 1) / 8 - pw / 2, h - ph, pw, ph)
    }
}

/// The generated picture: bands that move at different speeds, with fine
/// noise that moves along and a little noise that changes in each frame.
struct Pattern {
    shape: Shape,
    noise: Vec<u8>,
}

const NOISE_ROWS: usize = 1 << 16;
/// The fastest band moves this many pixels per frame.
const MAX_SPEED: usize = 8;

impl Pattern {
    fn new(shape: Shape) -> Self {
        let len = NOISE_ROWS + shape.width as usize + MAX_SPEED * shape.frames as usize;
        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let noise = (0..len)
            .map(|_| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng as u8
            })
            .collect();
        Self { shape, noise }
    }

    /// Write frame `i` into `out` as packed BGRA.
    fn frame(&self, i: u32, out: &mut Vec<u8>) {
        /// A triangle wave, 32 to 192.
        fn ramp(v: usize) -> u8 {
            32 + (v % 320).abs_diff(160) as u8
        }
        let (w, h, i) = (
            self.shape.width as usize,
            self.shape.height as usize,
            i as usize,
        );
        out.resize(w * h * 4, 0);
        for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
            let shift = i * 2 * (1 + (y * 8 / h) % 4);
            let moving = &self.noise[(y * 6151) % NOISE_ROWS + shift..][..w];
            let changing = &self.noise[(y * 4001 + i * 30011) % NOISE_ROWS..][..w];
            let noise = moving.iter().zip(changing);
            for (x, (px, (m, c))) in row.as_chunks_mut::<4>().0.iter_mut().zip(noise).enumerate() {
                let u = x + shift;
                let n = (m & 31) + (c & 3);
                px.copy_from_slice(&[
                    ramp(u) + n,
                    ramp(u / 2 + y) + n,
                    ramp(u / 3 + y * 2) + n,
                    255,
                ]);
            }
        }
        for (p, (_, [r, g, b])) in PATCHES.iter().enumerate() {
            let (x, y, pw, ph) = self.shape.patch(p);
            for row in out.chunks_exact_mut(w * 4).skip(y).take(ph) {
                for px in row[x * 4..(x + pw) * 4].as_chunks_mut::<4>().0 {
                    px.copy_from_slice(&[*b, *g, *r, 255]);
                }
            }
        }
    }
}

/// The luma of a BGRA pixel in the colours of the decoded frame.
fn luma(px: &[u8], (space, full): Colours) -> f64 {
    let (kr, kb) = match space {
        Space::BT470BG | Space::SMPTE170M => (0.299, 0.114),
        _ => (0.2126, 0.0722),
    };
    let (b, g, r) = (f64::from(px[0]), f64::from(px[1]), f64::from(px[2]));
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    if full { y } else { 16.0 + y * 219.0 / 255.0 }
}

/// PSNR in dB of 8-bit samples from the mean squared error.
fn psnr(mse: f64) -> f64 {
    (10.0 * (255.0 * 255.0 / mse.max(1e-6)).log10()).min(99.0)
}

/// What one file shows.
#[derive(Debug, Clone, Default)]
struct Stats {
    mbps: f64,
    psnr: f64,
    /// The largest colour error of a patch.
    colour_error: u8,
    /// Frames that come after a later frame in the file.
    b_frames: u32,
    level: i32,
    tag: String,
}

/// What one codec gave.
struct Measure {
    codec: Codec,
    encoder: &'static str,
    options: String,
    ms_per_frame: f64,
    stats: Stats,
    /// The failed checks.
    failed: Vec<String>,
}

fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "H.264",
        Codec::Hevc => "HEVC",
        Codec::Av1 => "AV1",
    }
}

/// The level as people write it: `4.2`.
fn level_name(codec: Codec, level: i32) -> String {
    match codec {
        _ if level < 0 => "unknown".into(),
        Codec::H264 => format!("{}.{}", level / 10, level % 10),
        Codec::Hevc => format!("{}.{}", level / 30, level % 30 / 3),
        Codec::Av1 => format!("{}.{}", 2 + level / 4, level % 4),
    }
}

/// The name of the video track that the MP4 must have (see
/// `mux::stream_parameters`).
fn expected_tag(backend: Backend, codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "avc1",
        Codec::Hevc if backend == Backend::Vaapi => "hev1",
        Codec::Hevc => "hvc1",
        Codec::Av1 => "av01",
    }
}

impl Measure {
    fn line(&self) -> String {
        let s = &self.stats;
        let mark = if self.failed.is_empty() {
            "ok"
        } else {
            "FAILED"
        };
        // An AV1 packet hides its B-frames.
        let b_frames = match self.codec {
            Codec::Av1 => "not visible".into(),
            _ => s.b_frames.to_string(),
        };
        let mut line = format!(
            "[{mark}] {} ({}): {:.1} Mbit/s, PSNR {:.1} dB, colour error {}, B-frames {b_frames}, \
             level {}, tag {}, {:.1} ms per frame [{}]",
            codec_name(self.codec),
            self.encoder,
            s.mbps,
            s.psnr,
            s.colour_error,
            level_name(self.codec, s.level),
            s.tag,
            self.ms_per_frame,
            self.options,
        );
        for f in &self.failed {
            line += &format!("\n         failed: {f}");
        }
        line
    }
}

/// The warnings for codecs that are far from H.264.
fn compare(all: &[Measure]) -> Vec<String> {
    let Some(base) = all.iter().find(|m| m.codec == Codec::H264) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for m in all.iter().filter(|m| m.codec != Codec::H264) {
        let name = codec_name(m.codec);
        let ratio = m.stats.mbps / base.stats.mbps.max(0.001);
        if ratio > MAX_RATE_RATIO {
            out.push(format!(
                "[warning] {name} has {ratio:.1} times the bit rate of H.264 (limit {MAX_RATE_RATIO})"
            ));
        }
        let gap = m.stats.psnr - base.stats.psnr;
        if gap.abs() > MAX_PSNR_GAP {
            out.push(format!(
                "[warning] the PSNR of {name} is {gap:+.1} dB from H.264 (limit {MAX_PSNR_GAP})"
            ));
        }
    }
    out
}

/// Compare one decoded frame with its source. Returns the mean squared
/// error of the luma and the mean RGB of each patch.
fn compare_frame(
    f: &frame::Video,
    shape: Shape,
    source: &[u8],
) -> Result<(f64, [[u8; 3]; 4]), String> {
    if !matches!(f.format(), Pixel::YUV420P | Pixel::YUVJ420P | Pixel::NV12) {
        return Err(format!("the pixel format is {:?}", f.format()));
    }
    let (w, h) = (shape.width as usize, shape.height as usize);
    let tags = colours(f);
    let mut sum = 0.0;
    let decoded = f.data(0).chunks(f.stride(0));
    for (row, src) in decoded.zip(source.chunks_exact(w * 4)) {
        for (&y, px) in row.iter().zip(src.as_chunks::<4>().0) {
            sum += (f64::from(y) - luma(px, tags)).powi(2);
        }
    }

    let (fw, fh) = (f.width(), f.height());
    let mut rgb = frame::Video::empty();
    scaling::Context::get(
        f.format(),
        fw,
        fh,
        Pixel::RGB24,
        fw,
        fh,
        scaling::Flags::BILINEAR,
    )
    .and_then(|mut ctx| {
        set_colours(&mut ctx, tags);
        ctx.run(f, &mut rgb)
    })
    .map_err(|e| format!("conversion to RGB: {e}"))?;
    let (data, stride) = (rgb.data(0), rgb.stride(0));
    let patches = std::array::from_fn(|i| {
        let (x, y, pw, ph) = shape.patch(i);
        // Away from the noise around the patch, but close to the last row.
        let (cols, rows) = (x + pw / 5..x + pw - pw / 5, y + ph / 3..h - 4);
        let n = (cols.len() * rows.len()) as u64;
        let mut total = [0u64; 3];
        for row in rows {
            for px in data[row * stride..][cols.start * 3..cols.end * 3]
                .as_chunks::<3>()
                .0
            {
                for (t, &v) in total.iter_mut().zip(px) {
                    *t += u64::from(v);
                }
            }
        }
        total.map(|t| ((t + n / 2) / n) as u8)
    });
    Ok((sum / (w * h) as f64, patches))
}

/// Decode `path` on the CPU and check it against `want`. Returns the
/// failed checks with the numbers. `Err`: the file cannot be read further.
fn inspect(
    path: &Path,
    codec: Codec,
    want: Shape,
    tag: Option<&str>,
    pattern: &Pattern,
) -> Result<(Stats, Vec<String>), String> {
    let mut failed = Vec::new();
    let mut stats = Stats::default();
    let mut ictx = open_local(path).map_err(|e| format!("the file does not open: {e}"))?;
    let video = ictx
        .streams()
        .best(media::Type::Video)
        .ok_or("the file has no video")?;
    let (index, par) = (video.index(), video.parameters());
    let want_id = match codec {
        Codec::H264 => ff::codec::Id::H264,
        Codec::Hevc => ff::codec::Id::HEVC,
        Codec::Av1 => ff::codec::Id::AV1,
    };
    if par.id() != want_id {
        failed.push(format!("the codec is {:?}", par.id()));
    }
    let crop = Crop::from_parameters(&par);
    // SAFETY: `par` holds valid `AVCodecParameters`.
    let (coded, file_tag) = unsafe {
        let p = par.as_ptr();
        stats.level = (*p).level;
        (((*p).width as u32, (*p).height as u32), (*p).codec_tag)
    };
    stats.tag = String::from_utf8_lossy(&file_tag.to_le_bytes()).into_owned();
    if let Some(tag) = tag.filter(|t| *t != stats.tag) {
        failed.push(format!("the tag is {:?}, not {tag}", stats.tag));
    }
    let (mut dec, _) =
        open_video_decoder(&video, &[], None).map_err(|e| format!("no decoder: {e}"))?;

    let (mut frames, mut bytes, mut packets) = (0u32, 0usize, 0u32);
    let mut newest_pts = i64::MIN;
    let mut size = None;
    let mut mse = Vec::new();
    let mut source = Vec::new();
    let mut picture = frame::Video::empty();
    let mut drain = |dec: &mut ff::decoder::Video| -> Result<(), String> {
        loop {
            match dec.receive_frame(&mut picture) {
                Ok(()) => {}
                Err(ff::Error::Eof) => return Ok(()),
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => {
                    return Ok(());
                }
                Err(e) => return Err(format!("decode error at frame {frames}: {e}")),
            }
            if picture.is_corrupt() || picture.has_decode_errors() {
                return Err(format!("frame {frames} is damaged"));
            }
            // A decoder that does not know the crop of the file gives the
            // coded size.
            let (w, h) = (picture.width(), picture.height());
            let shown = if (w, h) == coded {
                crop.apply_to(w, h).unwrap_or_default()
            } else {
                (w, h)
            };
            if shown != (want.width, want.height) {
                size = Some(shown);
            } else if want.samples().contains(&frames) {
                pattern.frame(frames, &mut source);
                let (e, patches) = compare_frame(&picture, want, &source)?;
                mse.push(e);
                for ((name, rgb), got) in PATCHES.iter().zip(patches) {
                    let error = (0..3).map(|c| rgb[c].abs_diff(got[c])).max().unwrap_or(0);
                    stats.colour_error = stats.colour_error.max(error);
                    if error > COLOUR_TOLERANCE {
                        failed.push(format!(
                            "frame {frames}: {name} is {got:?}, not {rgb:?} (limit {COLOUR_TOLERANCE})"
                        ));
                    }
                }
            }
            frames += 1;
        }
    };
    let mut first_is_key = None;
    for (stream, packet) in ictx.packets() {
        if stream.index() != index {
            continue;
        }
        first_is_key.get_or_insert(packet.is_key());
        bytes += packet.size();
        let pts = packet.pts().unwrap_or(newest_pts);
        stats.b_frames += u32::from(pts < newest_pts);
        newest_pts = newest_pts.max(pts);
        dec.send_packet(&packet)
            .map_err(|e| format!("decode error at packet {packets}: {e}"))?;
        packets += 1;
        drain(&mut dec)?;
    }
    dec.send_eof().map_err(|e| format!("decode error: {e}"))?;
    drain(&mut dec)?;

    if first_is_key != Some(true) {
        failed.push("the first packet is not a keyframe".into());
    }
    if let Some((w, h)) = size {
        failed.push(format!(
            "the picture is {w}x{h}, not {}x{}",
            want.width, want.height
        ));
    }
    if frames != want.frames {
        failed.push(format!("{frames} frames, not {}", want.frames));
    }
    let seconds = f64::from(want.frames) / f64::from(want.fps);
    stats.mbps = bytes as f64 * 8.0 / seconds / 1e6;
    if !mse.is_empty() {
        stats.psnr = psnr(mse.iter().sum::<f64>() / mse.len() as f64);
        if stats.psnr < MIN_PSNR {
            failed.push(format!(
                "the picture is broken: PSNR {:.1} dB (limit {MIN_PSNR})",
                stats.psnr
            ));
        }
    }
    Ok((stats, failed))
}

/// Encode the pattern with the open encoder, save it as MP4 and MKV and
/// check both files against `want`.
fn measure(mut enc: Encoder, pattern: &Pattern, want: Shape) -> Measure {
    let Candidate {
        encoder,
        backend,
        codec,
        ..
    } = *enc.candidate();
    let options: Vec<String> = enc
        .options()
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let mut m = Measure {
        codec,
        encoder,
        options: options.join(" "),
        ms_per_frame: 0.0,
        stats: Stats::default(),
        failed: Vec::new(),
    };
    let buffer = ReplayBuffer::new(60, 0);
    match encode(&mut enc, pattern, &buffer) {
        Ok(busy) => {
            m.ms_per_frame = busy.as_secs_f64() * 1e3 / f64::from(pattern.shape.frames);
        }
        Err(e) => {
            m.failed.push(format!("encode: {e}"));
            return m;
        }
    }
    let streams = [enc.stream_params().clone()];
    drop(enc);
    let dir = match TempDir::new() {
        Ok(d) => d,
        Err(e) => {
            m.failed.push(e.to_string());
            return m;
        }
    };
    for (name, container, tag) in [
        ("MKV", Container::Mkv, None),
        ("MP4", Container::Mp4, Some(expected_tag(backend, codec))),
    ] {
        let path = dir.0.join(name);
        let result = save(&buffer.snapshot(), &streams, &path, container)
            .map_err(|e| format!("save: {e}"))
            .and_then(|()| inspect(&path, codec, want, tag, pattern));
        let failed = match result {
            Ok((stats, failed)) => {
                m.stats = stats;
                failed
            }
            Err(e) => vec![e],
        };
        m.failed
            .extend(failed.iter().map(|f| format!("{name}: {f}")));
    }
    m
}

/// Encode all frames of `pattern` into `buffer`. Returns the time that the
/// encoder took.
fn encode(
    enc: &mut Encoder,
    pattern: &Pattern,
    buffer: &ReplayBuffer,
) -> Result<Duration, EncodeError> {
    let shape = pattern.shape;
    let mut busy = Duration::ZERO;
    let mut pixels = Vec::new();
    for i in 0..shape.frames {
        pattern.frame(i, &mut pixels);
        let frame = VideoFrame {
            width: shape.width,
            height: shape.height,
            format: PixelFormat::Bgra,
            pts_ns: i64::from(i) * 1_000_000_000 / i64::from(shape.fps),
            planes: vec![Plane {
                data: &pixels,
                stride: shape.width as usize * 4,
            }],
        };
        let start = Instant::now();
        let packets = enc.encode(&frame)?;
        busy += start.elapsed();
        packets.into_iter().for_each(|p| buffer.push(p));
    }
    let start = Instant::now();
    let packets = enc.finish()?;
    busy += start.elapsed();
    packets.into_iter().for_each(|p| buffer.push(p));
    Ok(busy)
}

fn open(candidates: &[Candidate], shape: Shape) -> Result<Encoder, EncodeError> {
    let (w, h) = (shape.width, shape.height);
    Encoder::open_scaled(candidates, PixelFormat::Bgra, w, h, w, h, shape.fps)
}

/// The candidates of the recorder for `codec`, on the GPU only.
fn gpu_candidates(profile: &GpuProfile, codec: Codec) -> Result<Vec<Candidate>, EncodeError> {
    let mut profile = profile.clone();
    profile.recommended.codec = match codec {
        Codec::H264 => "h264",
        Codec::Hevc => "hevc",
        Codec::Av1 => "av1",
    }
    .into();
    let backend = hw_backend(profile.architecture.vendor);
    let mut list = candidates(&profile, u32::MAX, BackendPreference::Auto)?;
    list.retain(|c| c.backend == backend && c.codec == codec);
    Ok(list)
}

/// The cause of an open error, without the options.
fn short_reason(e: &EncodeError) -> String {
    let text = e.to_string();
    text.rsplit(": ").next().unwrap_or_default().to_string()
}

/// The line for a codec that does not open. `others`: another codec opened,
/// so the driver works.
fn unavailable(name: &str, reason: &str, others: bool) -> String {
    // What NVENC and the other drivers give for a codec that they lack.
    let lacks = [
        ff::Error::External,
        ff::Error::from(ff::ffi::AVERROR(ff::ffi::ENOSYS)),
    ];
    if others && lacks.iter().any(|e| e.to_string() == reason) {
        format!("[--] {name}: this GPU or its driver cannot encode {name}. This is not an error.")
    } else {
        format!("[--] {name}: not available ({reason})")
    }
}

/// Test H.264, HEVC and AV1 on the GPU of `profile` (see
/// [`crate::gpu::set_render_gpu`]) and give each line of the result to
/// `out` as soon as it is known: a driver that crashes then loses only the
/// line of its codec. Returns `false` when a check failed or no codec works.
pub fn run(profile: &GpuProfile, out: &mut dyn FnMut(&str)) -> bool {
    let vendor = profile.architecture.vendor;
    out(&format!(
        "Test clip: {}x{}, {} FPS, {} frames, settings of the profile {}",
        SHAPE.width, SHAPE.height, SHAPE.fps, SHAPE.frames, profile.architecture.generation
    ));
    out("This tests the encoder and the saved file, not the capture.");
    let pattern = Pattern::new(SHAPE);
    let mut ok = true;
    let mut all = Vec::new();
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let name = codec_name(codec);
        match gpu_candidates(profile, codec).and_then(|c| open(&c, SHAPE)) {
            Ok(enc) => {
                let m = measure(enc, &pattern, SHAPE);
                out(&m.line());
                ok &= m.failed.is_empty();
                all.push(m);
            }
            // The GPU has the codec, so the settings are the problem.
            Err(e) if crate::probe::opens(vendor, hw_backend(vendor), codec, 0) => {
                out(&format!(
                    "[FAILED] {name}: does not open with our settings: {e}"
                ));
                ok = false;
            }
            Err(e) => out(&unavailable(name, &short_reason(&e), !all.is_empty())),
        }
    }
    // A failed codec has no numbers to compare.
    all.retain(|m| m.failed.is_empty());
    compare(&all).iter().for_each(|w| out(w));
    if ok && all.is_empty() {
        out("[FAILED] no video encoder of the GPU opens");
        ok = false;
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Shape = Shape {
        width: 640,
        height: 360,
        fps: 60,
        frames: 30,
    };

    fn software() -> Encoder {
        let profile = GpuProfile::from_toml(
            r#"
            [architecture]
            vendor = "nvidia"
            generation = "dev"
            [recommended]
            codec = "h264"
            rate_control = "cqp"
            cqp_value = 20
            b_frames = 2
            keyframe_interval_sec = 1
            max_resolution = "1080p"
            fps = 60
            buffer_seconds = 30
            buffer_storage = "ram"
            "#,
        )
        .unwrap();
        let mut list = candidates(&profile, u32::MAX, BackendPreference::Software).unwrap();
        list.retain(|c| c.codec == Codec::H264);
        open(&list, SMALL).unwrap()
    }

    fn made_up(codec: Codec, mbps: f64, psnr: f64) -> Measure {
        Measure {
            codec,
            encoder: "test",
            options: "qp=20 bf=2".into(),
            ms_per_frame: 2.04,
            stats: Stats {
                mbps,
                psnr,
                colour_error: 3,
                b_frames: 118,
                level: 123,
                tag: "hvc1".into(),
            },
            failed: Vec::new(),
        }
    }

    #[test]
    fn a_software_clip_passes_all_checks() {
        let m = measure(software(), &Pattern::new(SMALL), SMALL);
        println!("{}", m.line());
        assert_eq!(m.failed, Vec::<String>::new());
        assert!(m.stats.psnr > 30.0 && m.stats.mbps > 0.5, "{}", m.line());
        assert!(m.stats.b_frames > 0);
        assert_eq!(m.stats.tag, "avc1");
        assert!(m.line().starts_with("[ok] H.264 (libx264): "));
    }

    #[test]
    fn a_codec_that_the_gpu_lacks_gets_a_plain_text() {
        let external = ff::Error::External.to_string();
        let plain = "[--] AV1: this GPU or its driver cannot encode AV1. This is not an error.";
        assert_eq!(unavailable("AV1", &external, true), plain);
        // Nothing opened before: the driver can be the problem.
        let text = unavailable("H.264", &external, false);
        assert_eq!(text, format!("[--] H.264: not available ({external})"));
        assert!(unavailable("AV1", "Encoder not found", true).contains("not found"));
    }

    #[test]
    fn a_wrong_size_and_length_fail() {
        let want = Shape {
            height: 352,
            frames: 31,
            ..SMALL
        };
        let m = measure(software(), &Pattern::new(SMALL), want);
        for name in ["MKV", "MP4"] {
            for f in [
                format!("{name}: the picture is 640x360, not 640x352"),
                format!("{name}: 30 frames, not 31"),
            ] {
                assert!(m.failed.contains(&f), "{:?}", m.failed);
            }
        }
        assert!(m.line().starts_with("[FAILED]"));
    }

    #[test]
    fn another_picture_codec_and_tag_fail() {
        let pattern = Pattern::new(SMALL);
        let mut enc = software();
        let buffer = ReplayBuffer::new(60, 0);
        encode(&mut enc, &pattern, &buffer).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        let streams = [enc.stream_params().clone()];
        save(&buffer.snapshot(), &streams, &path, Container::Mp4).unwrap();
        // The source has no noise: the decoded picture then differs, but not
        // the patches.
        let mut other = Pattern::new(SMALL);
        other.noise.fill(255);
        let (stats, failed) = inspect(&path, Codec::Hevc, SMALL, Some("hvc1"), &other).unwrap();
        assert!(stats.colour_error <= COLOUR_TOLERANCE);
        let text = failed.join("\n");
        for part in ["the codec is H264", "not hvc1", "the picture is broken"] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn the_pattern_moves_and_has_flat_patches() {
        let p = Pattern::new(SMALL);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        p.frame(0, &mut a);
        p.frame(SMALL.frames - 1, &mut b);
        assert_eq!(a.len(), 640 * 360 * 4);
        assert_ne!(a[..640 * 4], b[..640 * 4]);
        for (i, (_, [r, g, blue])) in PATCHES.iter().enumerate() {
            let (x, _, w, _) = SMALL.patch(i);
            let last_row = &b[359 * 640 * 4..];
            for px in [x, x + w - 1] {
                assert_eq!(last_row[px * 4..][..4], [*blue, *g, *r, 255]);
            }
        }
    }

    #[test]
    fn luma_and_psnr_have_known_values() {
        let white = [255, 255, 255, 255];
        let red = [0, 0, 255, 255];
        assert!((luma(&white, (Space::BT709, false)) - 235.0).abs() < 0.01);
        assert!((luma(&white, (Space::BT709, true)) - 255.0).abs() < 0.01);
        assert!((luma(&red, (Space::BT470BG, false)) - 81.5).abs() < 0.1);
        assert!((luma(&red, (Space::BT709, false)) - 62.6).abs() < 0.1);
        assert!((psnr(1.0) - 48.13).abs() < 0.01);
        assert_eq!(psnr(0.0), 99.0);
    }

    #[test]
    fn a_codec_far_from_h264_gets_a_warning() {
        let h264 = || made_up(Codec::H264, 40.0, 40.0);
        let good = [
            h264(),
            made_up(Codec::Hevc, 38.0, 41.0),
            made_up(Codec::Av1, 59.0, 37.0),
        ];
        assert!(compare(&good).is_empty());
        // AV1 with a quality of 20 on the scale 0-255.
        let bad = [h264(), made_up(Codec::Av1, 96.0, 46.5)];
        assert_eq!(
            compare(&bad),
            [
                "[warning] AV1 has 2.4 times the bit rate of H.264 (limit 1.5)",
                "[warning] the PSNR of AV1 is +6.5 dB from H.264 (limit 4)",
            ]
        );
        assert!(compare(&bad[1..]).is_empty(), "nothing to compare with");
    }

    #[test]
    fn the_line_has_all_numbers_and_the_failed_checks() {
        let mut m = made_up(Codec::Hevc, 38.04, 41.0);
        let numbers = "HEVC (test): 38.0 Mbit/s, PSNR 41.0 dB, colour error 3, B-frames 118, \
                       level 4.1, tag hvc1, 2.0 ms per frame [qp=20 bf=2]";
        assert_eq!(m.line(), format!("[ok] {numbers}"));
        m.failed.push("MP4: 179 frames, not 180".into());
        assert_eq!(
            m.line(),
            format!("[FAILED] {numbers}\n         failed: MP4: 179 frames, not 180")
        );
        assert_eq!(level_name(Codec::H264, 42), "4.2");
        assert_eq!(level_name(Codec::Av1, 9), "4.1");
        assert_eq!(level_name(Codec::Av1, -99), "unknown");
    }

    #[test]
    fn each_codec_has_only_its_gpu_candidate() {
        let set = nyxov_core::ProfileSet::builtin();
        for p in set.profiles() {
            for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
                let c = gpu_candidates(p, codec).unwrap();
                assert_eq!(c.len(), 1, "{:?}", p.architecture);
                assert_eq!(c[0].codec, codec);
                assert_ne!(c[0].backend, Backend::Software);
            }
        }
    }
}
