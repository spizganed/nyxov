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

pub(crate) mod encoders;
mod plan;
mod run;
mod temp;
mod video;

use encoders::*;
pub(crate) use encoders::{
    OpenedVideo, default_gop, open_single_pass, open_video, usable, with_rate,
};
pub use encoders::{Pass, Rate, video_options};
pub(crate) use plan::MAX_VIDEO_KBPS;
use plan::*;
pub use plan::{plan_bitrate, plan_bitrate_for, plan_resolution, video_kbps_after_audio};
use run::*;
pub(crate) use temp::TempDir;
use temp::*;
use video::*;
pub(crate) use video::{Crop, Out, Sink, VideoPipe, again, stream_fps};

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ff::format::Pixel;
use ff::software::scaling;
use ff::{Dictionary, Rational, Rescale, codec, decoder, encoder, format, frame, media};
use ffmpeg_next as ff;
use nyxov_core::GpuProfile;

use crate::audio::AudioCodec;
use crate::backend::{
    Backend, BackendPreference, Candidate, Codec, EncoderOptions, candidates, level_option,
};
use crate::edit::{GifSink, TrackEdit, TrimSegment};
use crate::effects::{VideoEffects, apply_censors_rgba, crop_rgba};
use crate::encoder::{ColorTags, export_parameters};
use crate::frame::{EncodedPacket, TIME_BASE_DEN, colours, set_colours};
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
    fn stats_get_their_final_names_even_when_held_for_a_moment() {
        let dir = TempDir::new().unwrap();
        for name in ["p.log.temp", "p.log.mbtree.temp"] {
            std::fs::write(dir.0.join(name), name).unwrap();
        }
        // A virus scanner that lets nobody rename the file.
        #[cfg(windows)]
        let scanner = {
            use std::os::windows::fs::OpenOptionsExt;
            let held = OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(dir.0.join("p.log.temp"))
                .unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                drop(held);
            })
        };
        dir.finish_stats();
        #[cfg(windows)]
        scanner.join().unwrap();
        for name in ["p.log", "p.log.mbtree"] {
            let text = std::fs::read_to_string(dir.0.join(name)).unwrap();
            assert_eq!(text, format!("{name}.temp"));
        }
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
