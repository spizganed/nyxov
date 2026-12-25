//! Editor rules without UI: the trim range, handle picking,
//! the size estimate, the Save rules, the output name and the error text.
//! The stage uses them; unit tests cover them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::i18n::{t, tf};
use nyxov_core::effects::{
    CensorRegion, CensorStyle, CropRect, MAX_SPEED, MIN_SPEED, VideoEffects,
};
use nyxov_core::ipc::{ShrinkEdit, ShrinkFormat};
use nyxov_encode::{Container, ExportOptions, TrackEdit, TrimSegment};

/// Preset playback speed multipliers shown in the transport bar.
pub const SPEED_PRESETS: [f32; 6] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0];
/// Preset RGB swatch colors for Color and Tape censor boxes.
pub const CENSOR_SWATCHES: [u32; 6] = [
    0x000000, // black
    0xDC2626, // red (default tape)
    0xFFFFFF, // white
    0x2563EB, // blue
    0x16A34A, // green
    0xEAB308, // yellow
];
/// Minimum normalized width/height for censor and crop rectangles.
pub const MIN_EFFECT_SIZE: f32 = 0.05;

/// Default duration for a newly inserted censor box.
pub const DEFAULT_CENSOR_LEN: Duration = Duration::from_secs(3);

pub use nyxov_core::i18n::parse_hex_rgb;

/// Format `0xRRGGBB` as `#RRGGBB` uppercase hex.
pub fn format_hex_rgb(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0xFFFFFF)
}

/// True when `rgb` is light enough that dark text reads better on top of it.
pub fn is_light_rgb(rgb: u32) -> bool {
    let r = ((rgb >> 16) & 0xFF) as f32;
    let g = ((rgb >> 8) & 0xFF) as f32;
    let b = (rgb & 0xFF) as f32;
    (0.299 * r + 0.587 * g + 0.114 * b) > 150.0
}

/// Which part of a normalized box (censor or crop) is being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RectHandle {
    Move,
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl RectHandle {
    /// The grips around a box.
    pub const GRIPS: [Self; 8] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
    ];

    /// The sides it moves: left, top, right, bottom.
    pub fn sides(self) -> (bool, bool, bool, bool) {
        use RectHandle::*;
        (
            matches!(self, TopLeft | Left | BottomLeft),
            matches!(self, TopLeft | Top | TopRight),
            matches!(self, TopRight | Right | BottomRight),
            matches!(self, BottomLeft | Bottom | BottomRight),
        )
    }
}

/// Apply a normalized pointer delta `(dx, dy)` to `orig = (x, y, w, h)`,
/// clamped to `0.0..=1.0` with minimum dimension `min_size`.
pub fn apply_rect_drag(
    orig: (f32, f32, f32, f32),
    handle: RectHandle,
    dx: f32,
    dy: f32,
    min_size: f32,
) -> (f32, f32, f32, f32) {
    let (ox, oy, ow, oh) = orig;
    let min_s = min_size.clamp(0.01, 1.0);
    if handle == RectHandle::Move {
        let x = (ox + dx).clamp(0.0, (1.0 - ow).max(0.0));
        let y = (oy + dy).clamp(0.0, (1.0 - oh).max(0.0));
        return (x, y, ow, oh);
    }
    let (left, top, right, bottom) = handle.sides();
    let axis = |from: f32, len: f32, d: f32, low: bool, high: bool| {
        let end = (from + len).clamp(min_s, 1.0);
        if low {
            let start = (from + d).clamp(0.0, end - min_s);
            (start, end - start)
        } else if high {
            let start = from.clamp(0.0, 1.0 - min_s);
            (start, (end + d).clamp(start + min_s, 1.0) - start)
        } else {
            (from, len)
        }
    };
    let (x, w) = axis(ox, ow, dx, left, right);
    let (y, h) = axis(oy, oh, dy, top, bottom);
    (x, y, w, h)
}

/// Like [`apply_rect_drag`], but `orig` stays in `room` (the crop), where it
/// can be seen. A part of it that is outside at the start can stay there, so
/// a press never makes the box jump.
pub fn apply_room_drag(
    orig: (f32, f32, f32, f32),
    handle: RectHandle,
    dx: f32,
    dy: f32,
    min_size: f32,
    room: CropRect,
) -> (f32, f32, f32, f32) {
    let (left, top) = (room.x.min(orig.0), room.y.min(orig.1));
    let w = (room.x + room.w).max(orig.0 + orig.2) - left;
    let h = (room.y + room.h).max(orig.1 + orig.3) - top;
    let inner = (
        (orig.0 - left) / w,
        (orig.1 - top) / h,
        orig.2 / w,
        orig.3 / h,
    );
    // One least size for both axes: the larger one holds for each.
    let least = (min_size / w.min(h)).min(1.0);
    let r = apply_rect_drag(inner, handle, dx / w, dy / h, least);
    (left + r.0 * w, top + r.1 * h, r.2 * w, r.3 * h)
}

/// A box for the whole picture at the same place of `room` (the crop).
pub fn into_room(rect: (f32, f32, f32, f32), room: CropRect) -> (f32, f32, f32, f32) {
    let w = (rect.2 * room.w).max(MIN_EFFECT_SIZE).min(room.w);
    let h = (rect.3 * room.h).max(MIN_EFFECT_SIZE).min(room.h);
    let x = room.x + (rect.0 * room.w).min(room.w - w).max(0.0);
    let y = room.y + (rect.1 * room.h).min(room.h - h).max(0.0);
    (x, y, w, h)
}

/// Like [`apply_rect_drag`], and the box keeps `shape` (its normalized width
/// divided by its height). The side or the corner across the grip stays.
pub fn apply_shape_drag(
    orig: (f32, f32, f32, f32),
    handle: RectHandle,
    dx: f32,
    dy: f32,
    min_size: f32,
    shape: f32,
) -> (f32, f32, f32, f32) {
    let free = apply_rect_drag(orig, handle, dx, dy, min_size);
    if handle == RectHandle::Move {
        return free;
    }
    let (ox, oy, ow, oh) = orig;
    let (left, top, right, bottom) = handle.sides();
    let (across, down) = (left || right, top || bottom);
    // The axis that the pointer moved more decides.
    let by_width = across && (!down || (free.2 - ow).abs() >= (free.3 - oh).abs() * shape);
    let want = if by_width { free.2 } else { free.3 * shape };
    // The room from the part that stays.
    let room = |from: f32, len: f32, low: bool, high: bool| {
        if low {
            from + len
        } else if high {
            1.0 - from
        } else {
            let middle = from + len / 2.0;
            2.0 * middle.min(1.0 - middle)
        }
    };
    let w = want
        .max(min_size)
        .max(min_size * shape)
        .min(room(ox, ow, left, right))
        .min(room(oy, oh, top, bottom) * shape);
    let h = w / shape;
    let place = |from: f32, old: f32, new: f32, low: bool, high: bool| {
        let at = if low {
            from + old - new
        } else if high {
            from
        } else {
            from + (old - new) / 2.0
        };
        at.clamp(0.0, (1.0 - new).max(0.0))
    };
    (
        place(ox, ow, w, left, right),
        place(oy, oh, h, top, bottom),
        w,
        h,
    )
}

