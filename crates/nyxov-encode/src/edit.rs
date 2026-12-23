//! Clip editor export: trim and per-track audio gain in one pass.
//!
//! Video and other non-audio tracks are stream copies. The audio tracks
//! that are not muted go through the decoder, their gain and `Mixer` into
//! one Opus track titled "All". A track titled "All" in the input is
//! derived (the sum of the others), so the mix leaves it out. The packet
//! selection is the one of `remux` (`mux::Selector`).
//!
//! The trim start is exact. When the video has a keyframe at the start (or
//! there is no trim start), the video stays a stream copy. Else the video
//! is decoded from the keyframe before the start and encoded again with the
//! hardware encoder of Shrink, in the codec and at the bitrate of the source.
//! A WebM output always encodes the video again, as AV1 (WebM cannot hold
//! H.264 or HEVC). `video_plan` tells which case an export is, cheaply.

mod gif_export;

use std::fmt;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ff::format::Pixel;
use ff::{Rational, Rescale, codec, format, media};
use ffmpeg_next as ff;
use nyxov_core::GpuProfile;

use crate::audio::{AudioCodec, DEFAULT_AUDIO_BITRATE};
use crate::backend::{BackendPreference, Codec, candidates};
use crate::effects::VideoEffects;
use crate::encoder::{ColorTags, export_parameters};
use crate::mix::{ALL_TITLE, Mixer, derived_streams};
use crate::mux::{
    Container, DtsFill, Pick, Selector, add_copy_stream, copied_metadata, mark_default_streams,
    open_output, stream_metadata, to_ns, write_remuxed,
};
use crate::shrink::{
    Crop, MAX_VIDEO_KBPS, MIN_VIDEO_KBPS, OpenedVideo, Out, Rate, Sink, VideoPipe,
    open_single_pass, stream_fps, usable,
};
use crate::{EncodeError, init};
pub use gif_export::GifOptions;
pub(crate) use gif_export::GifSink;

/// A keyframe up to this long before the trim start counts as at the
/// start: container times are rounded to 1 ms.
const KEY_TOLERANCE_NS: i64 = 1_000_000;
/// Opus bitrate of the mix, in kbit/s, that the container rate of the
/// source includes for each audio track when it has no video rate.
const SOURCE_AUDIO_KBPS: i64 = 128;

/// What happens to one audio stream of the input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackEdit {
    /// Index of the audio stream in the input.
    pub stream: usize,
    /// Linear gain in the mix. 0.0 leaves the stream out.
    pub gain: f32,
}

/// One kept segment `[start_ns, end_ns)` of a multi-part clip export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimSegment {
    /// Segment start in nanoseconds (inclusive).
    pub start_ns: i64,
    /// Segment end in nanoseconds (exclusive).
    pub end_ns: i64,
}

impl TrimSegment {
    /// Create a segment from nanoseconds `[start_ns, end_ns)`.
    pub const fn from_ns(start_ns: i64, end_ns: i64) -> Self {
        Self { start_ns, end_ns }
    }

    /// Create a segment from seconds `[start_secs, end_secs)`.
    pub fn from_secs(start_secs: f64, end_secs: f64) -> Self {
        Self {
            start_ns: (start_secs * 1_000_000_000.0).round() as i64,
            end_ns: (end_secs * 1_000_000_000.0).round() as i64,
        }
    }

    /// Segment duration in nanoseconds (`end_ns - start_ns`).
    pub const fn duration_ns(&self) -> i64 {
        self.end_ns - self.start_ns
    }
}

/// What `export` changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExportOptions {
    /// Keep [in, out) in ns. The output starts at `in` exactly. If the
    /// video has no keyframe at `in`, `export` encodes the video again.
    /// `None` keeps the whole file. Ignored when `segments` is non-empty.
    pub range_ns: Option<(i64, i64)>,
    /// Multi-part trim segments `[start_ns, end_ns)` to keep and concatenate
    /// in ascending, non-overlapping order.
    ///
    /// - Empty: uses `range_ns` (existing single-range fast path).
    /// - 1 segment: uses the single-range fast path for that segment.
    /// - 2+ segments: cleanly concatenates all kept segments into one output
    ///   file with continuous video and audio timestamps.
    pub segments: Vec<TrimSegment>,
    /// Audio streams not listed enter the mix at gain 1.0.
    pub audio: Vec<TrackEdit>,
    /// Audio codec of the mixed "All" track. `None` picks the container
    /// default: AAC-LC for MP4, Opus for MKV and WebM. WebM always uses Opus.
    pub audio_codec: Option<AudioCodec>,
    /// The GPU profile for an encode of the video. `None`: `export` detects
    /// the GPU when it needs the profile.
    pub profile: Option<GpuProfile>,
    /// Which encoder backend an encode of the video uses.
    pub backend: BackendPreference,
    /// Video effects (censors, crop/zoom, speed). Empty: preserves stream-copy fast path.
    pub effects: VideoEffects,
}

/// Export error.
#[derive(Debug)]
pub enum ExportError {
    Cancelled,
    /// A file system step failed. `what` names the step and the path.
    Io {
        what: String,
        err: io::Error,
    },
    Encode(EncodeError),
}

impl ExportError {
    /// The OS errno if the cause is a file system error (`ENOSPC`,
    /// `EROFS`, `EACCES`, `ENOENT` ...). It comes from an `io::Error` or
    /// from an FFmpeg `Error::Other`.
    pub fn errno(&self) -> Option<i32> {
        match self {
            Self::Io { err, .. } | Self::Encode(EncodeError::Io(err)) => err.raw_os_error(),
            Self::Encode(EncodeError::Ffmpeg(ff::Error::Other { errno })) => Some(*errno),
            _ => None,
        }
    }

