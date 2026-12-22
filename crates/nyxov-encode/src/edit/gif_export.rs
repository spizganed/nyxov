//! GIF export: the video of an edit without sound, as a looping GIF.
//!
//! `VideoPipe` decodes, cuts and applies the effects as for any export.
//! `GifSink` takes its RGBA frames in place of an encoder. Each GIF frame
//! has its own palette and paints only the pixels that changed, so a still
//! area does not flicker and costs almost no bytes.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};

use color_quant::NeuQuant;
use ff::frame;

use super::*;
use crate::shrink::{ENC_TB, Sink};

/// Size and frame rate of a GIF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GifOptions {
    /// Width in pixels. A smaller picture keeps its size.
    pub width: u32,
    pub fps: u32,
}

impl Default for GifOptions {
    fn default() -> Self {
        Self {
            width: 480,
            fps: 15,
        }
    }
}

/// A pixel keeps its colour on screen until a channel moves by more than
/// this: video noise would repaint the whole picture in each frame.
const KEEP: u8 = 6;
/// Colours of one frame. The 256th palette entry is the transparent one.
const COLORS: usize = 255;
/// A frame this much (in `ENC_TB`, 2 ms) before its slot is on time:
/// container times are rounded to 1 ms.
const EARLY: i64 = 180;

/// Frames of a GIF of `total_ns`. The last one shows for at least half of
/// its slot: browsers slow down a delay below 2/100 s.
fn frame_count(total_ns: i64, fps: u32) -> u32 {
    ((total_ns as f64 * f64::from(fps) / 1e9).round() as u32).max(1)
}

/// Start of frame `n` in 1/100 s. A delay is the difference of two starts,
/// so the rounding does not add up.
fn start_cs(n: u32, fps: u32) -> u32 {
    (n * 100 + fps / 2) / fps
}

/// The output size of a `w` x `h` picture.
fn gif_size((w, h): (u32, u32), width: u32) -> (u32, u32) {
    let width = width.min(w).max(1);
    let height = (u64::from(h) * u64::from(width) + u64::from(w) / 2) / u64::from(w);
    (width, (height as u32).max(1))
}

fn gif_error(e: gif::EncodingError) -> EncodeError {
    EncodeError::Io(match e {
        gif::EncodingError::Io(e) => e,
        e => io::Error::other(e),
    })
}

/// Writes the frames of `VideoPipe` to a GIF.
pub(crate) struct GifSink {
    /// `None` after `finish`.
    out: Option<gif::Encoder<BufWriter<File>>>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    fps: u32,
    frames: u32,
    total_cs: u32,
    /// The next frame slot to fill.
    next: u32,
    /// The colour each pixel had when it was painted last (RGBA).
    shown: Vec<u8>,
    /// The last frame with its slot. Its delay is known at the next one.
    pending: Option<(u32, gif::Frame<'static>)>,
}

impl GifSink {
    fn create(
        path: &Path,
        (width, height): (u32, u32),
        fps: u32,
        total_ns: i64,
    ) -> Result<Self, EncodeError> {
        let side = |n: u32| {
            u16::try_from(n).map_err(|_| EncodeError::BadFrame(format!("{n} px is too big")))
        };
        let file = BufWriter::new(File::create(path).map_err(EncodeError::Io)?);
        let mut out =
            gif::Encoder::new(file, side(width)?, side(height)?, &[]).map_err(gif_error)?;
        out.set_repeat(gif::Repeat::Infinite).map_err(gif_error)?;
        Ok(Self {
            out: Some(out),
            width,
            height,
            fps,
            frames: frame_count(total_ns, fps),
            total_cs: (total_ns as f64 / 1e7).round() as u32,
            next: 0,
            shown: Vec::new(),
            pending: None,
        })
    }

    /// The slot of a frame at `pts` (`ENC_TB`), or `None` when it is not
    /// needed. The first frame always opens the GIF.
    fn slot(&self, pts: i64) -> Option<u32> {
        if self.next == 0 {
            return Some(0);
        }
        let n = (pts + EARLY) * i64::from(self.fps) / i64::from(ENC_TB.denominator());
        u32::try_from(n)
            .ok()
            .filter(|n| (self.next..self.frames).contains(n))
    }

    pub(crate) fn wants(&self, pts: i64) -> bool {
        self.slot(pts).is_some()
    }