/// The shapes a crop can keep, as width and height.
pub const CROP_SHAPES: [(u32, u32); 4] = [(16, 9), (9, 16), (1, 1), (4, 5)];

/// The normalized width divided by the height of a crop with the pixel shape
/// `(w, h)` in a video of `video` pixels.
pub fn crop_shape_ratio((w, h): (u32, u32), video: (u32, u32)) -> f32 {
    (w as f32 / h as f32) * (video.1.max(1) as f32 / video.0.max(1) as f32)
}

/// The largest crop of `shape` (normalized width by height), as near to the
/// middle of `around` as it fits.
pub fn largest_crop(shape: f32, around: Option<CropRect>) -> CropRect {
    let (w, h) = (shape.min(1.0), (1.0 / shape).min(1.0));
    let (cx, cy) = around.map_or((0.5, 0.5), |c| (c.x + c.w / 2.0, c.y + c.h / 2.0));
    CropRect {
        x: (cx - w / 2.0).clamp(0.0, 1.0 - w),
        y: (cy - h / 2.0).clamp(0.0, 1.0 - h),
        w,
        h,
    }
}

/// The most rows that censor boxes take over the timeline.
const CENSOR_ROWS: usize = 3;

/// The timeline row of each censor box, and the number of rows: boxes whose
/// times overlap get different rows while there are any.
pub fn censor_rows(boxes: &[CensorRegion]) -> (Vec<usize>, usize) {
    let mut rows: Vec<usize> = Vec::with_capacity(boxes.len());
    for (ix, c) in boxes.iter().enumerate() {
        let taken = |row: usize| {
            (rows.iter().zip(boxes))
                .any(|(r, b)| *r == row && b.start_ns < c.end_ns && c.start_ns < b.end_ns)
        };
        let row = (0..CENSOR_ROWS).find(|row| !taken(*row));
        rows.push(row.unwrap_or(ix % CENSOR_ROWS));
    }
    let count = rows.iter().max().map_or(0, |last| last + 1);
    (rows, count)
}

/// Shortest time of a censor box.
pub const MIN_CENSOR_LEN: Duration = Duration::from_millis(100);

/// Move one end of the time of a censor box to `to`. When it passes the other
/// end, the box keeps its length and moves along.
pub fn set_censor_end(c: &mut CensorRegion, start: bool, to: Duration, duration: Duration) {
    let ns = |d: Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
    let (to, end, least) = (ns(to.min(duration)), ns(duration), ns(MIN_CENSOR_LEN));
    let len = (c.end_ns - c.start_ns).max(least);
    if start {
        c.start_ns = to.min(end - least).max(0);
        if c.end_ns < c.start_ns + least {
            c.end_ns = (c.start_ns + len).min(end);
        }
    } else {
        c.end_ns = to.max(least).min(end);
        if c.start_ns > c.end_ns - least {
            c.start_ns = (c.end_ns - len).max(0);
        }
    }
}

/// Build a default censor box centered at `(0.35, 0.35, 0.30, 0.20)` starting at
/// `playhead` and lasting up to 3 seconds (clamped to `duration`).
pub fn new_censor_at(playhead: Duration, duration: Duration) -> CensorRegion {
    let start = playhead.min(duration);
    let end = start.saturating_add(DEFAULT_CENSOR_LEN).min(duration);
    let to_ns = |d: Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
    CensorRegion {
        x: 0.35,
        y: 0.35,
        w: 0.30,
        h: 0.20,
        start_ns: to_ns(start),
        end_ns: to_ns(end),
        style: CensorStyle::Blur,
    }
}

/// Clamp a speed multiplier to the supported finite range.
pub fn clamp_speed(speed: f32) -> f32 {
    if speed.is_finite() {
        speed.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        1.0
    }
}

/// Default initial crop rectangle when entering crop edit mode with no crop set.
pub const DEFAULT_CROP: CropRect = CropRect {
    x: 0.1,
    y: 0.1,
    w: 0.8,
    h: 0.8,
};

/// Format a speed preset concisely (`0.25x`, `0.5x`, `1x`, `1.5x`, `2x`).
pub fn format_speed(speed: f32) -> String {
    let s = clamp_speed(speed);
    if (s - s.round()).abs() < 1e-3 {
        format!("{}x", s.round() as i32)
    } else if ((s * 10.0) - (s * 10.0).round()).abs() < 1e-3 {
        format!("{:.1}x", s)
    } else {
        format!("{:.2}x", s)
    }
}

/// Gain range of the volume slider: 0 to 200 %.
pub const MAX_GAIN: f32 = 2.0;
/// Bitrate that the estimate uses for an audio track whose file does not
/// say (the daemon writes Opus at 128 kbit/s).
pub const FALLBACK_AUDIO_BPS: u64 = 128_000;
/// Smallest kept part produced by splitting a segment at the playhead.
pub const MIN_SPLIT_PART: Duration = Duration::from_millis(50);

/// One kept segment `[start, end)` on the clip timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentRange {
    pub start: Duration,
    pub end: Duration,
}

impl SegmentRange {
    pub const fn new(start: Duration, end: Duration) -> Self {
        Self { start, end }
    }

    pub fn length(self) -> Duration {
        self.end.saturating_sub(self.start)
    }
}

/// The kept segment(s) on the clip timeline. Always contains at least one
/// segment; segments are sorted, non-overlapping and clamped to `0..=duration`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trim {
    duration: Duration,
    segments: Vec<SegmentRange>,
    /// Index of the active segment edited by the In/Out handles.
    active: usize,
}

/// A trim handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    In,
    Out,
}

/// What a press on the timeline strip drags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragMode {
    /// One edge of the active segment.
    Handle(Handle),
    /// The whole segment `ix`: its length stays.
    MoveSegment(usize),
    /// The time of the censor box `ix`: one end, or all of it.
    Censor(usize, Option<Handle>),
    /// The playhead.
    Scrub,
}