    fn io(what: impl Into<String>, err: io::Error) -> Self {
        Self::Io {
            what: what.into(),
            err,
        }
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "export cancelled"),
            Self::Io { what, err } => write!(f, "{what}: {err}"),
            Self::Encode(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ExportError {}

impl From<EncodeError> for ExportError {
    fn from(e: EncodeError) -> Self {
        Self::Encode(e)
    }
}

impl From<ff::Error> for ExportError {
    fn from(e: ff::Error) -> Self {
        Self::Encode(e.into())
    }
}

/// Write `output` from `input`: the video, and one Opus track "All" of the
/// audio tracks at their gains. Gain 0.0 leaves a track out. A track
/// titled "All" in the input is left out when other tracks exist. With no
/// audio left, the output has no audio track.
///
/// The video is a stream copy, except when the trim start is not on a
/// keyframe: then the video is encoded again from the start to the end
/// (codec and bitrate of the source, hardware encoder). That needs a GPU
/// profile (see `ExportOptions::profile`). When the encoder of the source
/// codec cannot open, the next candidate of the profile is used. Without an
/// encoder the result is an error.
///
/// The Opus bitrate is `DEFAULT_AUDIO_BITRATE`. The mix adds the tracks and
/// limits the peaks (see `mix.rs`).
///
/// The container comes from the `output` extension (`Container::from_path`):
/// `.mp4`, `.webm`, else MKV. A WebM output encodes the video as AV1 at the
/// source bitrate (hardware AV1, else `libsvtav1`, see `video_plan`).
///
/// The output goes to a temporary file `.<name>.part` in the output folder.
/// It becomes `output` on success. On an error or a cancel the function
/// removes it. It never changes `input`. It fails with an `Io` error if
/// `output` exists (no overwrite) or is the same file as `input`.
///
/// `progress(f)` gets 0.0..=1.0 (output time over the output length of the
/// reference video stream), at most about 100 times, and 1.0 at the end.
/// `cancel` is read for each packet. When set, the result is `Cancelled`.
pub fn export(
    input: &Path,
    output: &Path,
    opts: &ExportOptions,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), ExportError> {
    export_to(input, output, false, None, opts, progress, cancel)
}

/// `export` of the video of `input` as a looping GIF without sound. The cut
/// and the effects of `opts` apply, the audio and encoder fields do not.
pub fn export_gif(
    input: &Path,
    output: &Path,
    opts: &ExportOptions,
    gif: GifOptions,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), ExportError> {
    export_to(input, output, false, Some(gif), opts, progress, cancel)
}

/// Replace Original: `export` of `input` over itself, in its own container.
///
/// The edit goes to a hidden `.<name>.<pid>.<seq>.part` next to `input`.
/// On success one rename puts it in place of `input` (`std::fs::rename`
/// replaces an existing file on Unix and on Windows). An error or a cancel
/// removes the `.part` and leaves `input` as it was; a crash leaves `input`
/// whole and at most a stale `.part`.
///
/// On Windows the rename fails while another handle has `input` open
/// without delete sharing (FFmpeg opens files that way): close the preview
/// player of `input` first.
pub fn export_replace(
    input: &Path,
    opts: &ExportOptions,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), ExportError> {
    export_to(input, input, true, None, opts, progress, cancel)
}

fn export_to(
    input: &Path,
    output: &Path,
    replace: bool,
    gif: Option<GifOptions>,
    opts: &ExportOptions,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), ExportError> {
    let started = std::time::Instant::now();
    init()?;
    if cancel.load(Ordering::Relaxed) {
        return Err(ExportError::Cancelled);
    }
    if opts.segments.is_empty() {
        if let Some((a, b)) = opts.range_ns
            && (a < 0 || b <= a)
        {
            return Err(EncodeError::BadRange(a, b).into());
        }
    } else {
        validate_segments(&opts.segments)?;
    }
    if !replace {
        check_paths(input, output)?;
    }
    let part = create_part_file(output)?;

    let container = Container::from_path(output);
    let range_ns = match opts.segments.first() {
        Some(seg) => Some((seg.start_ns, seg.end_ns)),
        None => opts.range_ns,
    };
    let result = if let Some(gif) = gif {
        let segments = if opts.segments.is_empty() {
            whole_range(input, range_ns).map(|(a, b)| vec![TrimSegment::from_ns(a, b)])
        } else {
            Ok(opts.segments.clone())
        };
        segments.and_then(|s| gif_export::run(input, &part, &s, opts, gif, progress, cancel))
    } else if opts.segments.len() >= 2 {
        run_multi(
            input,
            &part,
            container,
            &opts.segments,
            opts,
            progress,
            cancel,
        )
    } else if container == Container::WebM || !opts.effects.is_empty() {
        // The video is encoded again in any case: the exact path of a
        // multi-part export does it, with one part.
        whole_range(input, range_ns).and_then(|(a, b)| {
            let one = [TrimSegment::from_ns(a, b)];
            run_multi(input, &part, container, &one, opts, progress, cancel)
        })
    } else {
        run(input, &part, container, range_ns, opts, progress, cancel)
    }
    .and_then(|()| {
        if replace {
            let rename = || std::fs::rename(&part, output);
            // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION
            #[cfg(target_os = "windows")]
            let done = retry_in_use(rename, |e| matches!(e.raw_os_error(), Some(5 | 32)));
            #[cfg(not(target_os = "windows"))]
            let done = rename();
            done.map_err(|e| ExportError::io(format!("replace {}", output.display()), e))
        } else {
            publish_no_overwrite(&part, output)
        }
    });
    let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let ms = started.elapsed().as_millis();
    match &result {
        Ok(()) => {
            progress(1.0);
            log::info!(
                "export: {} -> {} ({} -> {} bytes, {ms} ms)",
                input.display(),
                output.display(),
                size(input),
                size(output)
            );
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            log::warn!("export: {} ended after {ms} ms: {e}", input.display());
        }
    }
    result
}

/// Run `op` again for about a second while `in_use` says another handle
/// holds the file: the player and the loader of the app close the clip a
/// moment later.
#[cfg(target_os = "windows")]
pub fn retry_in_use<T, E>(
    mut op: impl FnMut() -> Result<T, E>,
    in_use: impl Fn(&E) -> bool,
) -> Result<T, E> {
    for _ in 0..10 {
        match op() {
            Err(e) if in_use(&e) => std::thread::sleep(std::time::Duration::from_millis(100)),
            r => return r,
        }
    }
    op()
}

/// `range_ns`, or the whole input `[0, duration)` when it is `None`.
fn whole_range(input: &Path, range_ns: Option<(i64, i64)>) -> Result<(i64, i64), ExportError> {
    if let Some(r) = range_ns {
        return Ok(r);
    }
    let us = crate::open_local(input)?.duration();
    if us <= 0 {
        return Err(EncodeError::Empty.into());
    }
    Ok((0, us.saturating_mul(1000)))
}

/// How `export` writes the video of an edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPlan {
    /// Stream copy: no quality loss, fast.
    Copy,
    /// Decode and encode again (non-keyframe cut, 2+ parts, or WebM).
    Reencode,
}

/// Whether `export` of `input` with `opts` into `container` copies or
/// encodes the video again. The audio is always mixed and encoded (Opus).
///
/// Copy needs: not WebM, at most one kept part, and that part starting on a
/// keyframe (within 1 ms) or at the clip start. Cheap: one seek and a few
/// packets read, no decode. Call it off the UI thread or after the trim
/// settles. A clip without video is `Copy`.
pub fn video_plan(
    input: &Path,
    container: Container,
    opts: &ExportOptions,
) -> Result<VideoPlan, ExportError> {
    init()?;
    if container == Container::WebM || opts.segments.len() >= 2 || !opts.effects.is_empty() {
        return Ok(VideoPlan::Reencode);
    }
    let start = match opts.segments.first() {
        Some(seg) => Some(seg.start_ns),
        None => opts.range_ns.map(|(a, _)| a),
    };
    let Some(start) = start else {
        return Ok(VideoPlan::Copy);
    };
    let video = crate::open_local(input)?
        .streams()
        .best(media::Type::Video)
        .map(|s| s.index());
    Ok(match video {
        Some(v) if !starts_on_keyframe(input, v, start)? => VideoPlan::Reencode,
        _ => VideoPlan::Copy,
    })
}

/// Validate that all segments have `0 <= start_ns < end_ns` and are sorted
/// and non-overlapping (`segments[i].start_ns >= segments[i - 1].end_ns`).
fn validate_segments(segments: &[TrimSegment]) -> Result<(), EncodeError> {
    for seg in segments {
        if seg.start_ns < 0 || seg.end_ns <= seg.start_ns {
            return Err(EncodeError::BadRange(seg.start_ns, seg.end_ns));
        }
    }
    for pair in segments.windows(2) {
        if pair[1].start_ns < pair[0].end_ns {
            return Err(EncodeError::BadRange(pair[1].start_ns, pair[0].end_ns));
        }
    }
    Ok(())
}

/// Fail if `output` exists or is `input`.
fn check_paths(input: &Path, output: &Path) -> Result<(), ExportError> {
    let dir = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let same = match (
        std::fs::canonicalize(input),
        std::fs::canonicalize(dir),
        output.file_name(),
    ) {
        (Ok(i), Ok(d), Some(n)) => i == d.join(n),
        _ => false,
    };
    if same {
        return Err(ExportError::io(
            format!("output is the input: {}", output.display()),
            io::ErrorKind::InvalidInput.into(),
        ));
    }
    // `symlink_metadata` also sees a dangling link.
    if output.symlink_metadata().is_ok() {
        return Err(ExportError::io(
            format!("output exists: {}", output.display()),
            io::ErrorKind::AlreadyExists.into(),
        ));
    }
    Ok(())
}

static PART_SEQ: AtomicU64 = AtomicU64::new(0);

/// Create a unique `.<name>.<pid>.<seq>.part` file next to `output`.
fn create_part_file(output: &Path) -> Result<PathBuf, ExportError> {
    let name = output
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export".into());
    let pid = std::process::id();
    for _ in 0..1024 {
        let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        let part = output.with_file_name(format!(".{name}.{pid}.{seq}.part"));
        match OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(_) => return Ok(part),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(ExportError::io(format!("create {}", part.display()), e)),
        }
    }
    Err(ExportError::io(
        format!("create temp file for {}", output.display()),
        io::ErrorKind::AlreadyExists.into(),
    ))
}