    /// Add an RGBA frame of the GIF size.
    pub(crate) fn push(&mut self, f: &frame::Video) -> Result<(), EncodeError> {
        let Some(slot) = self.slot(f.pts().unwrap_or(0)) else {
            return Ok(());
        };
        self.next = slot + 1;
        let row = self.width as usize * 4;
        let first = self.shown.is_empty();
        self.shown.resize(row * self.height as usize, 0);
        let mut painted = Vec::with_capacity(self.shown.len() / 4);
        let mut changed = Vec::new();
        for (new, old) in f
            .data(0)
            .chunks(f.stride(0))
            .zip(self.shown.chunks_exact_mut(row))
        {
            for (new, old) in new
                .as_chunks::<4>()
                .0
                .iter()
                .zip(old.as_chunks_mut::<4>().0)
            {
                let paint = first || (0..3).any(|c| new[c].abs_diff(old[c]) > KEEP);
                painted.push(paint);
                if paint {
                    old.copy_from_slice(new);
                    changed.extend_from_slice(new);
                }
            }
        }
        // Nothing changed: the last frame stays for longer.
        if changed.is_empty() {
            return Ok(());
        }
        let (mut palette, colors) = quantize(&changed);
        let transparent = (palette.len() / 3) as u8;
        palette.extend([0; 3]);
        let mut colors = colors.into_iter();
        let pixels: Vec<u8> = painted
            .iter()
            .map(|paint| {
                paint
                    .then(|| colors.next())
                    .flatten()
                    .unwrap_or(transparent)
            })
            .collect();
        self.write_pending(start_cs(slot, self.fps))?;
        let frame = gif::Frame::from_palette_pixels(
            self.width as u16,
            self.height as u16,
            pixels,
            palette,
            Some(transparent),
        );
        self.pending = Some((slot, frame));
        Ok(())
    }

