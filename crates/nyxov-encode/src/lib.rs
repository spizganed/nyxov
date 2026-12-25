//! Nyxov encode: encoder backends, the replay ring buffer and the
//! stream-copy remuxer. It uses the system FFmpeg libraries through
//! `ffmpeg-next`.

pub mod audio;
mod av1;
pub mod backend;
pub mod buffer;
pub mod edit;
pub mod effects;
pub mod encoder;
pub mod filecheck;
pub mod frame;
pub mod gpu;
pub mod hwdec;
mod mix;
pub mod mux;
pub mod probe;
pub mod selftest;
pub mod shrink;

use std::fmt;
use std::sync::OnceLock;

pub use audio::{
    AUDIO_CHANNELS, AUDIO_FRAME, AUDIO_RATE, AudioCodec, AudioEncoder, DEFAULT_AUDIO_BITRATE,
};
pub use backend::{Backend, BackendPreference, Candidate, Codec, candidates};
pub use buffer::{ReplayBuffer, Snapshot, StoredPacket};
pub use edit::{
    ExportError, ExportOptions, GifOptions, TrackEdit, TrimSegment, VideoPlan, export, export_gif,
    export_replace, video_plan,
};
pub use effects::{
    CensorRegion, CensorStyle, CropRect, DEFAULT_TAPE_RGB, MAX_SPEED, MIN_SPEED, VideoEffects,
    apply_censors_rgba, blurred_small, crop_rgba,
};
pub use encoder::{Encoder, apply_nvenc_overrides};
pub use frame::{
    Colours, EncodedPacket, PixelFormat, Plane, TIME_BASE_DEN, VideoFrame, colours, set_colours,
};
pub use gpu::{GpuFrame, ImportError, Importer};
pub use mix::{ALL_TITLE, derived_all};
pub use mux::{
    Container, RemuxOptions, StreamWriter, merge, mute_tracks, remux, save, save_mkv, save_tagged,
    stream_title, trim,
};
#[cfg(target_os = "windows")]
pub use nyxov_core::files::retry_in_use;
pub use probe::{forget_cached, probe, probe_cached, select_gpu, select_gpu_patiently};

/// Open a media file for reading. Only the `file` protocol is allowed, so a
/// crafted playlist or container cannot make FFmpeg read other files over
/// the network or through other protocols.
pub fn open_local<P: AsRef<std::path::Path> + ?Sized>(
    path: &P,
) -> Result<ffmpeg_next::format::context::Input, ffmpeg_next::Error> {
    let mut options = ffmpeg_next::Dictionary::new();
    options.set("protocol_whitelist", "file");
    ffmpeg_next::format::input_with_dictionary(path, options)
}

/// The `game` tag ("" without one) of a clip that the daemon saved from the
/// replay buffer. `None` for every other file: only a saved clip has the
/// `nyxov_version` tag, a full recording and an edited or shrunk file do not.
pub fn saved_clip_game(path: &std::path::Path) -> Option<String> {
    init().ok()?;
    let ictx = open_local(path).ok()?;
    let tags = ictx.metadata();
    tags.get("nyxov_version")?;
    Some(tags.get("game").unwrap_or_default().trim().to_string())
}

/// The libavcodec version Nyxov runs with: `major.minor.micro`.
pub fn avcodec_version() -> String {
    let v = ffmpeg_next::codec::version();
    format!("{}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff)
}
pub use shrink::{
    AAC_AUDIO_KBPS, BitratePlan, FALLBACK_AAC_KBPS, ShrinkError, ShrinkOptions, ShrinkReport,
    ShrinkTarget, has_encoder, plan_bitrate, plan_bitrate_for, shrink,
};

/// Codec parameters and time base of one stream, for the muxer.
#[derive(Clone)]
pub struct StreamParams {
    pub parameters: ffmpeg_next::codec::Parameters,
    /// Time base of the packets of this stream.
    pub time_base: ffmpeg_next::Rational,
    /// Track name in the container (for example "Game"). Audio tracks
    /// also get the language `und`.
    pub title: Option<String>,
    /// Name of the encoder that made the stream (for example
    /// `hevc_nvenc`). A clip save records it in the file.
    pub encoder: Option<String>,
}

impl StreamParams {
    /// Mark the right `right` columns and the bottom `bottom` rows of the
    /// coded picture as padding.
    ///
    /// The coded size grows by these amounts. A frame-cropping side data
    /// entry tells the muxer to write the crop (Matroska `PixelCrop*`,
    /// MP4 `clap`). Players then show the original size. An unset sample
    /// aspect ratio becomes 1:1, so the cropped picture is not stretched.
    pub fn set_crop(&mut self, right: u32, bottom: u32) -> Result<(), EncodeError> {
        use ffmpeg_next::ffi;
        if right == 0 && bottom == 0 {
            return Ok(());
        }
        // Side data layout: top, bottom, left, right as u32 LE.
        let mut data = [0u8; 16];
        data[4..8].copy_from_slice(&bottom.to_le_bytes());
        data[12..16].copy_from_slice(&right.to_le_bytes());
        // SAFETY: `as_mut_ptr` gives the valid `AVCodecParameters` that this
        // value owns. `av_packet_side_data_new` allocates 16 bytes in its
        // side data list, and we fill exactly 16.
        unsafe {
            let par = self.parameters.as_mut_ptr();
            let sd = ffi::av_packet_side_data_new(
                &mut (*par).coded_side_data,
                &mut (*par).nb_coded_side_data,
                ffi::AVPacketSideDataType::AV_PKT_DATA_FRAME_CROPPING,
                data.len(),
                0,
            );
            if sd.is_null() {
                return Err(ffmpeg_next::Error::from(ffi::AVERROR(ffi::ENOMEM)).into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), (*sd).data, data.len());
            (*par).width += right as i32;
            (*par).height += bottom as i32;
            let sar = (*par).sample_aspect_ratio;
            if sar.num <= 0 || sar.den <= 0 {
                (*par).sample_aspect_ratio = ffi::AVRational { num: 1, den: 1 };
            }
        }
        Ok(())
    }
}

impl fmt::Debug for StreamParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamParams")
            .field("codec", &self.parameters.id())
            .field("time_base", &self.time_base)
            .field("title", &self.title)
            .finish()
    }
}