/// Publish `part` to `output` without overwriting an existing file or symlink.
fn publish_no_overwrite(part: &Path, output: &Path) -> Result<(), ExportError> {
    match std::fs::hard_link(part, output) {
        Ok(()) => {
            let _ = std::fs::remove_file(part);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            Err(ExportError::io(output.display().to_string(), e))
        }
        // vfat/exfat return EPERM, others ENOTSUP: fall back to a checked rename.
        Err(_) => {
            if output.symlink_metadata().is_ok() {
                return Err(ExportError::io(
                    output.display().to_string(),
                    io::ErrorKind::AlreadyExists.into(),
                ));
            }
            std::fs::rename(part, output)
                .map_err(|e| ExportError::io(format!("rename to {}", output.display()), e))
        }
    }
}

/// What happens to one input stream.
enum Lane {
    Drop,
    Copy,
    /// The video that `Job::video` decodes and encodes again.
    Video,
    /// An audio stream in the mix.
    Mix,
}

/// The output file with the state of each stream.
struct Job<'a> {
    /// The output file. `Some` until the end (`VideoPipe` takes an option).
    out: Option<Out>,
    lanes: Vec<Lane>,
    /// The video of an exact trim.
    video: Option<VideoPipe<'a>>,
    /// The mixed audio and its output stream index.
    mixer: Option<(Mixer, usize)>,
    dts_fill: Vec<DtsFill>,
    /// Input index to output index.
    map: Vec<Option<usize>>,
    in_tb: Vec<Rational>,
}

