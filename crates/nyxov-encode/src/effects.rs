//! Fast RGBA pixel processor for video effects (censor boxes and crop).
//!
//! Zero external font/image dependencies. Works identically on Linux and Windows.

pub use nyxov_core::effects::{
    CensorRegion, CensorStyle, CropRect, DEFAULT_TAPE_RGB, MAX_SPEED, MIN_SPEED, VideoEffects,
};

/// Unpack `0xRRGGBB` to `(r, g, b)`.
#[inline]
fn unpack_rgb(rgb: u32) -> (u8, u8, u8) {
    (
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}

/// Rounded-corner radius for a censor box matching app style.
#[inline]
fn corner_radius(w: u32, h: u32) -> u32 {
    let m = w.min(h);
    (m / 10).clamp(4, 12).min(m / 2)
}

/// Whether local pixel `(lx, ly)` lies inside a `[0, w) x [0, h)` rounded rect
/// with corner radius `r`.
#[inline]
fn in_rounded_rect(lx: u32, ly: u32, w: u32, h: u32, r: u32) -> bool {
    if r == 0 {
        return true;
    }
    let dx = if lx < r {
        r - lx
    } else if lx >= w - r {
        lx - (w - r - 1)
    } else {
        return true;
    };
    let dy = if ly < r {
        r - ly
    } else if ly >= h - r {
        ly - (h - r - 1)
    } else {
        return true;
    };
    dx * dx + dy * dy <= r * r
}

/// Apply all active censor boxes at source timestamp `pts_ns` to an RGBA buffer.
pub fn apply_censors_rgba(
    rgba: &mut [u8],
    stride: usize,
    width: u32,
    height: u32,
    pts_ns: i64,
    censors: &[CensorRegion],
) {
    if width == 0 || height == 0 || censors.is_empty() {
        return;
    }
    let min_stride = (width as usize).saturating_mul(4);
    if stride < min_stride || rgba.len() < stride.saturating_mul(height as usize) {
        return;
    }
    for region in censors {
        if !region.is_active(pts_ns) {
            continue;
        }
        let Some((x, y, w, h)) = region.to_pixels(width, height) else {
            continue;
        };
        match region.style {
            CensorStyle::Solid { rgb } => fill_solid_rounded(rgba, stride, x, y, w, h, rgb),
            CensorStyle::Blur => blur_rounded(rgba, stride, height, (x, y, w, h)),
            CensorStyle::Tape { rgb } => draw_tape(rgba, stride, width, height, x, y, w, h, rgb),
        }
    }
}

fn fill_solid_rounded(rgba: &mut [u8], stride: usize, x: u32, y: u32, w: u32, h: u32, rgb: u32) {
    let (r, g, b) = unpack_rgb(rgb);
    let rad = corner_radius(w, h);
    for ly in 0..h {
        let row = (y + ly) as usize * stride;
        for lx in 0..w {
            if !in_rounded_rect(lx, ly, w, h, rad) {
                continue;
            }
            let p = row + (x + lx) as usize * 4;
            rgba[p] = r;
            rgba[p + 1] = g;
            rgba[p + 2] = b;
            rgba[p + 3] = 255;
        }
    }
}

/// Blur radius of a box of `w` x `h` in a picture `frame_h` high. It grows
/// with the box and the picture, so text stays unreadable in a big box and at
/// a high resolution.
fn blur_radius(w: u32, h: u32, frame_h: u32) -> usize {
    let side = w.min(h);
    (side / 4)
        .clamp((frame_h / 54).max(1), (frame_h / 12).max(1))
        .min(side.max(1)) as usize
}

/// The blur of the box `region` of a picture with 4 bytes for each pixel, made
/// small: for a preview that draws it scaled up over the box. Gives the pixels
/// (alpha 255) and their size.
pub fn blurred_small(
    pixels: &[u8],
    stride: usize,
    frame: (u32, u32),
    region: &CensorRegion,
) -> Option<(Vec<u8>, u32, u32)> {
    let (x, y, w, h) = region.to_pixels(frame.0, frame.1)?;
    if stride < frame.0 as usize * 4 || pixels.len() < stride * frame.1 as usize {
        return None;
    }
    let r = blur_radius(w, h, frame.1);
    let step = (r / 4).max(1);
    let (sw, sh) = ((w as usize).div_ceil(step), (h as usize).div_ceil(step));
    let mut a = vec![0u8; sw * sh * 3];
    for sy in 0..sh {
        let rows = (sy * step)..((sy + 1) * step).min(h as usize);
        for sx in 0..sw {
            let cols = (sx * step)..((sx + 1) * step).min(w as usize);
            let count = (rows.len() * cols.len()) as u32;
            let mut sum = [0u32; 3];
            for row in rows.clone() {
                let at = (y as usize + row) * stride + (x as usize + cols.start) * 4;
                for p in pixels[at..at + cols.len() * 4].as_chunks::<4>().0 {
                    for (s, c) in sum.iter_mut().zip(p) {
                        *s += u32::from(*c);
                    }
                }
            }
            let to = (sy * sw + sx) * 3;
            for (c, s) in sum.into_iter().enumerate() {
                a[to + c] = (s / count) as u8;
            }
        }
    }
    let mut b = vec![0u8; a.len()];
    blur_passes(&mut a, &mut b, sw, sh, (r / step).max(1));
    let out = a
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2], 255]);
    Some((out.collect(), sw as u32, sh as u32))
}