/// Encode error.
#[derive(Debug)]
pub enum EncodeError {
    Ffmpeg(ffmpeg_next::Error),
    /// Writing the output failed (GIF export).
    Io(std::io::Error),
    /// No candidate opened. One line for each attempt.
    NoEncoder(Vec<String>),
    /// Every candidate failed with a permanent missing/unsupported error.
    EncoderUnsupported(Vec<String>),
    Profile(String),
    BadFrame(String),
    /// The encoder refuses 10-bit pictures. The importer makes 8-bit frames
    /// from now on.
    TenBit(String),
    /// A hardware frame or context step failed.
    Hw(String),
    UnknownStream(usize),
    BadRange(i64, i64),
    /// Nothing to write.
    Empty,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ffmpeg(e) => write!(f, "ffmpeg: {e}"),
            Self::Io(e) => e.fmt(f),
            Self::NoEncoder(a) | Self::EncoderUnsupported(a) => {
                write!(f, "no encoder opened: {}", a.join("; "))
            }
            Self::Profile(m) => write!(f, "bad profile: {m}"),
            Self::BadFrame(m) => write!(f, "bad frame: {m}"),
            Self::TenBit(m) => write!(f, "10-bit input: {m}"),
            Self::Hw(m) => write!(f, "hardware frames: {m}"),
            Self::UnknownStream(i) => write!(f, "packet for unknown stream {i}"),
            Self::BadRange(a, b) => write!(f, "bad range {a}..{b} ns"),
            Self::Empty => write!(f, "nothing to write"),
        }
    }
}

impl std::error::Error for EncodeError {}

impl From<ffmpeg_next::Error> for EncodeError {
    fn from(e: ffmpeg_next::Error) -> Self {
        Self::Ffmpeg(e)
    }
}

/// Initialize FFmpeg once.
fn init() -> Result<(), EncodeError> {
    static INIT: OnceLock<Result<(), ffmpeg_next::Error>> = OnceLock::new();
    (*INIT.get_or_init(|| {
        let r = ffmpeg_next::init();
        // SAFETY: `ffmpeg_log` matches the callback signature and is thread-safe.
        unsafe { ffmpeg_next::sys::av_log_set_callback(Some(ffmpeg_log)) };
        r
    }))
    .map_err(EncodeError::from)
}

#[cfg(all(target_arch = "x86_64", unix))]
type FfmpegVaList = *mut ffmpeg_next::sys::__va_list_tag;
#[cfg(not(all(target_arch = "x86_64", unix)))]
type FfmpegVaList = ffmpeg_next::sys::va_list;

/// Forwards FFmpeg warnings and errors to the `log` crate (target `ffmpeg`),
/// so encoder details such as NVENC session errors reach the daemon log.
/// FFmpeg does not filter by level before calling us, so check it here.
unsafe extern "C" fn ffmpeg_log(
    avcl: *mut libc::c_void,
    level: libc::c_int,
    fmt: *const libc::c_char,
    vl: FfmpegVaList,
) {
    use ffmpeg_next::sys;
    use std::sync::Mutex;
    static LAST: Mutex<String> = Mutex::new(String::new());
    let level = level & 0xff;
    if level > sys::AV_LOG_WARNING as libc::c_int
        // SAFETY: plain atomic read.
        || level > unsafe { sys::av_log_get_level() }
    {
        return;
    }
    let mut buf = [0 as libc::c_char; 1024];
    let mut prefix: libc::c_int = 1;
    // SAFETY: `buf` is writable for its length; FFmpeg passes a valid fmt/va_list.
    let n = unsafe {
        sys::av_log_format_line2(
            avcl,
            level,
            fmt,
            vl,
            buf.as_mut_ptr(),
            buf.len() as _,
            &mut prefix,
        )
    };
    if n <= 0 {
        return;
    }
    // SAFETY: av_log_format_line2 always NUL-terminates within `line_size`.
    let line = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
    let line = line.trim_end_matches(['\n', '\r']);
    if line.is_empty() {
        return;
    }
    // Drop immediate repeats (per-frame warnings). `try_lock` avoids any
    // re-entrant deadlock if logging itself triggers FFmpeg on the same thread.
    if let Ok(mut last) = LAST.try_lock() {
        if *last == line {
            return;
        }
        line.clone_into(&mut last);
    }
    if level <= sys::AV_LOG_ERROR as libc::c_int {
        log::error!(target: "ffmpeg", "{line}");
    } else {
        log::warn!(target: "ffmpeg", "{line}");
    }
}

#[cfg(test)]
mod ffmpeg_log_tests {
    #[test]
    fn log_callback_survives_messages() {
        super::init().unwrap();
        let fmt = c"nyxov test %s %d\n";
        let arg = c"message";
        for level in [16, 24, 32] {
            // SAFETY: valid NUL-terminated format and matching variadic args.
            unsafe {
                ffmpeg_next::sys::av_log(
                    std::ptr::null_mut(),
                    level,
                    fmt.as_ptr(),
                    arg.as_ptr(),
                    7 as libc::c_int,
                )
            };
        }
    }
}