impl Trim {
    /// The whole clip.
    pub fn new(duration: Duration) -> Self {
        Self {
            duration,
            segments: vec![SegmentRange::new(Duration::ZERO, duration)],
            active: 0,
        }
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn segments(&self) -> &[SegmentRange] {
        &self.segments
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn select_segment(&mut self, ix: usize) {
        if ix < self.segments.len() {
            self.active = ix;
        }
    }

    /// Index of the segment containing `t`, if any.
    pub fn segment_at(&self, t: Duration) -> Option<usize> {
        self.segments
            .iter()
            .position(|s| t >= s.start && t <= s.end)
    }

    pub fn start(&self) -> Duration {
        self.segments[self.active].start
    }

    pub fn end(&self) -> Duration {
        self.segments[self.active].end
    }

    /// End of the last kept segment.
    pub fn end_max(&self) -> Duration {
        self.segments.last().map_or(self.duration, |s| s.end)
    }

    /// Total output length across all kept segments.
    pub fn length(&self) -> Duration {
        self.segments
            .iter()
            .fold(Duration::ZERO, |acc, s| acc + s.length())
    }

    /// True if any kept segment has zero length.
    pub fn has_empty_segment(&self) -> bool {
        self.segments.iter().any(|s| s.length().is_zero())
    }

    /// True if the trim is a single segment covering the whole clip.
    pub fn is_full(&self) -> bool {
        self.segments.len() == 1
            && self.segments[0].start.is_zero()
            && self.segments[0].end == self.duration
    }

    fn active_bounds(&self) -> (Duration, Duration) {
        let lo = if self.active > 0 {
            self.segments[self.active - 1].end
        } else {
            Duration::ZERO
        };
        let hi = if self.active + 1 < self.segments.len() {
            self.segments[self.active + 1].start
        } else {
            self.duration
        };
        (lo, hi)
    }

    /// Set In of the active segment. It stops at the previous segment's Out
    /// and this segment's Out.
    pub fn set_start(&mut self, t: Duration) {
        let (lo, _) = self.active_bounds();
        let seg = &mut self.segments[self.active];
        seg.start = t.clamp(lo, seg.end);
    }

    /// Set Out of the active segment. It stops at this segment's In and at
    /// the next segment's In (or the clip end).
    pub fn set_end(&mut self, t: Duration) {
        let (_, hi) = self.active_bounds();
        let seg = &mut self.segments[self.active];
        seg.end = t.clamp(seg.start, hi);
    }

    /// The I key: In at `t`. An In at or after Out moves Out to the upper
    /// bound first, so the segment is never empty.
    pub fn mark_in(&mut self, t: Duration) {
        let (lo, hi) = self.active_bounds();
        let t = t.clamp(lo, hi);
        if t >= self.segments[self.active].end {
            self.segments[self.active].end = hi;
        }
        self.set_start(t);
    }

    /// The O key: Out at `t`. An Out at or before In moves In to the lower
    /// bound first.
    pub fn mark_out(&mut self, t: Duration) {
        let (lo, hi) = self.active_bounds();
        let t = t.clamp(lo, hi);
        if t <= self.segments[self.active].start {
            self.segments[self.active].start = lo;
        }
        self.set_end(t);
    }

    /// True if `t` lies strictly inside a kept segment with enough room on
    /// both sides to split it into two segments.
    pub fn can_split_at(&self, t: Duration) -> bool {
        self.segments.iter().any(|s| {
            t >= s.start.saturating_add(MIN_SPLIT_PART) && t.saturating_add(MIN_SPLIT_PART) <= s.end
        })
    }

    /// Split the kept segment containing `t` into `[start, t)` and `[t, end)`.
    /// Selects the new right segment as active. Returns `false` if `t` cannot
    /// split any segment.
    pub fn split_at(&mut self, t: Duration) -> bool {
        let Some(ix) = self.segments.iter().position(|s| {
            t >= s.start.saturating_add(MIN_SPLIT_PART) && t.saturating_add(MIN_SPLIT_PART) <= s.end
        }) else {
            return false;
        };
        let orig = self.segments[ix];
        self.segments[ix].end = t;
        self.segments.insert(ix + 1, SegmentRange::new(t, orig.end));
        self.active = ix + 1;
        true
    }

    /// Segment `ix` can slide: it does not fill all the room between its
    /// neighbours (or the clip ends).
    pub fn can_move(&self, ix: usize) -> bool {
        let Some(seg) = self.segments.get(ix) else {
            return false;
        };
        let (lo, hi) = self.room(ix);
        seg.start > lo || seg.end < hi
    }

    /// The free span around segment `ix`: from the previous Out (or 0) to
    /// the next In (or the clip end).
    fn room(&self, ix: usize) -> (Duration, Duration) {
        let lo = ix
            .checked_sub(1)
            .and_then(|p| self.segments.get(p))
            .map_or(Duration::ZERO, |s| s.end);
        let hi = self.segments.get(ix + 1).map_or(self.duration, |s| s.start);
        (lo, hi)
    }

    /// Slide segment `ix` so that it starts at `start`. Its length stays;
    /// it stops at the neighbours and the clip ends. Returns the new start.
    pub fn move_segment(&mut self, ix: usize, start: Duration) -> Option<Duration> {
        let (lo, hi) = self.room(ix);
        let seg = self.segments.get_mut(ix)?;
        let len = seg.length();
        let start = start.clamp(lo, hi.saturating_sub(len).max(lo));
        *seg = SegmentRange::new(start, start + len);
        Some(start)
    }

    /// Remove segment `ix` when 2+ segments exist.
    pub fn remove_segment(&mut self, ix: usize) -> bool {
        if self.segments.len() <= 1 || ix >= self.segments.len() {
            return false;
        }
        self.segments.remove(ix);
        if self.active >= self.segments.len() {
            self.active = self.segments.len() - 1;
        }
        true
    }

    /// Reset to a single segment covering the entire clip.
    pub fn reset(&mut self) {
        self.segments.clear();
        self.segments
            .push(SegmentRange::new(Duration::ZERO, self.duration));
        self.active = 0;
    }

    pub fn set(&mut self, handle: Handle, t: Duration) {
        match handle {
            Handle::In => self.set_start(t),
            Handle::Out => self.set_end(t),
        }
    }

    pub fn get(&self, handle: Handle) -> Duration {
        match handle {
            Handle::In => self.start(),
            Handle::Out => self.end(),
        }
    }

    /// Active segment as a fraction of the clip, for drawing handles.
    pub fn fractions(&self) -> (f32, f32) {
        self.segment_fractions(self.active)
    }

    /// Segment `ix` as a fraction of the clip, for drawing.
    pub fn segment_fractions(&self, ix: usize) -> (f32, f32) {
        let seg = self.segments[ix];
        (
            fraction(seg.start, self.duration),
            fraction(seg.end, self.duration),
        )
    }

    /// Where playback goes from `now`: inside any kept segment it stays; in a
    /// gap it jumps to the next segment's start; at or after the last Out it
    /// wraps to the first segment's start.
    pub fn wrap(&self, now: Duration) -> Duration {
        if self.segments.iter().any(|s| now >= s.start && now < s.end) {
            return now;
        }
        if let Some(next) = self.segments.iter().find(|s| s.start > now) {
            return next.start;
        }
        self.segments[0].start
    }
}

/// `t / total`, 0 for an empty total.
pub fn fraction(t: Duration, total: Duration) -> f32 {
    if total.is_zero() {
        0.0
    } else {
        (t.as_secs_f64() / total.as_secs_f64()).clamp(0.0, 1.0) as f32
    }
}

/// The handle that a press at `at` (fraction of the timeline) grabs: the
/// nearer one within `tolerance`. When both are at the same place, a press
/// on the right side takes Out and on the left side takes In, so both stay
/// movable.
pub fn pick_handle(trim: &Trim, at: f32, tolerance: f32) -> Option<Handle> {
    let (a, b) = trim.fractions();
    let (da, db) = ((at - a).abs(), (at - b).abs());
    if da > tolerance && db > tolerance {
        return None;
    }
    if (a - b).abs() < f32::EPSILON {
        return Some(if at >= b { Handle::Out } else { Handle::In });
    }
    Some(if da <= db { Handle::In } else { Handle::Out })
}

/// One step of the arrow keys. `frame` is a fine step.
pub fn step(now: Duration, back: bool, by: Duration, duration: Duration) -> Duration {
    if back {
        now.saturating_sub(by)
    } else {
        (now + by).min(duration)
    }
}

/// The marker before or after `now`. One within `near` counts as the
/// marker at `now`, so the next press goes on from it.
pub fn marker_step(
    markers: &[Duration],
    now: Duration,
    back: bool,
    near: Duration,
) -> Option<Duration> {
    if back {
        markers.iter().rev().find(|m| **m + near < now).copied()
    } else {
        markers.iter().find(|m| **m > now + near).copied()
    }
}

/// What Save does with one audio track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackMix {
    pub muted: bool,
    /// Linear gain, 0 to `MAX_GAIN`.
    pub gain: f32,
}

impl Default for TrackMix {
    fn default() -> Self {
        Self {
            muted: false,
            gain: 1.0,
        }
    }
}

impl TrackMix {
    /// The gain that Save writes: 0 leaves the track out.
    pub fn output_gain(&self) -> f32 {
        if self.muted || self.gain <= 0.005 {
            0.0
        } else {
            self.gain
        }
    }