/// Separable 2-pass running-sum box blur (O(1) per pixel per pass) applied only
/// inside the rounded censor rectangle.
fn blur_rounded(rgba: &mut [u8], stride: usize, frame_h: u32, (x, y, w, h): (u32, u32, u32, u32)) {
    let wu = w as usize;
    let hu = h as usize;
    let rad = corner_radius(w, h);
    let blur_r = blur_radius(w, h, frame_h);

    let len = wu * hu * 3;
    let mut a = vec![0u8; len];
    let mut b = vec![0u8; len];

    // Copy RGB channels of the box into contiguous scratch buffer `a`.
    for ly in 0..hu {
        let src_row = (y as usize + ly) * stride + x as usize * 4;
        let dst_row = ly * wu * 3;
        for lx in 0..wu {
            let sp = src_row + lx * 4;
            let dp = dst_row + lx * 3;
            a[dp] = rgba[sp];
            a[dp + 1] = rgba[sp + 1];
            a[dp + 2] = rgba[sp + 2];
        }
    }

    blur_passes(&mut a, &mut b, wu, hu, blur_r);

    // Write back only pixels inside the rounded rect.
    for ly in 0..h {
        let dst_row = (y + ly) as usize * stride + x as usize * 4;
        let src_row = ly as usize * wu * 3;
        for lx in 0..w {
            if !in_rounded_rect(lx, ly, w, h, rad) {
                continue;
            }
            let dp = dst_row + lx as usize * 4;
            let sp = src_row + lx as usize * 3;
            rgba[dp] = a[sp];
            rgba[dp + 1] = a[sp + 1];
            rgba[dp + 2] = a[sp + 2];
        }
    }
}

/// Two separable passes approximate a Gaussian blur smoothly. The result is in
/// `a`; `b` is scratch.
fn blur_passes(a: &mut [u8], b: &mut [u8], w: usize, h: usize, r: usize) {
    for _ in 0..2 {
        box_blur_h(a, b, w, h, r);
        box_blur_v(b, a, w, h, r);
    }
}

fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let denom = (2 * r + 1) as u32;
    let r_i = r as isize;
    let w_max = (w - 1) as isize;
    for y in 0..h {
        let row = y * w * 3;
        let mut sr = 0u32;
        let mut sg = 0u32;
        let mut sb = 0u32;
        for k in -r_i..=r_i {
            let sx = k.clamp(0, w_max) as usize;
            let p = row + sx * 3;
            sr += u32::from(src[p]);
            sg += u32::from(src[p + 1]);
            sb += u32::from(src[p + 2]);
        }
        for x in 0..w {
            let dp = row + x * 3;
            dst[dp] = (sr / denom) as u8;
            dst[dp + 1] = (sg / denom) as u8;
            dst[dp + 2] = (sb / denom) as u8;

            let out_x = (x as isize - r_i).clamp(0, w_max) as usize;
            let in_x = (x as isize + r_i + 1).clamp(0, w_max) as usize;
            let op = row + out_x * 3;
            let ip = row + in_x * 3;
            sr = sr + u32::from(src[ip]) - u32::from(src[op]);
            sg = sg + u32::from(src[ip + 1]) - u32::from(src[op + 1]);
            sb = sb + u32::from(src[ip + 2]) - u32::from(src[op + 2]);
        }
    }
}