impl Job<'_> {
    fn out(&mut self) -> &mut Out {
        self.out.as_mut().expect("the output is open until the end")
    }

    /// Write one selected packet of input stream `i`.
    fn emit(&mut self, i: usize, pkt: ff::Packet, start_ns: i64) -> Result<(), ExportError> {
        match &mut self.lanes[i] {
            Lane::Drop => {}
            Lane::Copy => {
                let o = self.out.as_mut().expect("the output is open until the end");
                write_remuxed(
                    &mut o.octx,
                    pkt,
                    &mut self.dts_fill[i],
                    start_ns,
                    self.in_tb[i],
                    self.map[i],
                    &o.tb,
                )?;
            }
            Lane::Video => {
                if let Some(v) = &mut self.video {
                    v.send(&pkt, &mut self.out)?;
                }
            }
            Lane::Mix => {
                if let Some((m, oi)) = &mut self.mixer {
                    let o = self.out.as_mut().expect("the output is open until the end");
                    for p in m.send(i, &pkt, start_ns)? {
                        o.write_audio(*oi, &p)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Write one selected packet of input stream `i` for a multi-segment window
    /// `[from_ns, ..)` placed at `[out_offset_ns, out_end_ns)` in the output.
    fn emit_segment(
        &mut self,
        i: usize,
        pkt: ff::Packet,
        from_ns: i64,
        out_offset_ns: i64,
        out_end_ns: i64,
    ) -> Result<(), ExportError> {
        match &mut self.lanes[i] {
            Lane::Drop => {}
            Lane::Copy => {
                let o = self.out.as_mut().expect("the output is open until the end");
                write_remuxed(
                    &mut o.octx,
                    pkt,
                    &mut self.dts_fill[i],
                    from_ns - out_offset_ns,
                    self.in_tb[i],
                    self.map[i],
                    &o.tb,
                )?;
            }
            Lane::Video => {
                if let Some(v) = &mut self.video {
                    v.send(&pkt, &mut self.out)?;
                }
            }
            Lane::Mix => {
                if let Some((m, oi)) = &mut self.mixer {
                    let o = self.out.as_mut().expect("the output is open until the end");
                    for p in m.send_segment(i, &pkt, from_ns, out_offset_ns, out_end_ns)? {
                        o.write_audio(*oi, &p)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Reports 0..1 in whole percent steps, and never goes back.
struct Progress<'a> {
    cb: &'a mut dyn FnMut(f64),
    last: i64,
    /// Output length in ns, from the first reference packet.
    end_ns: Option<i64>,
}

impl Progress<'_> {
    fn at(&mut self, start_ns: i64, pts_ns: i64) {
        let Some(end) = self.end_ns.filter(|e| *e > start_ns) else {
            return;
        };
        let frac = (pts_ns - start_ns) as f64 / (end - start_ns) as f64;
        // 1.0 is for the end of the export.
        let pct = ((frac * 100.0) as i64).clamp(0, 99);
        if pct > self.last {
            self.last = pct;
            (self.cb)(pct as f64 / 100.0);
        }
    }
}

fn run(
    input: &Path,
    part: &Path,
    container: Container,
    range_ns: Option<(i64, i64)>,
    opts: &ExportOptions,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), ExportError> {
    let mut ictx = crate::open_local(input)?;

    for e in &opts.audio {
        match ictx.stream(e.stream) {
            Some(s) if s.parameters().medium() == media::Type::Audio => {}
            _ => return Err(EncodeError::UnknownStream(e.stream).into()),
        }
        if e.gain.is_nan() || e.gain.is_infinite() || e.gain < 0.0 {
            return Err(EncodeError::Profile(format!("bad gain {}", e.gain)).into());
        }
    }
    // The last edit of a stream wins.
    let gain_of = |i: usize| opts.audio.iter().rfind(|e| e.stream == i).map(|e| e.gain);

    let audio: Vec<usize> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == media::Type::Audio)
        .map(|s| s.index())
        .collect();
    // An "All" track is the sum of the others: the new mix replaces it.
    let derived = derived_streams(&ictx, &audio);

    // An exact trim start that is not on a keyframe needs a video encode.
    let video = ictx.streams().best(media::Type::Video).map(|s| s.index());
    let exact = match (range_ns, video) {
        (Some((a, _)), Some(v)) => !starts_on_keyframe(input, v, a)?,
        // Audio only: the seek lands on a packet up to seconds before the
        // start, so the mix cuts there, not a stream copy.
        (Some((a, _)), None) => a > 0,
        _ => false,
    };

    // Fast path: keyframe-aligned trim with no effects, same container, no
    // forced audio codec, unity gain, and at most one kept non-derived audio
    // stream needs neither video encode nor audio mixing — pure stream copy.
    if !exact
        && container != Container::WebM
        && container == Container::from_path(input)
        && opts.effects.is_empty()
        && opts.audio_codec.is_none()
    {
        let mut drop_streams: Vec<usize> = derived.clone();
        let mut kept_audio = 0usize;
        let mut unity = true;
        for &idx in &audio {
            if derived.contains(&idx) {
                continue;
            }
            match gain_of(idx) {
                Some(0.0) => drop_streams.push(idx),
                Some(g) if (g - 1.0).abs() > 1e-6 => unity = false,
                _ => kept_audio += 1,
            }
        }
        if unity && kept_audio <= 1 {
            drop(ictx);
            let remux_opts = crate::mux::RemuxOptions {
                range_ns,
                drop_streams,
            };
            crate::mux::remux_with_container(input, part, container, &remux_opts, Some(ALL_TITLE))?;
            return Ok(());
        }
    }

    let mut octx = open_output(part, container)?;
    let opened = match (exact, video) {
        (true, Some(v)) => {
            let st = ictx.stream(v).ok_or(EncodeError::UnknownStream(v))?;
            Some(open_video_encoder(
                &ictx,
                &st,
                audio.len(),
                opts,
                container,
            )?)
        }
        _ => None,
    };
    let (mut enc, upload, fmt) = match opened {
        Some(OpenedVideo { enc, upload, fmt }) => (Some(enc), upload, fmt),
        None => (None, None, Pixel::NV12),
    };
    let mut video_pipe = None;
    let mut mixer = Mixer::open_with(
        AudioCodec::resolve(container, opts.audio_codec),
        DEFAULT_AUDIO_BITRATE,
        ALL_TITLE,
    )?;
    if opts.effects.has_speed_change() {
        mixer.set_speed(opts.effects.effective_speed());
    }
    let mut lanes = Vec::new();
    let mut map: Vec<Option<usize>> = Vec::new();
    let mut in_tb = Vec::new();
    let mut dts_fill = Vec::new();
    for ist in ictx.streams() {
        in_tb.push(ist.time_base());
        dts_fill.push(DtsFill::new(&ist));
        let is_audio = ist.parameters().medium() == media::Type::Audio;
        let gain = if is_audio { gain_of(ist.index()) } else { None };
        match gain {
            _ if derived.contains(&ist.index()) => {
                lanes.push(Lane::Drop);
                map.push(None);
            }
            Some(0.0) => {
                lanes.push(Lane::Drop);
                map.push(None);
            }
            _ if is_audio => {
                mixer.add(
                    ist.index(),
                    ist.parameters(),
                    ist.time_base(),
                    gain.unwrap_or(1.0),
                )?;
                lanes.push(Lane::Mix);
                map.push(None);
            }
            _ if exact && Some(ist.index()) == video => {
                let (Some(e), Some((from, to))) = (enc.take(), range_ns) else {
                    return Err(EncodeError::UnknownStream(ist.index()).into());
                };
                let crop = Crop::from_parameters(&ist.parameters());
                let index = octx.nb_streams() as usize;
                let params = export_parameters(&e)?;
                let pipe = VideoPipe::open(
                    &ist,
                    Sink::Encoder(e),
                    upload.as_ref(),
                    fmt,
                    crop,
                    from,
                    Some((0, to - from)),
                    index,
                )?;
                map.push(Some(index));
                add_copy_stream(&mut octx, params, copied_metadata(&ist))?;
                video_pipe = Some(pipe);
                lanes.push(Lane::Video);
            }
            _ => {
                map.push(Some(octx.nb_streams() as usize));
                add_copy_stream(&mut octx, ist.parameters(), copied_metadata(&ist))?;
                lanes.push(Lane::Copy);
            }
        }
    }
    // The mix stream comes after the copied streams.
    let mixer = if mixer.is_empty() {
        None
    } else {
        let index = octx.nb_streams() as usize;
        add_copy_stream(
            &mut octx,
            mixer.stream_params().parameters.clone(),
            stream_metadata(mixer.stream_params()),
        )?;
        Some((mixer, index))
    };
    // The video sets the start of a range. Without video, the first kept
    // stream does. An input with audio only has the mix as its reference.
    let is_kept = |i: usize| !matches!(lanes[i], Lane::Drop);
    let reference = ictx
        .streams()
        .best(media::Type::Video)
        .map(|s| s.index())
        .filter(|i| is_kept(*i))
        .or_else(|| (0..lanes.len()).find(|i| is_kept(*i)))
        .ok_or(EncodeError::Empty)?;

    mark_default_streams(&mut octx);
    octx.write_header_with(container.header_options())?;
    let out_tb: Vec<Rational> = octx.streams().map(|s| s.time_base()).collect();

    // End of the output on the input clock, for the progress.
    let duration_ns = Some(ictx.duration())
        .filter(|d| *d > 0)
        .map(|d| d.rescale(Rational(1, 1_000_000), Rational(1, 1_000_000_000)));
    let end_ns = match (range_ns, duration_ns) {
        (Some((_, b)), Some(d)) => Some(b.min(d)),
        (Some((_, b)), None) => Some(b),
        (None, d) => d,
    };
    let mut prog = Progress {
        cb: progress,
        last: -1,
        end_ns,
    };

    if let Some((a, _)) = range_ns {
        // Same seek as `remux`: the demuxer picks the keyframe at or
        // before the in point.
        let ts = a / 1000;
        ictx.seek(ts, ..ts)?;
    }
    let kept: Vec<bool> = lanes.iter().map(|l| !matches!(l, Lane::Drop)).collect();
    let mut select = match range_ns {
        Some(range) if exact => Selector::exact(range, reference, &kept),
        range => Selector::new(range, reference, &kept),
    };
    let mut job = Job {
        out: Some(Out { octx, tb: out_tb }),
        lanes,
        video: video_pipe,
        mixer,
        dts_fill,
        map,
        in_tb,
    };
    // Packets read before the start is known, with their input index.
    let mut held: Vec<(usize, ff::Packet)> = Vec::new();

    for (ist, pkt) in ictx.packets() {
        if cancel.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        let i = ist.index();
        let tb = job.in_tb[i];
        let pts_ns = pkt.pts().map(|t| to_ns(t, tb));
        let dts_ns = pkt.dts().map(|t| to_ns(t, tb));
        match select.pick(i, pkt.is_key(), pts_ns, dts_ns) {
            Pick::Skip => continue,
            Pick::Stop => break,
            Pick::Hold => {
                held.push((i, pkt));
                continue;
            }
            Pick::NoStart => return Err(EncodeError::Empty.into()),
            Pick::Write => {}
        }
        let start = select.start_ns().unwrap_or(0);
        for (hi, hpkt) in std::mem::take(&mut held) {
            let htb = job.in_tb[hi];
            let hpts = hpkt.pts().map(|t| to_ns(t, htb));
            let hdts = hpkt.dts().map(|t| to_ns(t, htb));
            if select.pick(hi, hpkt.is_key(), hpts, hdts) == Pick::Write {
                job.emit(hi, hpkt, start)?;
            }
        }
        job.emit(i, pkt, start)?;
        if i == reference
            && let Some(t) = pts_ns.or(dts_ns)
        {
            prog.at(start, t);
        }
    }
    let start = select.start_ns().unwrap_or(0);
    if let Some(v) = &mut job.video {
        v.finish(&mut job.out)?;
    }
    if let Some((m, oi)) = &mut job.mixer {
        let o = job.out.as_mut().expect("the output is open until the end");
        for p in m.finish(start)? {
            o.write_audio(*oi, &p)?;
        }
    }
    job.out().octx.write_trailer()?;
    Ok(())
}

/// Multi-segment export: decodes and concatenates `segments` cleanly into
/// one output file with continuous video and audio timestamps.
fn run_multi(
    input: &Path,
    part: &Path,
    container: Container,
    segments: &[TrimSegment],
    opts: &ExportOptions,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), ExportError> {
    let mut ictx = crate::open_local(input)?;
    let mut octx = open_output(part, container)?;

    for e in &opts.audio {
        match ictx.stream(e.stream) {
            Some(s) if s.parameters().medium() == media::Type::Audio => {}
            _ => return Err(EncodeError::UnknownStream(e.stream).into()),
        }
        if e.gain.is_nan() || e.gain.is_infinite() || e.gain < 0.0 {
            return Err(EncodeError::Profile(format!("bad gain {}", e.gain)).into());
        }
    }
    let gain_of = |i: usize| opts.audio.iter().rfind(|e| e.stream == i).map(|e| e.gain);

    let audio: Vec<usize> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == media::Type::Audio)
        .map(|s| s.index())
        .collect();
    let derived = derived_streams(&ictx, &audio);

    let video = ictx.streams().best(media::Type::Video).map(|s| s.index());
    let opened = match video {
        Some(v) => {
            let st = ictx.stream(v).ok_or(EncodeError::UnknownStream(v))?;
            Some(open_video_encoder(
                &ictx,
                &st,
                audio.len(),
                opts,
                container,
            )?)
        }
        None => None,
    };
    let (mut enc, upload, fmt) = match opened {
        Some(OpenedVideo { enc, upload, fmt }) => (Some(enc), upload, fmt),
        None => (None, None, Pixel::NV12),
    };

    let first = segments[0];
    let mut video_pipe = None;
    let mut mixer = Mixer::open_with(
        AudioCodec::resolve(container, opts.audio_codec),
        DEFAULT_AUDIO_BITRATE,
        ALL_TITLE,
    )?;
    if opts.effects.has_speed_change() {
        mixer.set_speed(opts.effects.effective_speed());
    }
    let mut lanes = Vec::new();
    let mut map: Vec<Option<usize>> = Vec::new();
    let mut in_tb = Vec::new();
    let mut dts_fill = Vec::new();
    for ist in ictx.streams() {
        in_tb.push(ist.time_base());
        dts_fill.push(DtsFill::new(&ist));
        let is_audio = ist.parameters().medium() == media::Type::Audio;
        let gain = if is_audio { gain_of(ist.index()) } else { None };
        match gain {
            _ if derived.contains(&ist.index()) => {
                lanes.push(Lane::Drop);
                map.push(None);
            }
            Some(0.0) => {
                lanes.push(Lane::Drop);
                map.push(None);
            }
            _ if is_audio => {
                mixer.add(
                    ist.index(),
                    ist.parameters(),
                    ist.time_base(),
                    gain.unwrap_or(1.0),
                )?;
                lanes.push(Lane::Mix);
                map.push(None);
            }
            _ if Some(ist.index()) == video => {
                let Some(e) = enc.take() else {
                    return Err(EncodeError::UnknownStream(ist.index()).into());
                };
                let crop = Crop::from_parameters(&ist.parameters());
                let index = octx.nb_streams() as usize;
                let params = export_parameters(&e)?;
                let mut pipe = VideoPipe::open(
                    &ist,
                    Sink::Encoder(e),
                    upload.as_ref(),
                    fmt,
                    crop,
                    first.start_ns,
                    Some((0, first.duration_ns())),
                    index,
                )?;
                if !opts.effects.is_empty() {
                    pipe.set_effects(opts.effects.clone());
                }
                map.push(Some(index));
                add_copy_stream(&mut octx, params, copied_metadata(&ist))?;
                video_pipe = Some(pipe);
                lanes.push(Lane::Video);
            }
            _ => {
                map.push(Some(octx.nb_streams() as usize));
                add_copy_stream(&mut octx, ist.parameters(), copied_metadata(&ist))?;
                lanes.push(Lane::Copy);
            }
        }
    }
    let mixer = if mixer.is_empty() {
        None
    } else {
        let index = octx.nb_streams() as usize;
        add_copy_stream(
            &mut octx,
            mixer.stream_params().parameters.clone(),
            stream_metadata(mixer.stream_params()),
        )?;
        Some((mixer, index))
    };

    let is_kept = |i: usize| !matches!(lanes[i], Lane::Drop);
    let reference = ictx
        .streams()
        .best(media::Type::Video)
        .map(|s| s.index())
        .filter(|i| is_kept(*i))
        .or_else(|| (0..lanes.len()).find(|i| is_kept(*i)))
        .ok_or(EncodeError::Empty)?;

    mark_default_streams(&mut octx);
    octx.write_header_with(container.header_options())?;
    let out_tb: Vec<Rational> = octx.streams().map(|s| s.time_base()).collect();

    let total_ns: i64 = segments.iter().map(TrimSegment::duration_ns).sum();
    let mut prog = Progress {
        cb: progress,
        last: -1,
        end_ns: Some(total_ns),
    };
    let kept: Vec<bool> = lanes.iter().map(|l| !matches!(l, Lane::Drop)).collect();
    let mut job = Job {
        out: Some(Out { octx, tb: out_tb }),
        lanes,
        video: video_pipe,
        mixer,
        dts_fill,
        map,
        in_tb,
    };

    let mut out_offset_ns: i64 = 0;
    for (seg_idx, seg) in segments.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        let seg_dur = seg.duration_ns();
        let out_end_ns = out_offset_ns + seg_dur;
        if seg_idx > 0 {
            for d in &mut job.dts_fill {
                d.reset_input();
            }
            if let (Some(v), Some(vp)) = (video, job.video.as_mut()) {
                let st = ictx.stream(v).ok_or(EncodeError::UnknownStream(v))?;
                vp.begin_segment(&st, seg.start_ns, seg.end_ns, out_offset_ns)?;
            }
        }
        if seg.start_ns > 0 || seg_idx > 0 {
            let ts = seg.start_ns / 1000;
            ictx.seek(ts, ..ts)?;
        }
        let mut select = Selector::exact((seg.start_ns, seg.end_ns), reference, &kept);
        for (ist, pkt) in ictx.packets() {
            if cancel.load(Ordering::Relaxed) {
                return Err(ExportError::Cancelled);
            }
            let i = ist.index();
            let tb = job.in_tb[i];
            let pts_ns = pkt.pts().map(|t| to_ns(t, tb));
            let dts_ns = pkt.dts().map(|t| to_ns(t, tb));
            // A mixed audio packet that straddles the segment start goes in
            // too: the mixer trims its head, so the seam has no gap.
            let straddles = matches!(job.lanes[i], Lane::Mix)
                && pts_ns.is_some_and(|t| {
                    t < seg.start_ns && t + to_ns(pkt.duration(), tb) > seg.start_ns
                });
            match select.pick(i, pkt.is_key(), pts_ns, dts_ns) {
                Pick::Skip if straddles => {}
                // An exact selection knows its start: it never holds.
                Pick::Skip | Pick::Hold | Pick::NoStart => continue,
                Pick::Stop => break,
                Pick::Write => {}
            }
            job.emit_segment(i, pkt, seg.start_ns, out_offset_ns, out_end_ns)?;
            if i == reference
                && let Some(t) = pts_ns.or(dts_ns)
            {
                let pos = out_offset_ns + (t - seg.start_ns).clamp(0, seg_dur);
                prog.at(0, pos);
            }
        }
        if let Some(v) = &mut job.video {
            v.end_segment(&mut job.out)?;
        }
        if let Some((m, oi)) = &mut job.mixer {
            let o = job.out.as_mut().expect("the output is open until the end");
            for p in m.end_segment(seg.start_ns, out_offset_ns, out_end_ns)? {
                o.write_audio(*oi, &p)?;
            }
        }
        out_offset_ns = out_end_ns;
    }

    if let Some(v) = &mut job.video {
        v.finish_encoder(&mut job.out)?;
    }
    if let Some((m, oi)) = &mut job.mixer {
        let o = job.out.as_mut().expect("the output is open until the end");
        for p in m.finish_segments()? {
            o.write_audio(*oi, &p)?;
        }
    }
    job.out().octx.write_trailer()?;
    Ok(())
}

/// Whether the video of `input` has a keyframe at `in_ns`: the keyframe at
/// or before it is at most `KEY_TOLERANCE_NS` earlier.
fn starts_on_keyframe(input: &Path, video: usize, in_ns: i64) -> Result<bool, ExportError> {
    let mut ictx = crate::open_local(input)?;
    let ts = in_ns / 1000;
    ictx.seek(ts, ..ts)?;
    let tb = ictx
        .stream(video)
        .ok_or(EncodeError::UnknownStream(video))?
        .time_base();
    for (s, pkt) in ictx.packets() {
        if s.index() == video && pkt.is_key() {
            let Some(t) = pkt.pts().or(pkt.dts()) else {
                return Ok(true);
            };
            return Ok(is_on_keyframe(in_ns, to_ns(t, tb)));
        }
    }
    Ok(true)
}

/// Whether a trim start `in_ns` is on the keyframe at `key_ns`, the last
/// one at or before it. Pure.
fn is_on_keyframe(in_ns: i64, key_ns: i64) -> bool {
    in_ns - key_ns <= KEY_TOLERANCE_NS
}

/// The bitrate of the source video in kbit/s. The stream says it, else the
/// container rate less the audio.
fn source_video_kbps(
    ictx: &format::context::Input,
    st: &format::stream::Stream<'_>,
    audio: usize,
) -> u32 {
    // SAFETY: `codecpar` is valid while the input is open.
    let stream_bps = unsafe { (*st.parameters().as_ptr()).bit_rate };
    let kbps = if stream_bps > 0 {
        stream_bps / 1000
    } else {
        ictx.bit_rate() / 1000 - SOURCE_AUDIO_KBPS * audio as i64
    };
    // The value comes from the file: a broken one must not overflow.
    kbps.clamp(MIN_VIDEO_KBPS.into(), MAX_VIDEO_KBPS.into()) as u32
}

/// The GPU profile of this machine, as the daemon picks it: the GPU of the
/// config `gpu` key, which the encoders of this process then open.
/// The export profile and backend from the config, the same way the daemon
/// picks them: the `gpu` choice, a forced `profile` and `[encode] software`.
fn detect_profile() -> Option<(GpuProfile, BackendPreference)> {
    let config = nyxov_core::Config::load(&nyxov_core::config::config_path())
        .inspect_err(|e| log::warn!("export: {e}; using the default GPU choice"))
        .unwrap_or_default();
    let gpus = nyxov_core::gpu::probe_system();
    let choice = nyxov_core::gpu::GpuChoice::parse(config.gpu.as_deref());
    let first = nyxov_core::gpu::choose_gpu(&gpus, choice);
    let (gpu, caps) = crate::select_gpu(&gpus, first, false);
    let set = nyxov_core::ProfileSet::builtin();
    let chosen = gpu.as_slice();
    let mut profile =
        nyxov_core::gpu::resolve_profile(&set, chosen, config.profile.as_deref(), caps.as_ref())
            .cloned()?;
    if let Some(caps) = &caps {
        caps.limit(&mut profile.recommended);
    }
    // No GPU encoder opened: software, as in the daemon.
    let backend = if config.encode.software || caps.is_none() {
        BackendPreference::Software
    } else {
        BackendPreference::Auto
    };
    Some((profile, backend))
}

fn software_fallback_profile() -> GpuProfile {
    GpuProfile::from_toml(
        r#"
        [architecture]
        vendor = "nvidia"
        generation = "software"
        [recommended]
        codec = "h264"
        rate_control = "cqp"
        cqp_value = 28
        b_frames = 0
        keyframe_interval_sec = 2
        max_resolution = "1080p"
        fps = 60
        buffer_seconds = 30
        buffer_storage = "ram"
        "#,
    )
    .expect("software fallback profile parses")
}

/// The size of the picture of `st` without the container crop, after the
/// crop of the effects.
fn picture_size(
    st: &format::stream::Stream<'_>,
    opts: &ExportOptions,
) -> Result<(u32, u32), ExportError> {
    let dec = codec::context::Context::from_parameters(st.parameters())?
        .decoder()
        .video()?;
    let (w, h) = Crop::from_parameters(&st.parameters())
        .apply_to(dec.width(), dec.height())
        .map(|(w, h)| (w & !1, h & !1))
        .filter(|&(w, h)| w >= 2 && h >= 2)
        .ok_or_else(|| EncodeError::Profile("crop leaves no picture".into()))?;
    Ok(opts
        .effects
        .crop
        .and_then(|c| c.to_even_pixels(w, h))
        .map_or((w, h), |(_, _, cw, ch)| (cw, ch)))
}

/// Open the encoder for the video of an exact trim. It has the size of the
/// picture without the container crop. The candidates of the source codec
/// come first, so a HEVC clip stays HEVC. The other candidates keep the
/// order of the profile and serve as the fallback. WebM takes the AV1
/// candidates of Shrink.
fn open_video_encoder(
    ictx: &format::context::Input,
    st: &format::stream::Stream<'_>,
    audio: usize,
    opts: &ExportOptions,
    container: Container,
) -> Result<OpenedVideo, ExportError> {
    let detected = match &opts.profile {
        Some(p) => Some((p.clone(), opts.backend)),
        // A caller that asks for software keeps it.
        None => detect_profile().map(|(p, b)| match opts.backend {
            BackendPreference::Software => (p, BackendPreference::Software),
            BackendPreference::Auto => (p, b),
        }),
    };
    let (profile, backend) = match detected {
        Some(p) => p,
        None => (software_fallback_profile(), BackendPreference::Software),
    };
    let cands = if container == Container::WebM {
        usable(&profile, backend, container)?
    } else {
        let mut cands = candidates(&profile, u32::MAX, backend)?;
        let source = match st.parameters().id() {
            codec::Id::H264 => Some(Codec::H264),
            codec::Id::HEVC => Some(Codec::Hevc),
            codec::Id::AV1 => Some(Codec::Av1),
            _ => None,
        };
        cands.sort_by_key(|c| Some(c.codec) != source);
        cands
    };
    let size = picture_size(st, opts)?;
    let rate = Rate::Vbr {
        kbps: source_video_kbps(ictx, st, audio),
    };
    let tags = ColorTags::of(&st.parameters());
    Ok(open_single_pass(&cands, rate, size, stream_fps(st), tags)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_on_a_keyframe_keeps_the_stream_copy() {
        // The keyframe at the start, or 1 ms before (container rounding).
        assert!(is_on_keyframe(5_000_000_000, 5_000_000_000));
        assert!(is_on_keyframe(5_000_000_000, 4_999_000_000));
        // A start after the keyframe (or on a later frame) needs an encode.
        assert!(!is_on_keyframe(5_033_000_000, 5_000_000_000));
        assert!(!is_on_keyframe(5_002_000_000, 5_000_000_000));
        // The first keyframe is after the start (a start of 0).
        assert!(is_on_keyframe(0, 40_000_000));
    }

    #[test]
    fn create_part_file_is_unique_and_preserves_existing_part() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("clip.mkv");
        let existing = dir.path().join(".clip.mkv.part");
        std::fs::write(&existing, b"keep").unwrap();

        let p1 = create_part_file(&output).unwrap();
        let p2 = create_part_file(&output).unwrap();
        assert_ne!(p1, p2);
        assert_ne!(p1, existing);
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
    }

    #[test]
    fn publish_no_overwrite_rejects_existing_and_dangling_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join(".out.part");
        std::fs::write(&part, b"new").unwrap();

        let existing = dir.path().join("existing.mkv");
        std::fs::write(&existing, b"old").unwrap();
        assert!(publish_no_overwrite(&part, &existing).is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"old");

        #[cfg(unix)]
        {
            let dangling = dir.path().join("dangling.mkv");
            std::os::unix::fs::symlink(dir.path().join("missing"), &dangling).unwrap();
            assert!(publish_no_overwrite(&part, &dangling).is_err());
            assert!(dangling.symlink_metadata().is_ok());
        }

        let fresh = dir.path().join("fresh.mkv");
        publish_no_overwrite(&part, &fresh).unwrap();
        assert_eq!(std::fs::read(&fresh).unwrap(), b"new");
        assert!(!part.exists());
    }

    #[test]
    fn trim_segment_validation() {
        assert!(validate_segments(&[TrimSegment::from_secs(0.0, 2.0)]).is_ok());
        assert!(
            validate_segments(&[
                TrimSegment::from_secs(0.0, 2.0),
                TrimSegment::from_secs(2.0, 4.0),
                TrimSegment::from_secs(5.5, 8.25),
            ])
            .is_ok()
        );
        // Negative start.
        assert!(validate_segments(&[TrimSegment::from_ns(-1, 100)]).is_err());
        // Empty / reversed range.
        assert!(validate_segments(&[TrimSegment::from_ns(100, 100)]).is_err());
        assert!(validate_segments(&[TrimSegment::from_ns(200, 100)]).is_err());
        // Overlapping or out-of-order segments.
        assert!(
            validate_segments(&[
                TrimSegment::from_secs(0.0, 3.0),
                TrimSegment::from_secs(2.5, 5.0),
            ])
            .is_err()
        );
        assert!(
            validate_segments(&[
                TrimSegment::from_secs(4.0, 5.0),
                TrimSegment::from_secs(1.0, 2.0),
            ])
            .is_err()
        );
        // from_secs conversion.
        let seg = TrimSegment::from_secs(1.5, 3.25);
        assert_eq!(seg.start_ns, 1_500_000_000);
        assert_eq!(seg.end_ns, 3_250_000_000);
        assert_eq!(seg.duration_ns(), 1_750_000_000);
    }
}