    pub fn is_changed(&self) -> bool {
        (self.output_gain() - 1.0).abs() > 0.005
    }
}

/// Estimated output size: the mean bitrate of the file times the output
/// length, without the tracks that Save leaves out.
pub fn estimate_bytes(
    file_bytes: u64,
    duration: Duration,
    length: Duration,
    dropped_audio_bps: u64,
) -> u64 {
    if duration.is_zero() {
        return 0;
    }
    let bps = file_bytes as f64 * 8.0 / duration.as_secs_f64();
    let kept = (bps - dropped_audio_bps as f64).max(0.0);
    (kept * length.as_secs_f64() / 8.0).round() as u64
}

/// Output container of Save, Export and Shrink. MKV and MP4 keep the
/// source video codec (stream copy where the cut allows; Shrink writes
/// H.264); WebM always encodes the video as AV1. The audio is one Opus mix.
/// GIF is for Export only: no sound, no Shrink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Mkv,
    Mp4,
    WebM,
    Gif,
}

impl Format {
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("mp4" | "mov") => Self::Mp4,
            Some("webm") => Self::WebM,
            _ => Self::Mkv,
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
            Self::WebM => "webm",
            Self::Gif => "gif",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mkv => "MKV",
            Self::Mp4 => "MP4",
            Self::WebM => "WebM",
            Self::Gif => "GIF",
        }
    }

    /// The container for `nyxov_encode::video_plan`. `None` for GIF.
    pub fn container(self) -> Option<Container> {
        match self {
            Self::Mkv => Some(Container::Mkv),
            Self::Mp4 => Some(Container::Mp4),
            Self::WebM => Some(Container::WebM),
            Self::Gif => None,
        }
    }

    /// The format of a Shrink job (`ShrinkEdit::format`). Shrink has no GIF
    /// and writes MP4 then.
    pub fn shrink(self) -> ShrinkFormat {
        match self {
            Self::Mkv => ShrinkFormat::Mkv,
            Self::Mp4 | Self::Gif => ShrinkFormat::Mp4,
            Self::WebM => ShrinkFormat::WebM,
        }
    }
}

/// Longest GIF in seconds. The text of `gif_block` names it too.
const GIF_MAX_SECS: f64 = 15.0;

/// Why the kept `length` at `speed` cannot be a GIF, or `None`.
pub fn gif_block(length: Duration, speed: f32) -> Option<&'static str> {
    // 1 ms more: the cuts are not exact to the nanosecond.
    (length.as_secs_f64() / f64::from(speed) > GIF_MAX_SECS + 0.001)
        .then(|| t("A GIF can be 15 seconds long at most. Trim the clip first."))
}

/// Why Save cannot run now. `None` from `save_block` means it can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveBlock {
    Loading,
    Failed,
    Busy,
    EmptyRange,
    NoChange,
}

impl SaveBlock {
    /// The reason, for the tooltip of the disabled button.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Loading => t("The clip is still opening."),
            Self::Failed => {
                t("Cannot read this clip. Check that the file was not moved or damaged.")
            }
            Self::Busy => t("Wait until the current save, shrink or upload ends."),
            Self::EmptyRange => t("In and Out are at the same time. Move Out to the right of In."),
            Self::NoChange => {
                t("Nothing to save yet. Set In and Out (I, O), or change a track in Audio Tracks.")
            }
        }
    }
}

/// The editor facts that the Save rule reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveFacts {
    pub ready: bool,
    pub failed: bool,
    pub busy: bool,
    pub trimmed: bool,
    pub empty_range: bool,
    pub tracks_changed: bool,
    pub effects_changed: bool,
}

/// The first reason that blocks Save, or `None`.
pub fn save_block(f: SaveFacts) -> Option<SaveBlock> {
    if f.failed {
        Some(SaveBlock::Failed)
    } else if !f.ready {
        Some(SaveBlock::Loading)
    } else if f.busy {
        Some(SaveBlock::Busy)
    } else if f.empty_range {
        Some(SaveBlock::EmptyRange)
    } else if !(f.trimmed || f.tracks_changed || f.effects_changed) {
        Some(SaveBlock::NoChange)
    } else {
        None
    }
}

/// A free output name next to `input`: `Edit of <stem>.<ext>`. An input
/// that is an edit already (`Edit of X`, `Edit N of X`) gives `Edit 2 of
/// X`, then `Edit 3 of X`: the prefixes never stack. A taken name moves on
/// to the next number. It never returns `input`.
pub fn output_path(input: &Path, format: Format, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let dir = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .map_or_else(|| "clip".into(), |s| s.to_string_lossy().into_owned());
    let (base, first) = match edit_base(&stem) {
        Some(base) => (base, 2),
        None => (stem.as_str(), 1),
    };
    for n in first.. {
        let name = if n == 1 {
            format!("Edit of {base}.{}", format.ext())
        } else {
            format!("Edit {n} of {base}.{}", format.ext())
        };
        let path = dir.join(name);
        if path != input && !exists(&path) {
            return path;
        }
    }
    unreachable!("u32 names run out")
}

/// The original stem of an edit name: `Edit of X` and `Edit N of X` give
/// `X`. Any other stem gives `None`.
fn edit_base(stem: &str) -> Option<&str> {
    if let Some(base) = stem.strip_prefix("Edit of ") {
        return Some(base);
    }
    let (n, base) = stem.strip_prefix("Edit ")?.split_once(" of ")?;
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(base)
}

/// What Save writes: the range or multi-part segments (if not the whole clip)
/// and the audio tracks that change. `tracks` pairs each stream index with its mix.
#[cfg_attr(not(test), allow(dead_code))]
pub fn export_options(trim: &Trim, tracks: &[(usize, TrackMix)]) -> ExportOptions {
    export_options_with_effects(trim, tracks, VideoEffects::default())
}

