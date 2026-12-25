//! Draws the mouse pointer into packed RGB pixels on the CPU. The pointer is
//! small (64 x 64 most of the time), so this costs less than a GL pass and
//! needs no graphics engine.

use ffmpeg_next::ffi::AVPixelFormat as P;

use super::DmaBufCursor;

/// A part of the frame, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Area {
    pub(super) x: u32,
    pub(super) y: u32,
    pub(super) w: u32,
    pub(super) h: u32,
}

/// The pointer in a frame of `w` x `h`: its left top corner, which can lie
/// outside, and its size.
fn place(c: &DmaBufCursor<'_>, (w, h): (u32, u32)) -> (i64, i64, i64, i64) {
    let at = |part: f32, all: u32| (f64::from(part) * f64::from(all)).round() as i64;
    (
        at(c.rect[0], w),
        at(c.rect[1], h),
        at(c.rect[2], w),
        at(c.rect[3], h),
    )
}

/// The pixels of the frame that the pointer covers. `None`: none.
pub(super) fn area(c: &DmaBufCursor<'_>, size: (u32, u32)) -> Option<Area> {
    let (x, y, w, h) = place(c, size);
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = (
        (x + w).min(i64::from(size.0)),
        (y + h).min(i64::from(size.1)),
    );
    let full =
        c.width > 0 && c.height > 0 && c.pixels.len() >= c.width as usize * c.height as usize * 4;
    (full && x1 > x0 && y1 > y0).then(|| Area {
        x: x0 as u32,
        y: y0 as u32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

/// Bits per channel and the shift of R, G and B in the little-endian word.
fn layout(sw: P) -> Option<(u32, [u32; 3])> {
    Some(match sw {
        P::AV_PIX_FMT_BGR0 => (8, [16, 8, 0]),
        P::AV_PIX_FMT_RGB0 => (8, [0, 8, 16]),
        P::AV_PIX_FMT_X2RGB10LE => (10, [20, 10, 0]),
        P::AV_PIX_FMT_X2BGR10LE => (10, [0, 10, 20]),
        _ => return None,
    })
}

/// Draws the pointer over `pixels`, the rows of `a` (see [`area`]) without
/// padding, in a frame of `size` with `sw` data. `false`: not a format that
/// this knows.
pub(super) fn blend(
    c: &DmaBufCursor<'_>,
    size: (u32, u32),
    a: Area,
    sw: P,
    pixels: &mut [u8],
) -> bool {
    let Some((bits, shift)) = layout(sw) else {
        return false;
    };
    let max = (1u32 << bits) - 1;
    let (left, top, w, h) = place(c, size);
    for (i, out) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (col, row) = (i as u32 % a.w, i as u32 / a.w);
        // The pointer pixel under it. The same size gives the same pixel.
        let sx = (i64::from(a.x + col) - left) * i64::from(c.width) / w;
        let sy = (i64::from(a.y + row) - top) * i64::from(c.height) / h;
        let s = (sy * i64::from(c.width) + sx) as usize * 4;
        let [b, g, r, alpha] = [0, 1, 2, 3].map(|k| u32::from(c.pixels[s + k]));
        if alpha == 0 {
            continue;
        }
        let old = u32::from_le_bytes([out[0], out[1], out[2], out[3]]);
        let mut new = old;
        for (part, shift) in [r, g, b].into_iter().zip(shift) {
            let under = old >> shift & max;
            // The pointer is premultiplied.
            let v = (part * max + under * (255 - alpha) + 127) / 255;
            new = new & !(max << shift) | v.min(max) << shift;
        }
        out.copy_from_slice(&new.to_le_bytes());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor(pixels: &[u8], rect: [f32; 4]) -> DmaBufCursor<'_> {
        DmaBufCursor {
            serial: 1,
            width: 2,
            height: 2,
            pixels,
            rect,
        }
    }

    #[test]
    fn the_area_ends_at_the_frame() {
        let px = [255u8; 16];
        let at = |x: f32, y: f32| area(&cursor(&px, [x / 100.0, y / 50.0, 0.02, 0.04]), (100, 50));
        let a = |x, y, w, h| Some(Area { x, y, w, h });
        assert_eq!(at(10.0, 20.0), a(10, 20, 2, 2));
        assert_eq!(at(-1.0, 49.0), a(0, 49, 1, 1));
        assert_eq!(at(-2.0, 0.0), None);
        assert_eq!(at(100.0, 0.0), None);
        // Fewer pixels than its size says.
        let short = cursor(&px[..12], [0.0, 0.0, 0.02, 0.04]);
        assert_eq!(area(&short, (100, 50)), None);
    }

    #[test]
    fn blends_in_each_format() {
        // Red, clear, half white and blue; B, G, R, A, premultiplied.
        let px = [
            0, 0, 255, 255, 0, 0, 0, 0, 128, 128, 128, 128, 255, 0, 0, 255,
        ];
        let c = cursor(&px, [0.0, 0.0, 0.5, 0.5]);
        let a = area(&c, (4, 4)).unwrap();
        for (sw, bits, shift) in [
            (P::AV_PIX_FMT_BGR0, 8, [16, 8, 0]),
            (P::AV_PIX_FMT_RGB0, 8, [0, 8, 16]),
            (P::AV_PIX_FMT_X2RGB10LE, 10, [20, 10, 0]),
            (P::AV_PIX_FMT_X2BGR10LE, 10, [0, 10, 20]),
        ] {
            let max = (1u32 << bits) - 1;
            let green = max << shift[1];
            let mut out: Vec<u8> = (0..4).flat_map(|_| green.to_le_bytes()).collect();
            assert!(blend(&c, (4, 4), a, sw, &mut out));
            let rgb: Vec<[u32; 3]> = out
                .chunks(4)
                .map(|p| u32::from_le_bytes(p.try_into().unwrap()))
                .map(|v| shift.map(|s| (v >> s & max) * 255 / max))
                .collect();
            assert_eq!(rgb[0], [255, 0, 0], "{sw:?}");
            assert_eq!(rgb[1], [0, 255, 0], "{sw:?}");
            assert!(rgb[2][0].abs_diff(128) <= 1 && rgb[2][1] >= 254, "{rgb:?}");
            assert_eq!(rgb[3], [0, 0, 255], "{sw:?}");
        }
        assert!(!blend(&c, (4, 4), a, P::AV_PIX_FMT_NV12, &mut [0; 16]));
    }

    #[test]
    fn a_larger_pointer_repeats_its_pixels() {
        let px = [1, 1, 1, 255, 2, 2, 2, 255, 3, 3, 3, 255, 4, 4, 4, 255];
        let c = cursor(&px, [0.0, 0.0, 1.0, 1.0]);
        let a = area(&c, (4, 4)).unwrap();
        let mut out = vec![0; 64];
        assert!(blend(&c, (4, 4), a, P::AV_PIX_FMT_BGR0, &mut out));
        let first: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        assert_eq!(first, [1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4]);
    }
}
