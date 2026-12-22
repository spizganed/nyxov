//! Raw video frames and encoded packets.

use std::sync::Arc;

use ff::{frame, software::scaling};
use ffmpeg_next as ff;

/// Denominator of the fixed time base: all packet times are microseconds.
pub const TIME_BASE_DEN: i32 = 1_000_000;

/// Pixel format of a raw frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Y plane, then an interleaved UV plane at half size.
    Nv12,
    /// One plane, 4 bytes per pixel.
    Bgra,
}

/// One plane of a CPU frame buffer.
#[derive(Debug, Clone, Copy)]
pub struct Plane<'a> {
    pub data: &'a [u8],
    /// Bytes from the start of one row to the start of the next row.
    pub stride: usize,
}

/// A raw video frame in a CPU buffer.
///
/// DMA-BUF and hardware frames come with the zero-copy capture path.
/// They will use a separate input type, not this one.
#[derive(Debug, Clone)]
pub struct VideoFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    /// Presentation time in nanoseconds. Must increase.
    pub pts_ns: i64,
    pub planes: Vec<Plane<'a>>,
}

/// One encoded packet. Times use the fixed time base (`TIME_BASE_DEN`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedPacket {
    /// Index into the stream list given to the muxer. Video is 0.
    pub stream_index: usize,
    /// Shared data: a clone costs one reference count increment.
    pub data: Arc<[u8]>,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub keyframe: bool,
}

/// The matrix of a frame, and if it has the full range.
pub type Colours = (ff::color::Space, bool);

/// The colours of `f`, for `set_colours`.
pub fn colours(f: &frame::Video) -> Colours {
    let space = match f.color_space() {
        // As players do: HD without a tag is BT.709.
        ff::color::Space::Unspecified if f.height() >= 720 => ff::color::Space::BT709,
        space => space,
    };
    (space, f.color_range() == ff::color::Range::JPEG)
}

/// Tell a new YUV to RGB scaler the colours of its source: swscale takes
/// BT.601 in limited range otherwise.
pub fn set_colours(ctx: &mut scaling::Context, (space, full): Colours) {
    // SAFETY: the context is valid and the coefficient table is static. An
    // error means that the format has no matrix (RGB): nothing to set.
    unsafe {
        let table = ff::ffi::sws_getCoefficients(ff::ffi::AVColorSpace::from(space) as libc::c_int);
        ff::ffi::sws_setColorspaceDetails(
            ctx.as_mut_ptr(),
            table,
            full.into(),
            table,
            0,
            0,
            1 << 16,
            1 << 16,
        );
    }
}