    /// Write the pending frame, shown until `end_cs`.
    fn write_pending(&mut self, end_cs: u32) -> Result<(), EncodeError> {
        if let (Some((slot, mut frame)), Some(out)) = (self.pending.take(), &mut self.out) {
            let delay = end_cs.saturating_sub(start_cs(slot, self.fps)).max(1);
            frame.delay = u16::try_from(delay).unwrap_or(u16::MAX);
            out.write_frame(&frame).map_err(gif_error)?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self) -> Result<(), EncodeError> {
        if self.pending.is_none() {
            return Err(EncodeError::Empty);
        }
        self.write_pending(self.total_cs)?;
        if let Some(out) = self.out.take() {
            let mut file = out.into_inner().map_err(gif_error)?;
            file.flush().map_err(EncodeError::Io)?;
        }
        Ok(())
    }
}

/// The palette (RGB, at most `COLORS`) of the RGBA `pixels` and the entry of
/// each pixel. Few colours stay exact.
fn quantize(pixels: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut exact: HashMap<&[u8], u8> = HashMap::new();
    let mut palette = Vec::new();
    let mut colors = Vec::with_capacity(pixels.len() / 4);
    for p in pixels.as_chunks::<4>().0 {
        let n = exact.len();
        let color = *exact.entry(p).or_insert(n as u8);
        if exact.len() > COLORS {
            // About 10 000 samples are enough to train the palette.
            let sample = (pixels.len() / 4 / 10_000).clamp(1, 10) as i32;
            let nq = NeuQuant::new(sample, COLORS, pixels);
            let colors = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| nq.index_of(p) as u8);
            return (nq.color_map_rgb(), colors.collect());
        }
        if exact.len() > n {
            palette.extend_from_slice(&p[..3]);
        }
        colors.push(color);
    }
    (palette, colors)
}

/// Write the kept `segments` of the video of `input` to `part`.
pub(super) fn run(
    input: &Path,
    part: &Path,
    segments: &[TrimSegment],
    opts: &ExportOptions,
    gif: GifOptions,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> Result<(), ExportError> {
    let mut ictx = crate::open_local(input)?;
    let st = ictx
        .streams()
        .best(media::Type::Video)
        .ok_or(EncodeError::Empty)?;
    let (video, tb) = (st.index(), st.time_base());
    let total_ns: i64 = segments.iter().map(TrimSegment::duration_ns).sum();
    let speed = f64::from(opts.effects.effective_speed());
    let sink = GifSink::create(
        part,
        gif_size(picture_size(&st, opts)?, gif.width),
        gif.fps.max(1),
        (total_ns as f64 / speed) as i64,
    )?;
    let first = segments[0];
    let mut pipe = VideoPipe::open(
        &st,
        Sink::Gif(Box::new(sink)),
        None,
        Pixel::RGBA,
        Crop::from_parameters(&st.parameters()),
        first.start_ns,
        Some((0, first.duration_ns())),
        0,
    )?;
    pipe.set_effects(opts.effects.clone());

    let kept: Vec<bool> = ictx.streams().map(|s| s.index() == video).collect();
    let mut prog = Progress {
        cb: progress,
        last: -1,
        end_ns: Some(total_ns),
    };
    let mut offset_ns = 0;
    for (ix, seg) in segments.iter().enumerate() {
        if ix > 0 {
            let st = ictx.stream(video).ok_or(EncodeError::Empty)?;
            pipe.begin_segment(&st, seg.start_ns, seg.end_ns, offset_ns)?;
        }
        if seg.start_ns > 0 || ix > 0 {
            let ts = seg.start_ns / 1000;
            ictx.seek(ts, ..ts)?;
        }
        let mut select = Selector::exact((seg.start_ns, seg.end_ns), video, &kept);
        for (ist, pkt) in ictx.packets() {
            if cancel.load(Ordering::Relaxed) {
                return Err(ExportError::Cancelled);
            }
            let pts_ns = pkt.pts().map(|t| to_ns(t, tb));
            let dts_ns = pkt.dts().map(|t| to_ns(t, tb));
            match select.pick(ist.index(), pkt.is_key(), pts_ns, dts_ns) {
                Pick::Write => {}
                Pick::Stop => break,
                Pick::Skip | Pick::Hold | Pick::NoStart => continue,
            }
            pipe.send(&pkt, &mut None)?;
            if let Some(t) = pts_ns.or(dts_ns) {
                prog.at(
                    0,
                    offset_ns + (t - seg.start_ns).clamp(0, seg.duration_ns()),
                );
            }
        }
        pipe.end_segment(&mut None)?;
        offset_ns += seg.duration_ns();
    }
    pipe.finish_encoder(&mut None)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `w` x 4 frame of one colour with one red column at `x`.
    fn picture(w: u32, x: usize, pts: i64) -> frame::Video {
        let mut f = frame::Video::new(Pixel::RGBA, w, 4);
        let stride = f.stride(0);
        for row in f.data_mut(0).chunks_mut(stride) {
            for (n, p) in row[..w as usize * 4]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .enumerate()
            {
                p.copy_from_slice(if n == x {
                    &[220, 0, 0, 255]
                } else {
                    &[10, 20, 30, 255]
                });
            }
        }
        f.set_pts(Some(pts));
        f
    }

    /// `(delay, RGBA canvas)` of each frame.
    fn decode(path: &Path) -> Vec<(u16, Vec<u8>)> {
        let mut o = gif::DecodeOptions::new();
        o.set_color_output(gif::ColorOutput::RGBA);
        let mut d = o.read_info(File::open(path).unwrap()).unwrap();
        assert_eq!(d.repeat(), gif::Repeat::Infinite);
        let mut canvas = vec![0; usize::from(d.width()) * usize::from(d.height()) * 4];
        let mut all = Vec::new();
        while let Some(f) = d.read_next_frame().unwrap() {
            for (new, old) in f
                .buffer
                .as_chunks::<4>()
                .0
                .iter()
                .zip(canvas.as_chunks_mut::<4>().0)
            {
                if new[3] != 0 {
                    old.copy_from_slice(new);
                }
            }
            all.push((f.delay, canvas.clone()));
        }
        all
    }

    #[test]
    fn frame_count_follows_rate_and_length() {
        let s = 1_000_000_000;
        assert_eq!(frame_count(10 * s, 15), 150);
        // 10 s at half and at double speed.
        assert_eq!(frame_count(20 * s, 15), 300);
        assert_eq!(frame_count(5 * s, 25), 125);
        assert_eq!(frame_count(1, 10), 1);
    }

    #[test]
    fn delays_add_up_and_stay_even() {
        for fps in [10, 15, 25] {
            let delays: Vec<u32> = (0..fps * 15)
                .map(|n| start_cs(n + 1, fps) - start_cs(n, fps))
                .collect();
            assert_eq!(delays.iter().sum::<u32>(), 1500, "{fps} fps");
            let (min, max) = (delays.iter().min().unwrap(), delays.iter().max().unwrap());
            assert!(max - min <= 1, "{fps} fps: {min}..{max}");
        }
    }

    #[test]
    fn size_keeps_the_shape_and_never_grows() {
        assert_eq!(gif_size((1920, 1080), 480), (480, 270));
        assert_eq!(gif_size((320, 180), 480), (320, 180));
        assert_eq!(gif_size((4000, 2), 320), (320, 1));
    }

    #[test]
    fn many_colours_fit_the_palette() {
        let pixels: Vec<u8> = (0..20_000u32)
            .flat_map(|n| [(n % 256) as u8, (n / 256) as u8, (n % 97) as u8, 255])
            .collect();
        let (palette, colors) = quantize(&pixels);
        assert_eq!(palette.len(), COLORS * 3);
        assert_eq!(colors.len(), 20_000);
        assert!(colors.iter().all(|c| usize::from(*c) < COLORS));
    }

    #[test]
    fn a_gif_decodes_with_the_same_pictures_and_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.gif");
        // 1 s of 60 fps source: the red column moves each 1/4 s.
        let mut sink = GifSink::create(&path, (8, 4), 15, 1_000_000_000).unwrap();
        let mut wanted = 0;
        for n in 0..60 {
            let pts = n * 1500;
            wanted += usize::from(sink.wants(pts));
            sink.push(&picture(8, n as usize / 15, pts)).unwrap();
        }
        sink.finish().unwrap();
        assert_eq!(wanted, 15);
        let frames = decode(&path);
        // Equal frames join: one for each place of the column.
        assert_eq!(frames.len(), 4);
        assert_eq!(frames.iter().map(|f| u32::from(f.0)).sum::<u32>(), 100);
        for (x, (_, canvas)) in frames.iter().enumerate() {
            for (n, p) in canvas[..32].as_chunks::<4>().0.iter().enumerate() {
                let want: &[u8] = if n == x {
                    &[220, 0, 0, 255]
                } else {
                    &[10, 20, 30, 255]
                };
                assert_eq!(p, want, "frame {x}, pixel {n}");
            }
        }
    }
}