fn box_blur_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let denom = (2 * r + 1) as u32;
    let r_i = r as isize;
    let h_max = (h - 1) as isize;
    for x in 0..w {
        let col = x * 3;
        let mut sr = 0u32;
        let mut sg = 0u32;
        let mut sb = 0u32;
        for k in -r_i..=r_i {
            let sy = k.clamp(0, h_max) as usize;
            let p = sy * w * 3 + col;
            sr += u32::from(src[p]);
            sg += u32::from(src[p + 1]);
            sb += u32::from(src[p + 2]);
        }
        for y in 0..h {
            let dp = y * w * 3 + col;
            dst[dp] = (sr / denom) as u8;
            dst[dp + 1] = (sg / denom) as u8;
            dst[dp + 2] = (sb / denom) as u8;

            let out_y = (y as isize - r_i).clamp(0, h_max) as usize;
            let in_y = (y as isize + r_i + 1).clamp(0, h_max) as usize;
            let op = out_y * w * 3 + col;
            let ip = in_y * w * 3 + col;
            sr = sr + u32::from(src[ip]) - u32::from(src[op]);
            sg = sg + u32::from(src[ip + 1]) - u32::from(src[op + 1]);
            sb = sb + u32::from(src[ip + 2]) - u32::from(src[op + 2]);
        }
    }
}

/// 5x7 uppercase bitmap glyphs for "CENSORED". Each entry has 7 rows of 5 bits (MSB = left).
#[inline]
fn glyph_5x7(ch: u8) -> [u8; 7] {
    match ch {
        b'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        b'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        b'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        b'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        b'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        b'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        b'D' => [
            0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
        ],
        _ => [0; 7],
    }
}

const TAPE_TEXT: &[u8] = b"CENSORED";
const GLYPH_W: i32 = 5;
const GLYPH_H: i32 = 7;
const GLYPH_GAP: i32 = 1;
// 8 chars * 5 + 7 gaps * 1 = 47 logical pixels wide, 7 tall.
const TEXT_W: f32 = (TAPE_TEXT.len() as i32 * (GLYPH_W + GLYPH_GAP) - GLYPH_GAP) as f32;
const TEXT_H: f32 = GLYPH_H as f32;