/// Same as [`export_options`], carrying non-destructive video effects.
pub fn export_options_with_effects(
    trim: &Trim,
    tracks: &[(usize, TrackMix)],
    effects: VideoEffects,
) -> ExportOptions {
    let ns = |d: Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
    let (range_ns, segments) = if trim.segments().len() >= 2 {
        (
            None,
            trim.segments()
                .iter()
                .map(|s| TrimSegment::from_ns(ns(s.start), ns(s.end)))
                .collect(),
        )
    } else {
        (
            (!trim.is_full()).then(|| (ns(trim.start()), ns(trim.end()))),
            Vec::new(),
        )
    };
    ExportOptions {
        range_ns,
        segments,
        audio: tracks
            .iter()
            .filter(|(_, mix)| mix.is_changed())
            .map(|(stream, mix)| TrackEdit {
                stream: *stream,
                gain: mix.output_gain(),
            })
            .collect(),
        effects,
        ..ExportOptions::default()
    }
}

/// The Shrink job edit for the same cut and mix as `opts` (from
/// `export_options`): the kept parts in ns and the gains in percent. The
/// format is MP4; set `format` (`Format::shrink`) for another one.
pub fn shrink_edit(opts: &ExportOptions, high_efficiency: bool) -> ShrinkEdit {
    let segments_ns = if opts.segments.is_empty() {
        opts.range_ns.into_iter().collect()
    } else {
        opts.segments
            .iter()
            .map(|s| (s.start_ns, s.end_ns))
            .collect()
    };
    ShrinkEdit {
        segments_ns,
        tracks: opts
            .audio
            .iter()
            .map(|t| {
                let stream = u32::try_from(t.stream).unwrap_or(u32::MAX);
                (stream, (t.gain * 100.0).round() as u16)
            })
            .collect(),
        high_efficiency,
        format: ShrinkFormat::Mp4,
        effects: opts.effects.clone(),
    }
}

/// The bitrate that Save leaves out: the tracks with an output gain of 0.
/// `tracks` pairs the bitrate of each track (if the file says) with its mix.
pub fn dropped_bps(tracks: &[(Option<u64>, TrackMix)]) -> u64 {
    tracks
        .iter()
        .filter(|(_, mix)| mix.output_gain() == 0.0)
        .map(|(bps, _)| bps.unwrap_or(FALLBACK_AUDIO_BPS))
        .sum()
}

/// Target sizes of Export, in MB: the Discord free limit (20 MB), other
/// common upload limits, and Nitro (500 MB).
pub const SHRINK_PRESETS: [u32; 4] = [DISCORD_MB, 25, 50, 500];
/// The Discord upload limit of a free account, in MB.
pub const DISCORD_MB: u32 = 20;
/// Range of the custom Shrink size, in MB.
pub const SHRINK_MIN_MB: u32 = 1;
pub const SHRINK_MAX_MB: u32 = 4000;

/// Whether an edit of `estimate` bytes (`estimate_bytes` of the trimmed
/// clip) already fits under a Shrink target of `mb` MB (1 MB = 1 000 000
/// bytes, as in Shrink). The dialog dims such presets: Original Quality
/// is enough.
pub fn fits_under(estimate: u64, mb: u32) -> bool {
    estimate <= u64::from(mb) * 1_000_000
}

/// Whether a clip of `length` needs the slow 2-pass encoder to look good at
/// `mb` MB. With 4 Mbit/s and more the graphics card is good enough, and it
/// is done in seconds.
pub fn tight(length: Duration, mb: u32) -> bool {
    f64::from(mb) * 8.0 < 4.0 * length.as_secs_f64()
}

/// The target of a clip that is small enough but must become H.264: half as
/// big again, because HEVC and AV1 need less for the same picture.
pub fn convert_mb(bytes: u64, max_mb: u32) -> u32 {
    let mb = (bytes / 2).saturating_mul(3).div_ceil(1_000_000);
    u32::try_from(mb).unwrap_or(u32::MAX).clamp(1, max_mb)
}

/// Read the custom Shrink size. The error text says what to type.
pub fn parse_shrink_mb(text: &str) -> Result<u32, String> {
    let range = || {
        tf(
            "Type a size from {0} to {1} MB.",
            &[&SHRINK_MIN_MB, &SHRINK_MAX_MB],
        )
    };
    match text.trim().parse::<u32>() {
        Ok(mb) if (SHRINK_MIN_MB..=SHRINK_MAX_MB).contains(&mb) => Ok(mb),
        _ => Err(range()),
    }
}

