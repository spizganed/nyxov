//! The file check of `nyxov doctor --test`: decode a whole clip on the CPU
//! and say what is wrong with it. It knows nothing about the picture, so it
//! also works on a clip of the real screen.

use std::fmt;
use std::path::Path;

use ff::format::{Pixel, Sample, sample};
use ff::{codec, decoder, frame, media};
use ffmpeg_next as ff;

use crate::hwdec::open_video_decoder;
use crate::mux::stream_title;
use crate::shrink::{Crop, again};
use crate::{init, open_local};

/// The sound and the picture may end this far apart, in seconds.
const MAX_END_GAP: f64 = 0.15;
/// The file may end this much before the length in its header, in seconds.
const MAX_MISSING: f64 = 0.5;
/// A picture with no brighter luma is black (limited range black is 16).
const BLACK: u8 = 24;
/// A sound with no louder sample is silent (-80 dB).
const SILENT: f32 = 1e-4;

/// What [`check`] found. `Display` gives one line for each entry: `ok`,
/// `note` or `fail`, a space and the text.
#[derive(Debug, Default)]
pub struct FileCheck {
    /// Length, size, frame rate and sound tracks. Empty when the file cannot
    /// be read.
    pub summary: String,
    /// Things that can be normal.
    pub notes: Vec<String>,
    pub failed: Vec<String>,
}

impl fmt::Display for FileCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.summary.is_empty() {
            writeln!(f, "ok {}", self.summary)?;
        }
        for n in &self.notes {
            writeln!(f, "note {n}")?;
        }
        for e in &self.failed {
            writeln!(f, "fail {e}")?;
        }
        Ok(())
    }
}

enum Decoder {
    Video(decoder::Video),
    Audio(decoder::Audio),
}

struct Track {
    dec: Decoder,
    /// Seconds per tick of the stream.
    tick: f64,
    frames: u32,
    /// The time of the first and the last frame, and the end of the last
    /// sound frame, in seconds.
    first: f64,
    last: f64,
    end: f64,
    size: (u32, u32),
    /// A picture that is not black, or a sound that is not silent.
    content: bool,
}

/// True for a new frame, false when there is none now.
fn got(result: Result<(), ff::Error>) -> Result<bool, String> {
    match result {
        Ok(()) => Ok(true),
        Err(e) if again(&e) => Ok(false),
        Err(e) => Err(format!("it does not decode: {e}")),
    }
}

fn is_bright(f: &frame::Video) -> bool {
    // Another format has no 8-bit luma plane: no answer, so no note.
    !matches!(f.format(), Pixel::YUV420P | Pixel::YUVJ420P | Pixel::NV12)
        || (f.data(0).chunks(f.stride(0)).step_by(8))
            .any(|row| row.iter().step_by(8).any(|&y| y > BLACK))
}

fn is_loud(f: &frame::Audio) -> bool {
    // FFmpeg decodes Opus and AAC to this format. Another one: no note.
    f.format() != Sample::F32(sample::Type::Planar)
        || (0..f.planes()).any(|p| f.plane::<f32>(p).iter().any(|s| s.abs() > SILENT))
}

impl Track {
    fn new(dec: Decoder, tick: f64) -> Self {
        Self {
            dec,
            tick,
            frames: 0,
            first: 0.0,
            last: 0.0,
            end: 0.0,
            size: (0, 0),
            content: false,
        }
    }

    /// Give `packet` to the decoder (`None`: the end) and take its frames.
    fn decode(&mut self, packet: Option<&ff::Packet>) -> Result<(), String> {
        let dec: &mut decoder::Opened = match &mut self.dec {
            Decoder::Video(d) => d,
            Decoder::Audio(d) => d,
        };
        match packet {
            Some(p) => dec.send_packet(p),
            None => dec.send_eof(),
        }
        .map_err(|e| format!("it does not decode: {e}"))?;
        let (mut picture, mut sound) = (frame::Video::empty(), frame::Audio::empty());
        loop {
            let (pts, seconds) = match &mut self.dec {
                Decoder::Video(d) => {
                    if !got(d.receive_frame(&mut picture))? {
                        return Ok(());
                    }
                    if picture.is_corrupt() || picture.has_decode_errors() {
                        return Err(format!("picture {} is damaged", self.frames));
                    }
                    self.size = (picture.width(), picture.height());
                    self.content = self.content || is_bright(&picture);
                    (picture.timestamp(), 0.0)
                }
                Decoder::Audio(d) => {
                    if !got(d.receive_frame(&mut sound))? {
                        return Ok(());
                    }
                    self.content = self.content || is_loud(&sound);
                    let seconds = sound.samples() as f64 / f64::from(sound.rate().max(1));
                    (sound.timestamp(), seconds)
                }
            };
            self.last = pts.map_or(self.end, |p| p as f64 * self.tick);
            if self.frames == 0 {
                self.first = self.last;
            }
            self.end = self.last + seconds;
            self.frames += 1;
        }
    }
}