/// Draw a slightly tilted (-8°) banner in `rgb` with a crisp border and bold
/// "CENSORED" text inside the censor box region.
#[allow(clippy::too_many_arguments)]
fn draw_tape(
    rgba: &mut [u8],
    stride: usize,
    frame_w: u32,
    frame_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    rgb: u32,
) {
    let (br, bg, bb) = unpack_rgb(rgb);
    let luma = 0.299 * f32::from(br) + 0.587 * f32::from(bg) + 0.114 * f32::from(bb);
    let (tr, tg, tb) = if luma > 140.0 {
        (17u8, 17u8, 17u8)
    } else {
        (250u8, 250u8, 250u8)
    };
    let (er, eg, eb) = if luma > 140.0 {
        (
            br.saturating_sub(70),
            bg.saturating_sub(70),
            bb.saturating_sub(70),
        )
    } else {
        (
            br.saturating_add(70),
            bg.saturating_add(70),
            bb.saturating_add(70),
        )
    };

    // Slightly tilted (-8 deg). To sample tape-local coords from frame coords,
    // inverse-rotate by +8 deg.
    let angle = (-8.0f32).to_radians();
    let cos_a = angle.cos();
    let sin_a = angle.sin();

    let cx = x as f32 + w as f32 * 0.5;
    let cy = y as f32 + h as f32 * 0.5;
    let half_w = (w as f32 * 0.5).max(4.0);
    let half_h = (h as f32 * 0.5).max(4.0);
    let border = (w.min(h) as f32 * 0.04).clamp(1.5, 4.0);
    let rad = corner_radius(w, h) as f32;

    // Scale text to fit inside the tape with padding.
    let inner_w = (half_w * 2.0 - border * 2.0 - 8.0).max(1.0);
    let inner_h = (half_h * 2.0 - border * 2.0 - 6.0).max(1.0);
    let text_scale = (inner_w / TEXT_W).min(inner_h / TEXT_H);
    let draw_w = TEXT_W * text_scale;
    let draw_h = TEXT_H * text_scale;
    let draw_text = text_scale >= 0.6;

    // Axis-aligned bounding box of the rotated rectangle, clipped to frame.
    let aabb_hw = half_w * cos_a.abs() + half_h * sin_a.abs() + 2.0;
    let aabb_hh = half_w * sin_a.abs() + half_h * cos_a.abs() + 2.0;
    let min_x = (cx - aabb_hw).floor().max(0.0) as u32;
    let max_x = (cx + aabb_hw).ceil().min(frame_w as f32) as u32;
    let min_y = (cy - aabb_hh).floor().max(0.0) as u32;
    let max_y = (cy + aabb_hh).ceil().min(frame_h as f32) as u32;

    for py in min_y..max_y {
        let dy = py as f32 + 0.5 - cy;
        let row = py as usize * stride;
        for px in min_x..max_x {
            let dx = px as f32 + 0.5 - cx;
            // Inverse rotate by -angle (transpose of rotation matrix).
            let u = dx * cos_a + dy * sin_a;
            let v = -dx * sin_a + dy * cos_a;
            let au = u.abs();
            let av = v.abs();
            if au > half_w || av > half_h {
                continue;
            }
            // Rounded corner test in tape-local coordinates.
            if rad > 0.0 && au > half_w - rad && av > half_h - rad {
                let cdx = au - (half_w - rad);
                let cdy = av - (half_h - rad);
                if cdx * cdx + cdy * cdy > rad * rad {
                    continue;
                }
            }
            let p = row + px as usize * 4;
            let on_border = au >= half_w - border
                || av >= half_h - border
                || (rad > 0.0 && au > half_w - rad && av > half_h - rad && {
                    let cdx = au - (half_w - rad);
                    let cdy = av - (half_h - rad);
                    let dist = (cdx * cdx + cdy * cdy).sqrt();
                    dist >= rad - border
                });
            if on_border {
                rgba[p] = er;
                rgba[p + 1] = eg;
                rgba[p + 2] = eb;
                rgba[p + 3] = 255;
                continue;
            }

            let mut is_text = false;
            if draw_text {
                let tx = (u + draw_w * 0.5) / text_scale;
                let ty = (v + draw_h * 0.5) / text_scale;
                if (0.0..TEXT_W).contains(&tx) && (0.0..TEXT_H).contains(&ty) {
                    let ix = tx as i32;
                    let iy = ty as i32;
                    let step = GLYPH_W + GLYPH_GAP;
                    let char_idx = (ix / step) as usize;
                    let col = ix % step;
                    if char_idx < TAPE_TEXT.len() && col < GLYPH_W && (0..GLYPH_H).contains(&iy) {
                        let glyph = glyph_5x7(TAPE_TEXT[char_idx]);
                        is_text = (glyph[iy as usize] >> (GLYPH_W - 1 - col)) & 1 != 0;
                    }
                }
            }

            if is_text {
                rgba[p] = tr;
                rgba[p + 1] = tg;
                rgba[p + 2] = tb;
            } else {
                rgba[p] = br;
                rgba[p + 1] = bg;
                rgba[p + 2] = bb;
            }
            rgba[p + 3] = 255;
        }
    }
}