/// The text for a failed save: what failed and what to do.
pub fn save_error_text(errno: Option<i32>, detail: &str, dir: &Path) -> String {
    let dir = dir.display();
    #[cfg(unix)]
    if matches!(errno, Some(libc::EDQUOT)) {
        return tf(
            "The disk is full. Free some space in {0}, then save again.",
            &[&dir],
        );
    }
    #[cfg(unix)]
    if matches!(errno, Some(libc::EROFS)) {
        return tf(
            "The folder {0} is read-only. Move the clip to a writable folder.",
            &[&dir],
        );
    }
    match errno {
        Some(libc::ENOSPC) => tf(
            "The disk is full. Free some space in {0}, then save again.",
            &[&dir],
        ),
        Some(libc::EACCES) | Some(libc::EPERM) => tf(
            "No permission to write in {0}. Check the folder permissions, then save again.",
            &[&dir],
        ),
        Some(libc::ENOENT) => {
            t("The clip file is gone. It was moved or deleted while it was open.").to_string()
        }
        _ => tf(
            "{0}. The original clip is unchanged. Try again.",
            &[&detail],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_converted_clip_gets_half_as_much_again() {
        assert!(!tight(Duration::from_secs(40), DISCORD_MB));
        assert!(tight(Duration::from_secs(41), DISCORD_MB));
        assert_eq!(convert_mb(11_000_000, DISCORD_MB), 17);
        assert_eq!(convert_mb(19_000_000, DISCORD_MB), 20);
        assert_eq!(convert_mb(1_000, DISCORD_MB), 1);
        assert_eq!(convert_mb(u64::MAX, SHRINK_MAX_MB), SHRINK_MAX_MB);
    }

    fn s(secs: f64) -> Duration {
        Duration::from_secs_f64(secs)
    }

    #[test]
    fn trim_handles_cannot_cross() {
        let mut t = Trim::new(s(30.0));
        assert!(t.is_full());
        t.set_start(s(10.0));
        t.set_end(s(5.0));
        assert_eq!((t.start(), t.end()), (s(10.0), s(10.0)));
        assert_eq!(t.length(), Duration::ZERO);
        t.set_end(s(99.0));
        assert_eq!(t.end(), s(30.0));
        t.set_start(s(40.0));
        assert_eq!(t.start(), s(30.0));
        assert!(!t.is_full());
    }

    #[test]
    fn marks_never_make_an_empty_range() {
        let mut t = Trim::new(s(30.0));
        t.mark_out(s(10.0));
        t.mark_in(s(20.0));
        assert_eq!((t.start(), t.end()), (s(20.0), s(30.0)));
        t.mark_out(s(5.0));
        assert_eq!((t.start(), t.end()), (Duration::ZERO, s(5.0)));
        t.mark_in(s(2.0));
        assert_eq!((t.start(), t.end()), (s(2.0), s(5.0)));
    }

    #[test]
    fn playback_wraps_inside_the_range() {
        let mut t = Trim::new(s(30.0));
        t.set_start(s(5.0));
        t.set_end(s(10.0));
        assert_eq!(t.wrap(s(7.0)), s(7.0));
        assert_eq!(t.wrap(s(10.0)), s(5.0));
        assert_eq!(t.wrap(s(2.0)), s(5.0));
    }

    #[test]
    fn pick_handle_takes_the_nearer_one() {
        let mut t = Trim::new(s(100.0));
        t.set_start(s(20.0));
        t.set_end(s(80.0));
        assert_eq!(pick_handle(&t, 0.21, 0.02), Some(Handle::In));
        assert_eq!(pick_handle(&t, 0.79, 0.02), Some(Handle::Out));
        assert_eq!(pick_handle(&t, 0.5, 0.02), None);
        // Both at one place: the side of the press decides.
        t.set_end(s(20.0));
        assert_eq!(pick_handle(&t, 0.205, 0.02), Some(Handle::Out));
        assert_eq!(pick_handle(&t, 0.195, 0.02), Some(Handle::In));
    }

    #[test]
    fn marker_steps_go_on_from_the_marker_on_screen() {
        let (m, near) = ([s(2.0), s(5.0), s(9.0)], s(0.04));
        let step = |now, back| marker_step(&m, s(now), back, near);
        assert_eq!(step(0.0, false), Some(m[0]));
        // The frame on screen can be a little before or after its marker.
        assert_eq!(step(4.98, false), Some(m[2]));
        assert_eq!(step(5.02, true), Some(m[0]));
        assert_eq!(step(6.0, true), Some(m[1]));
        assert_eq!((step(9.0, false), step(2.0, true)), (None, None));
        assert_eq!(marker_step(&[], s(1.0), false, near), None);
    }

    #[test]
    fn steps_stop_at_the_ends() {
        assert_eq!(step(s(0.5), true, s(1.0), s(10.0)), Duration::ZERO);
        assert_eq!(step(s(9.5), false, s(1.0), s(10.0)), s(10.0));
        assert_eq!(step(s(5.0), false, s(1.0), s(10.0)), s(6.0));
    }

    #[test]
    fn size_estimate_scales_with_length_and_drops_tracks() {
        // 30 MB over 30 s is 8 Mbit/s.
        let full = estimate_bytes(30_000_000, s(30.0), s(30.0), 0);
        assert_eq!(full, 30_000_000);
        assert_eq!(estimate_bytes(30_000_000, s(30.0), s(10.0), 0), 10_000_000);
        // A dropped 128 kbit/s track saves 16 kB each second.
        assert_eq!(
            estimate_bytes(30_000_000, s(30.0), s(10.0), 128_000),
            9_840_000
        );
        assert_eq!(estimate_bytes(1, Duration::ZERO, s(1.0), 0), 0);
        assert_eq!(estimate_bytes(1000, s(1.0), s(1.0), 1_000_000), 0);
    }

    #[test]
    fn mix_gain_and_change() {
        assert!(!TrackMix::default().is_changed());
        let muted = TrackMix {
            muted: true,
            gain: 1.0,
        };
        assert_eq!(muted.output_gain(), 0.0);
        assert!(muted.is_changed());
        let zero = TrackMix {
            muted: false,
            gain: 0.0,
        };
        assert_eq!(zero.output_gain(), 0.0);
        let loud = TrackMix {
            muted: false,
            gain: 1.5,
        };
        assert!(loud.is_changed());
    }

    fn facts() -> SaveFacts {
        SaveFacts {
            ready: true,
            failed: false,
            busy: false,
            trimmed: true,
            empty_range: false,
            tracks_changed: false,
            effects_changed: false,
        }
    }

    #[test]
    fn save_rules() {
        assert_eq!(save_block(facts()), None);
        let f = SaveFacts {
            trimmed: false,
            ..facts()
        };
        assert_eq!(save_block(f), Some(SaveBlock::NoChange));
        assert_eq!(
            save_block(SaveFacts {
                tracks_changed: true,
                ..f
            }),
            None
        );
        assert_eq!(
            save_block(SaveFacts {
                effects_changed: true,
                ..f
            }),
            None
        );
        assert_eq!(
            save_block(SaveFacts {
                empty_range: true,
                ..facts()
            }),
            Some(SaveBlock::EmptyRange)
        );
        assert_eq!(
            save_block(SaveFacts {
                busy: true,
                ..facts()
            }),
            Some(SaveBlock::Busy)
        );
        assert_eq!(
            save_block(SaveFacts {
                ready: false,
                ..facts()
            }),
            Some(SaveBlock::Loading)
        );
        assert_eq!(
            save_block(SaveFacts {
                failed: true,
                ready: false,
                ..facts()
            }),
            Some(SaveBlock::Failed)
        );
        for b in [
            SaveBlock::Loading,
            SaveBlock::Failed,
            SaveBlock::Busy,
            SaveBlock::EmptyRange,
            SaveBlock::NoChange,
        ] {
            assert!(b.reason().ends_with('.'));
        }
    }

    #[test]
    fn output_names_never_overwrite() {
        let input = Path::new("/c/Replay 10-30-47.mkv");
        let taken = |p: &Path| p.ends_with("Edit of Replay 10-30-47.mkv");
        assert_eq!(
            output_path(input, Format::Mkv, |_| false),
            Path::new("/c/Edit of Replay 10-30-47.mkv")
        );
        assert_eq!(
            output_path(input, Format::Mkv, taken),
            Path::new("/c/Edit 2 of Replay 10-30-47.mkv")
        );
        assert_eq!(
            output_path(input, Format::WebM, |_| false),
            Path::new("/c/Edit of Replay 10-30-47.webm")
        );
        assert_eq!(Format::from_path(Path::new("a.MP4")), Format::Mp4);
        assert_eq!(Format::from_path(Path::new("a.webm")), Format::WebM);
        assert_eq!(Format::from_path(Path::new("a.mkv")), Format::Mkv);
    }

    #[test]
    fn edit_names_bump_and_never_stack() {
        // An edit of an edit: the number goes up, the prefix stays one.
        let edit = Path::new("/c/Edit of X.mp4");
        assert_eq!(
            output_path(edit, Format::Mp4, |_| false),
            Path::new("/c/Edit 2 of X.mp4")
        );
        let second = Path::new("/c/Edit 2 of X.mp4");
        // `Edit 2 of X` is the input itself: skip to 3, and past a taken 3.
        let taken = |p: &Path| p.ends_with("Edit 3 of X.mp4");
        assert_eq!(
            output_path(second, Format::Mp4, taken),
            Path::new("/c/Edit 4 of X.mp4")
        );
        // Not an edit prefix: a plain first edit.
        assert_eq!(
            output_path(Path::new("/c/Edit X of Y.mkv"), Format::Mkv, |_| false),
            Path::new("/c/Edit of Edit X of Y.mkv")
        );
        assert_eq!(edit_base("Edit 12 of A of B"), Some("A of B"));
        assert_eq!(edit_base("Edited clip"), None);
    }

    #[test]
    fn presets_dim_when_the_clip_fits() {
        // 30 MB clip cut to a third: 10 MB fits under 20 MB, not under 9.
        let est = estimate_bytes(30_000_000, s(30.0), s(10.0), 0);
        let fits: Vec<u32> = SHRINK_PRESETS
            .into_iter()
            .filter(|&mb| fits_under(est, mb))
            .collect();
        assert_eq!(fits, [20, 25, 50, 500]);
        assert!(!fits_under(est, 9));
        assert_eq!(Format::WebM.shrink(), ShrinkFormat::WebM);
        assert_eq!(Format::Mkv.container(), Some(Container::Mkv));
    }

    #[test]
    fn a_gif_is_15_seconds_at_most() {
        assert_eq!(gif_block(s(15.0), 1.0), None);
        assert!(gif_block(s(15.1), 1.0).is_some());
        // The speed counts: the limit is for the output.
        assert_eq!(gif_block(s(30.0), 2.0), None);
        assert!(gif_block(s(10.0), 0.5).is_some());
        let input = Path::new("/c/X.mp4");
        assert_eq!(
            output_path(input, Format::Gif, |_| false),
            Path::new("/c/Edit of X.gif")
        );
    }

    #[test]
    fn save_errors_say_what_to_do() {
        let dir = Path::new("/clips");
        assert!(save_error_text(Some(libc::ENOSPC), "x", dir).contains("disk is full"));
        #[cfg(unix)]
        assert!(save_error_text(Some(libc::EROFS), "x", dir).contains("read-only"));
        assert!(save_error_text(Some(libc::EACCES), "x", dir).contains("permission"));
        assert!(save_error_text(None, "ffmpeg: bad data", dir).contains("unchanged"));
    }

    #[test]
    fn export_options_keep_only_changes() {
        let mut t = Trim::new(s(30.0));
        let loud = TrackMix {
            muted: false,
            gain: 1.5,
        };
        let muted = TrackMix {
            muted: true,
            gain: 1.0,
        };
        let full = export_options(&t, &[(1, TrackMix::default())]);
        assert_eq!(full.range_ns, None);
        assert!(full.audio.is_empty());
        t.set_start(s(2.0));
        t.set_end(s(4.5));
        let o = export_options(&t, &[(1, loud), (2, TrackMix::default()), (3, muted)]);
        assert_eq!(o.range_ns, Some((2_000_000_000, 4_500_000_000)));
        assert_eq!(
            o.audio,
            vec![
                TrackEdit {
                    stream: 1,
                    gain: 1.5
                },
                TrackEdit {
                    stream: 3,
                    gain: 0.0
                }
            ]
        );
        assert_eq!(
            dropped_bps(&[(Some(96_000), muted), (None, muted), (Some(1), loud)]),
            96_000 + FALLBACK_AUDIO_BPS
        );
    }

    #[test]
    fn custom_shrink_size() {
        assert_eq!(parse_shrink_mb(" 8 "), Ok(8));
        assert!(parse_shrink_mb("0").is_err());
        assert!(parse_shrink_mb("abc").unwrap_err().contains("1 to 4000 MB"));
        assert!(parse_shrink_mb("4001").is_err());
    }

    #[test]
    fn move_segment_keeps_its_length_and_stops_at_neighbours() {
        let mut t = Trim::new(s(30.0));
        // The whole clip has no room to slide.
        assert!(!t.can_move(0));
        assert!(t.split_at(s(10.0)));
        assert!(t.split_at(s(20.0)));
        // [0, 10) [10, 20) [20, 30): cut the middle down to [12, 16).
        t.select_segment(1);
        t.set_start(s(12.0));
        t.set_end(s(16.0));
        assert!(t.can_move(1));
        assert!(!t.can_move(5));
        // Right: it stops at the next In (20 - 4).
        assert_eq!(t.move_segment(1, s(19.0)), Some(s(16.0)));
        assert_eq!(t.segments()[1], SegmentRange::new(s(16.0), s(20.0)));
        // Left: it stops at the previous Out.
        assert_eq!(t.move_segment(1, s(2.0)), Some(s(10.0)));
        assert_eq!(t.segments()[1], SegmentRange::new(s(10.0), s(14.0)));
        assert_eq!(t.move_segment(1, s(11.5)), Some(s(11.5)));
        assert_eq!(t.length(), s(24.0));
        // The first and last parts stop at the clip ends.
        t.select_segment(2);
        t.set_start(s(25.0));
        assert_eq!(t.move_segment(2, s(29.0)), Some(s(25.0)));
        assert_eq!(t.move_segment(2, s(14.0)), Some(s(15.5)));
        assert_eq!(t.move_segment(9, s(1.0)), None);
    }

    #[test]
    fn shrink_edit_carries_the_cut_and_the_mix() {
        let mut t = Trim::new(s(30.0));
        let muted = TrackMix {
            muted: true,
            gain: 1.0,
        };
        let loud = TrackMix {
            muted: false,
            gain: 1.5,
        };
        let whole = shrink_edit(&export_options(&t, &[(1, TrackMix::default())]), false);
        assert_eq!(whole, ShrinkEdit::default());
        t.set_start(s(2.0));
        let one = shrink_edit(&export_options(&t, &[(1, muted), (2, loud)]), true);
        assert_eq!(one.segments_ns, vec![(2_000_000_000, 30_000_000_000)]);
        assert_eq!(one.tracks, vec![(1, 0), (2, 150)]);
        assert!(one.high_efficiency);
        assert!(t.split_at(s(10.0)));
        let two = shrink_edit(&export_options(&t, &[]), false);
        assert_eq!(
            two.segments_ns,
            vec![
                (2_000_000_000, 10_000_000_000),
                (10_000_000_000, 30_000_000_000)
            ]
        );
    }

    #[test]
    fn multi_segment_split_remove_and_export() {
        let mut t = Trim::new(s(30.0));
        assert!(!t.can_split_at(Duration::ZERO));
        assert!(t.can_split_at(s(10.0)));
        assert!(t.split_at(s(10.0)));
        assert_eq!(t.segments().len(), 2);
        assert_eq!(t.active_index(), 1);
        assert!(!t.is_full());
        // Trim start of second segment to create a 5 s gap [10, 15).
        t.set_start(s(15.0));
        assert_eq!(t.length(), s(25.0));
        // Playback skips the gap and wraps at the end.
        assert_eq!(t.wrap(s(5.0)), s(5.0));
        assert_eq!(t.wrap(s(12.0)), s(15.0));
        assert_eq!(t.wrap(s(30.0)), Duration::ZERO);
        // Export populates `segments` when 2+ segments exist.
        let opts = export_options(&t, &[]);
        assert_eq!(opts.range_ns, None);
        assert_eq!(
            opts.segments,
            vec![
                TrimSegment::from_secs(0.0, 10.0),
                TrimSegment::from_secs(15.0, 30.0),
            ]
        );
        // Removing a segment returns to single-segment range_ns mode.
        assert!(t.remove_segment(0));
        assert_eq!(t.segments().len(), 1);
        assert!(!t.remove_segment(0));
        let single = export_options(&t, &[]);
        assert!(single.segments.is_empty());
        assert_eq!(single.range_ns, Some((15_000_000_000, 30_000_000_000)));
        t.reset();
        assert!(t.is_full());
    }

    #[test]
    fn effects_enable_save_and_carry_through_export_and_shrink() {
        let trim = Trim::new(s(10.0));
        let mut effects = VideoEffects::default();
        assert!(effects.is_empty());

        // Adding a censor box enables save.
        let mut box1 = new_censor_at(s(2.0), s(10.0));
        assert_eq!(box1.start_ns, 2_000_000_000);
        assert_eq!(box1.end_ns, 5_000_000_000);
        // Snap start/end to playhead.
        box1.start_ns = 3_000_000_000;
        box1.end_ns = 6_000_000_000;
        effects.censors.push(box1);
        assert!(!effects.is_empty());

        // Crop and speed.
        effects.crop = Some(DEFAULT_CROP);
        effects.speed = 0.5;

        let opts = export_options_with_effects(&trim, &[], effects.clone());
        assert_eq!(opts.effects, effects);
        let shrink = shrink_edit(&opts, false);
        assert_eq!(shrink.effects, effects);

        // SaveFacts enables Save when only effects changed.
        let only_effects = SaveFacts {
            ready: true,
            failed: false,
            busy: false,
            trimmed: false,
            empty_range: false,
            tracks_changed: false,
            effects_changed: !effects.is_empty(),
        };
        assert_eq!(save_block(only_effects), None);
    }

    #[test]
    fn censor_hex_luminance_and_rect_drag() {
        assert_eq!(parse_hex_rgb("#dc2626"), Some(0xDC2626));
        assert_eq!(parse_hex_rgb("000000"), Some(0x000000));
        assert_eq!(parse_hex_rgb("#12345"), None);
        assert_eq!(parse_hex_rgb("#ZZZZZZ"), None);
        assert_eq!(format_hex_rgb(0xDC2626), "#DC2626");
        assert!(is_light_rgb(0xFFFFFF));
        assert!(is_light_rgb(0xEAB308));
        assert!(!is_light_rgb(0x000000));
        assert!(!is_light_rgb(0xDC2626));

        // Move clamps inside 0..=1.
        let orig = (0.35, 0.35, 0.30, 0.20);
        assert_eq!(
            apply_rect_drag(orig, RectHandle::Move, 1.0, -1.0, MIN_EFFECT_SIZE),
            (0.70, 0.0, 0.30, 0.20)
        );
        // Bottom-right resize enforces minimum size.
        let tiny = apply_rect_drag(orig, RectHandle::BottomRight, -1.0, -1.0, MIN_EFFECT_SIZE);
        assert!((tiny.2 - MIN_EFFECT_SIZE).abs() < 1e-6);
        assert!((tiny.3 - MIN_EFFECT_SIZE).abs() < 1e-6);
        // Top-left resize keeps opposite corner pinned.
        let tl = apply_rect_drag(orig, RectHandle::TopLeft, -0.1, 0.05, MIN_EFFECT_SIZE);
        assert!((tl.0 - 0.25).abs() < 1e-6);
        assert!((tl.1 - 0.40).abs() < 1e-6);
        assert!(((tl.0 + tl.2) - (orig.0 + orig.2)).abs() < 1e-6);
        assert!(((tl.1 + tl.3) - (orig.1 + orig.3)).abs() < 1e-6);

        // In a crop the box stays where it can be seen.
        let room = CropRect {
            x: 0.6,
            y: 0.0,
            w: 0.3,
            h: 1.0,
        };
        let close = |a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)| {
            let d = [a.0 - b.0, a.1 - b.1, a.2 - b.2, a.3 - b.3];
            assert!(d.iter().all(|d| d.abs() < 1e-5), "{a:?} {b:?}");
        };
        let new = into_room(orig, room);
        close(new, (0.705, 0.35, 0.09, 0.20));
        let drag =
            |from, dx, dy| apply_room_drag(from, RectHandle::Move, dx, dy, MIN_EFFECT_SIZE, room);
        close(drag(new, -1.0, 1.0), (0.6, 0.80, 0.09, 0.20));
        close(drag(new, 1.0, -1.0), (0.81, 0.0, 0.09, 0.20));
        // Partly outside: no jump, and no further out.
        let half = (0.55, 0.4, 0.1, 0.2);
        close(drag(half, 0.0, 0.0), half);
        close(drag(half, -0.3, 0.0), half);
        close(drag(half, 0.1, 0.0), (0.65, 0.4, 0.1, 0.2));

        // One side moves alone.
        let right = apply_rect_drag(orig, RectHandle::Right, 0.1, 0.4, MIN_EFFECT_SIZE);
        assert!((right.2 - orig.2 - 0.1).abs() < 1e-6 && right.3 == orig.3);

        // A shape stays, inside the picture, from every grip.
        let video = (1920, 1080);
        for shape in CROP_SHAPES {
            let k = crop_shape_ratio(shape, video);
            let c = largest_crop(k, None);
            assert!(c.w.max(c.h) > 0.999 && (c.w / c.h - k).abs() < 1e-3);
            let small = (0.3, 0.3, 0.3 * k.min(1.0), 0.3 * k.min(1.0) / k);
            for from in [(c.x, c.y, c.w, c.h), small] {
                for grip in RectHandle::GRIPS {
                    for (dx, dy) in [(0.2, 0.1), (-0.2, -0.3), (2.0, 2.0), (-2.0, -2.0)] {
                        let r = apply_shape_drag(from, grip, dx, dy, MIN_EFFECT_SIZE, k);
                        assert!((r.2 / r.3 - k).abs() < 1e-3, "{shape:?} {grip:?} {r:?}");
                        assert!(r.0 >= 0.0 && r.1 >= 0.0, "{shape:?} {grip:?} {r:?}");
                        assert!(r.0 + r.2 < 1.0001 && r.1 + r.3 < 1.0001, "{grip:?} {r:?}");
                    }
                }
            }
        }

        // Boxes at the same time get rows of their own.
        let clip = Duration::from_secs(10);
        let at = |s| new_censor_at(Duration::from_secs(s), clip);
        assert_eq!(censor_rows(&[]), (vec![], 0));
        assert_eq!(censor_rows(&[at(0), at(5)]), (vec![0, 0], 1));
        assert_eq!(
            censor_rows(&[at(0), at(1), at(2), at(2), at(5)]),
            (vec![0, 1, 2, 0, 0], 3)
        );

        // An end that passes the other takes the box along.
        let mut c = new_censor_at(Duration::from_secs(1), clip);
        set_censor_end(&mut c, true, Duration::from_secs(6), clip);
        assert_eq!((c.start_ns, c.end_ns), (6_000_000_000, 9_000_000_000));
        set_censor_end(&mut c, false, Duration::from_secs(4), clip);
        assert_eq!((c.start_ns, c.end_ns), (1_000_000_000, 4_000_000_000));
        set_censor_end(&mut c, true, clip, clip);
        assert!(c.start_ns < c.end_ns && c.end_ns == 10_000_000_000, "{c:?}");

        assert_eq!(format_speed(0.25), "0.25x");
        assert_eq!(format_speed(0.5), "0.5x");
        assert_eq!(format_speed(1.0), "1x");
        assert_eq!(format_speed(1.5), "1.5x");
        assert_eq!(format_speed(2.0), "2x");
    }
}