/// Decode all of `path` and check it. It must be at least `min_seconds` long.
pub fn check(path: &Path, min_seconds: u32) -> FileCheck {
    let mut out = FileCheck::default();
    if let Err(e) = inspect(path, min_seconds, &mut out) {
        out.failed.push(e);
    }
    out
}

fn inspect(path: &Path, min_seconds: u32, out: &mut FileCheck) -> Result<(), String> {
    init().map_err(|e| e.to_string())?;
    let mut ictx = open_local(path).map_err(|e| format!("it does not open: {e}"))?;
    // Only a saved clip has the tag. It is the version of the daemon that runs.
    let own = env!("CARGO_PKG_VERSION");
    if let Some(v) = ictx.metadata().get("nyxov_version").filter(|v| *v != own) {
        out.failed.push(format!(
            "the running Nyxov is version {v}, this test is version {own}: restart Nyxov"
        ));
    }
    let mut tracks: Vec<Option<Track>> = Vec::new();
    let mut coded = (0, 0);
    let mut crop = None;
    let (mut video, mut sounds) = (None, 0);
    for s in ictx.streams() {
        let par = s.parameters();
        let dec = match par.medium() {
            media::Type::Video if video.is_none() => {
                video = Some(s.index());
                crop = Some(Crop::from_parameters(&par));
                // SAFETY: `par` holds valid `AVCodecParameters`.
                coded = unsafe {
                    let p = par.as_ptr();
                    ((*p).width as u32, (*p).height as u32)
                };
                open_video_decoder(&s, &[], None).map(|(d, _)| Decoder::Video(d))
            }
            media::Type::Audio => {
                sounds += 1;
                if stream_title(&s.metadata()).is_none() {
                    out.failed.push(format!("sound track {sounds} has no name"));
                }
                codec::context::Context::from_parameters(par).and_then(|c| {
                    let mut d = c.decoder();
                    d.set_packet_time_base(s.time_base());
                    d.audio().map(Decoder::Audio)
                })
            }
            _ => {
                tracks.push(None);
                continue;
            }
        };
        let dec = dec.map_err(|e| format!("no decoder for track {}: {e}", s.index() + 1))?;
        tracks.push(Some(Track::new(dec, f64::from(s.time_base()))));
    }
    let video = video.ok_or("it has no picture")?;
    if sounds == 0 {
        out.failed.push("it has no sound track".into());
    }

    let mut packet = ff::Packet::empty();
    loop {
        match packet.read(&mut ictx) {
            Ok(()) => {}
            Err(ff::Error::Eof) => break,
            Err(e) => return Err(format!("it cannot be read to its end: {e}")),
        }
        if let Some(Some(t)) = tracks.get_mut(packet.stream()) {
            t.decode(Some(&packet))?;
        }
    }
    for t in tracks.iter_mut().flatten() {
        t.decode(None)?;
    }

    let picture = tracks[video].take().ok_or("it has no picture")?;
    if picture.frames < 2 {
        return Err(format!("it has only {} pictures", picture.frames));
    }
    let fps = f64::from(picture.frames - 1) / (picture.last - picture.first).max(1e-3);
    let picture_end = picture.last + 1.0 / fps;
    // The track of an app that went quiet may end early, the newest may not.
    let heard: Vec<Track> = tracks.into_iter().flatten().collect();
    let sound_end = heard.iter().map(|t| t.end).reduce(f64::max);
    let end = sound_end.unwrap_or(0.0).max(picture_end);
    let first = heard.iter().filter(|t| t.frames > 0).map(|t| t.first);
    let seconds = end - first.fold(picture.first, f64::min);
    // A decoder that does not know the crop of the file gives the coded size.
    let (w, h) = (crop.filter(|_| picture.size == coded))
        .and_then(|c| c.apply_to(coded.0, coded.1))
        .unwrap_or(picture.size);
    let s = if sounds == 1 { "" } else { "s" };
    out.summary = format!("{seconds:.1} s, {w}x{h} {fps:.0} fps, {sounds} sound track{s}");

    if let Some(e) = sound_end.filter(|e| (e - picture_end).abs() > MAX_END_GAP) {
        out.failed.push(format!(
            "the sound ends at {e:.2} s and the picture at {picture_end:.2} s"
        ));
    }
    let header = ictx.duration() as f64 / f64::from(ff::ffi::AV_TIME_BASE);
    if end + MAX_MISSING < header {
        out.failed.push(format!(
            "it ends at {end:.1} s, but should be {header:.1} s long"
        ));
    }
    if seconds < f64::from(min_seconds) {
        out.failed.push(format!(
            "it is {seconds:.1} s long, not at least {min_seconds} s"
        ));
    }
    if !picture.content {
        out.notes
            .push("the picture is black. Normal only if your screen was black".into());
    }
    if sounds > 0 && !heard.iter().any(|t| t.content) {
        out.notes
            .push("there is no sound in it. Normal if nothing played".into());
    }
    Ok(())
}