/// Tight row-copy crop from an RGBA buffer into `dst`.
pub fn crop_rgba(src: &[u8], src_stride: usize, x: u32, y: u32, w: u32, h: u32, dst: &mut Vec<u8>) {
    let row_bytes = w as usize * 4;
    let total = row_bytes.saturating_mul(h as usize);
    dst.resize(total, 0);
    if w == 0 || h == 0 {
        return;
    }
    let x_off = x as usize * 4;
    for ly in 0..h as usize {
        let s_start = (y as usize + ly) * src_stride + x_off;
        let d_start = ly * row_bytes;
        if s_start + row_bytes <= src.len() {
            dst[d_start..d_start + row_bytes].copy_from_slice(&src[s_start..s_start + row_bytes]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_checker(w: u32, h: u32) -> Vec<u8> {
        let mut buf = vec![255u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let p = ((y * w + x) * 4) as usize;
                let v = if ((x / 2) + (y / 2)) % 2 == 0 {
                    240
                } else {
                    16
                };
                buf[p] = v;
                buf[p + 1] = v;
                buf[p + 2] = v;
                buf[p + 3] = 255;
            }
        }
        buf
    }

    fn variance_in(rgba: &[u8], w: u32, x0: u32, y0: u32, rw: u32, rh: u32) -> f64 {
        let mut sum = 0.0;
        let mut sum2 = 0.0;
        let mut n = 0.0;
        for y in y0..y0 + rh {
            for x in x0..x0 + rw {
                let v = f64::from(rgba[((y * w + x) * 4) as usize]);
                sum += v;
                sum2 += v * v;
                n += 1.0;
            }
        }
        let mean = sum / n;
        sum2 / n - mean * mean
    }

    #[test]
    fn solid_censor_fills_inside_and_rounds_corners() {
        let (w, h) = (100u32, 100u32);
        let mut img = vec![0x20u8; (w * h * 4) as usize];
        let region = CensorRegion {
            x: 0.2,
            y: 0.2,
            w: 0.6,
            h: 0.6,
            start_ns: 0,
            end_ns: 1_000,
            style: CensorStyle::Solid { rgb: 0xDC2626 },
        };
        apply_censors_rgba(&mut img, (w * 4) as usize, w, h, 500, &[region]);

        // Center pixel filled with red.
        let c = ((50 * w + 50) * 4) as usize;
        assert_eq!(&img[c..c + 3], &[0xDC, 0x26, 0x26]);

        // Outside pixel untouched.
        let o = ((5 * w + 5) * 4) as usize;
        assert_eq!(&img[o..o + 3], &[0x20, 0x20, 0x20]);

        // Exact top-left corner of the box is rounded off (untouched).
        let corner = ((20 * w + 20) * 4) as usize;
        assert_eq!(&img[corner..corner + 3], &[0x20, 0x20, 0x20]);
    }

    #[test]
    fn blur_censor_reduces_variance_inside_and_keeps_outside() {
        let (w, h) = (120u32, 120u32);
        let orig = make_checker(w, h);
        let mut img = orig.clone();
        let region = CensorRegion {
            x: 0.25,
            y: 0.25,
            w: 0.5,
            h: 0.5,
            start_ns: 100,
            end_ns: 500,
            style: CensorStyle::Blur,
        };
        apply_censors_rgba(&mut img, (w * 4) as usize, w, h, 300, &[region]);

        let before = variance_in(&orig, w, 40, 40, 40, 40);
        let after = variance_in(&img, w, 40, 40, 40, 40);
        assert!(after < before * 0.25, "blur variance {after} vs {before}");

        // Outside pixels completely untouched.
        for y in 0..20 {
            for x in 0..w {
                let p = ((y * w + x) * 4) as usize;
                assert_eq!(&img[p..p + 4], &orig[p..p + 4]);
            }
        }
    }

    #[test]
    fn blur_grows_with_the_box_and_the_picture_and_the_preview_matches() {
        // A name tag, a big box, and the same big box in a 4K picture.
        assert_eq!(blur_radius(300, 40, 1080), 20);
        assert_eq!(blur_radius(576, 216, 1080), 54);
        assert_eq!(blur_radius(1152, 432, 2160), 108);
        assert_eq!(blur_radius(1920, 1080, 1080), 90);
        assert!(blur_radius(3, 3, 1080) <= 3);

        let (w, h) = (480u32, 270u32);
        let orig = make_checker(w, h);
        let region = CensorRegion {
            x: 0.2,
            y: 0.2,
            w: 0.5,
            h: 0.5,
            start_ns: 0,
            end_ns: 1,
            style: CensorStyle::Blur,
        };
        let mut img = orig.clone();
        let regions = [region];
        apply_censors_rgba(&mut img, (w * 4) as usize, w, h, 0, &regions);
        let (small, sw, sh) = blurred_small(&orig, (w * 4) as usize, (w, h), &regions[0]).unwrap();
        assert_eq!(small.len(), (sw * sh * 4) as usize);
        assert!(sw < w / 4 && sh < h / 4, "{sw}x{sh}");
        // The middle of both has nearly the same colour.
        let full = (((h * 45 / 100) * w + w * 45 / 100) * 4) as usize;
        let mid = ((sh / 2 * sw + sw / 2) * 4) as usize;
        for c in 0..3 {
            let (a, b) = (i32::from(img[full + c]), i32::from(small[mid + c]));
            assert!((a - b).abs() < 25, "{a} {b}");
        }
        assert!(blurred_small(&orig[..100], (w * 4) as usize, (w, h), &regions[0]).is_none());
    }

    #[test]
    fn tape_censor_renders_colored_banner_and_text() {
        let (w, h) = (240u32, 120u32);
        let mut img = vec![0x10u8; (w * h * 4) as usize];
        let region = CensorRegion {
            x: 0.1,
            y: 0.2,
            w: 0.8,
            h: 0.6,
            start_ns: 0,
            end_ns: 1000,
            style: CensorStyle::Tape {
                rgb: DEFAULT_TAPE_RGB,
            },
        };
        apply_censors_rgba(&mut img, (w * 4) as usize, w, h, 0, &[region]);

        let mut saw_tape = false;
        let mut saw_text = false;
        for y in 24..96 {
            for x in 24..216 {
                let p = ((y * w + x) * 4) as usize;
                let px = [img[p], img[p + 1], img[p + 2]];
                if px == [0xDC, 0x26, 0x26] {
                    saw_tape = true;
                }
                if px == [250, 250, 250] {
                    saw_text = true;
                }
            }
        }
        assert!(saw_tape, "expected tape background color");
        assert!(saw_text, "expected high-contrast CENSORED text");
    }

    #[test]
    fn censor_time_range_gates_application() {
        let (w, h) = (64u32, 64u32);
        let orig = vec![0x11u8; (w * h * 4) as usize];
        let mut img = orig.clone();
        let region = CensorRegion {
            x: 0.2,
            y: 0.2,
            w: 0.6,
            h: 0.6,
            start_ns: 1000,
            end_ns: 2000,
            style: CensorStyle::Solid { rgb: 0x000000 },
        };
        apply_censors_rgba(
            &mut img,
            (w * 4) as usize,
            w,
            h,
            999,
            std::slice::from_ref(&region),
        );
        assert_eq!(img, orig);
        apply_censors_rgba(
            &mut img,
            (w * 4) as usize,
            w,
            h,
            2001,
            std::slice::from_ref(&region),
        );
        assert_eq!(img, orig);
        apply_censors_rgba(&mut img, (w * 4) as usize, w, h, 1000, &[region]);
        assert_ne!(img, orig);
    }

    #[test]
    fn crop_rgba_copies_exact_subrect() {
        let (w, h) = (8u32, 8u32);
        let mut src = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let p = ((y * w + x) * 4) as usize;
                src[p] = x as u8;
                src[p + 1] = y as u8;
                src[p + 2] = 99;
                src[p + 3] = 255;
            }
        }
        let mut dst = Vec::new();
        crop_rgba(&src, (w * 4) as usize, 2, 3, 4, 2, &mut dst);
        assert_eq!(dst.len(), 4 * 2 * 4);
        assert_eq!(&dst[0..4], &[2, 3, 99, 255]);
        assert_eq!(&dst[12..16], &[5, 3, 99, 255]);
        assert_eq!(&dst[16..20], &[2, 4, 99, 255]);
        assert_eq!(&dst[28..32], &[5, 4, 99, 255]);
    }
}
