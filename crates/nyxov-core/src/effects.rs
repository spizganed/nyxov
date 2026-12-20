//! Shared video effects data model (censors, crop/zoom, speed).
//!
//! Used by `nyxov-core` IPC (`ShrinkEdit`), `nyxov-encode` (`ExportOptions`,
//! `ShrinkOptions`), and `nyxov-daemon` (`shrink_job`).

use serde::{Deserialize, Serialize};

/// Default tape banner color (red `#DC2626`).
pub const DEFAULT_TAPE_RGB: u32 = 0xDC2626;
/// Minimum supported playback speed multiplier.
pub const MIN_SPEED: f32 = 0.25;
/// Maximum supported playback speed multiplier.
pub const MAX_SPEED: f32 = 2.0;
/// Minimum cropped dimension in pixels (aligned to even).
pub const MIN_CROP_DIM: u32 = 16;

fn default_speed() -> f32 {
    1.0
}

#[inline]
fn eq_f32(a: f32, b: f32) -> bool {
    if a == 0.0 && b == 0.0 {
        true
    } else {
        a.to_bits() == b.to_bits()
    }
}

/// Visual style of a censor box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CensorStyle {
    /// Fast separable box blur inside the rounded box.
    Blur,
    /// Solid fill color (`0xRRGGBB`).
    Solid { rgb: u32 },
    /// Slightly tilted banner in `rgb` (`0xRRGGBB`) with "CENSORED" text.
    Tape { rgb: u32 },
}

/// A timed, normalized rectangular censor region.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CensorRegion {
    /// Left edge normalized to `0.0..=1.0`.
    pub x: f32,
    /// Top edge normalized to `0.0..=1.0`.
    pub y: f32,
    /// Width normalized to `0.0..=1.0`.
    pub w: f32,
    /// Height normalized to `0.0..=1.0`.
    pub h: f32,
    /// Inclusive start timestamp in nanoseconds (source timeline).
    pub start_ns: i64,
    /// Inclusive end timestamp in nanoseconds (source timeline).
    pub end_ns: i64,
    /// Visual style to draw inside the region.
    pub style: CensorStyle,
}

impl CensorRegion {
    /// Whether this censor is active at source timestamp `pts_ns`.
    #[inline]
    pub fn is_active(&self, pts_ns: i64) -> bool {
        pts_ns >= self.start_ns && pts_ns <= self.end_ns
    }

    /// Convert normalized coordinates to clamped pixel bounds `(x, y, w, h)`.
    /// Returns `None` if the region is empty or non-finite.
    pub fn to_pixels(&self, frame_w: u32, frame_h: u32) -> Option<(u32, u32, u32, u32)> {
        if frame_w == 0 || frame_h == 0 {
            return None;
        }
        if !self.x.is_finite() || !self.y.is_finite() || !self.w.is_finite() || !self.h.is_finite()
        {
            return None;
        }
        let x0 = (self.x.clamp(0.0, 1.0) * frame_w as f32).round() as u32;
        let y0 = (self.y.clamp(0.0, 1.0) * frame_h as f32).round() as u32;
        let x1 = ((self.x + self.w).clamp(0.0, 1.0) * frame_w as f32).round() as u32;
        let y1 = ((self.y + self.h).clamp(0.0, 1.0) * frame_h as f32).round() as u32;
        let x0 = x0.min(frame_w);
        let y0 = y0.min(frame_h);
        let w = x1.saturating_sub(x0).min(frame_w - x0);
        let h = y1.saturating_sub(y0).min(frame_h - y0);
        (w > 0 && h > 0).then_some((x0, y0, w, h))
    }
}

impl PartialEq for CensorRegion {
    fn eq(&self, other: &Self) -> bool {
        eq_f32(self.x, other.x)
            && eq_f32(self.y, other.y)
            && eq_f32(self.w, other.w)
            && eq_f32(self.h, other.h)
            && self.start_ns == other.start_ns
            && self.end_ns == other.end_ns
            && self.style == other.style
    }
}

impl Eq for CensorRegion {}

/// Normalized crop rectangle in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CropRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl CropRect {
    /// Whether this crop covers effectively the entire frame.
    pub fn is_full_frame(&self) -> bool {
        if !self.x.is_finite() || !self.y.is_finite() || !self.w.is_finite() || !self.h.is_finite()
        {
            return true;
        }
        let x = self.x.clamp(0.0, 1.0);
        let y = self.y.clamp(0.0, 1.0);
        let w = self.w.clamp(0.0, 1.0 - x);
        let h = self.h.clamp(0.0, 1.0 - y);
        x <= 1e-4 && y <= 1e-4 && w >= 1.0 - 1e-4 && h >= 1.0 - 1e-4
    }

    /// Convert to even-aligned pixel rectangle `(x, y, w, h)` with
    /// `w >= 16 && h >= 16`, or `None` if effectively full frame or invalid.
    pub fn to_even_pixels(&self, frame_w: u32, frame_h: u32) -> Option<(u32, u32, u32, u32)> {
        if frame_w < MIN_CROP_DIM || frame_h < MIN_CROP_DIM {
            return None;
        }
        if !self.x.is_finite() || !self.y.is_finite() || !self.w.is_finite() || !self.h.is_finite()
        {
            return None;
        }
        let x = self.x.clamp(0.0, 1.0);
        let y = self.y.clamp(0.0, 1.0);
        let w = self.w.clamp(0.0, 1.0 - x);
        let h = self.h.clamp(0.0, 1.0 - y);

        let fw_even = frame_w & !1;
        let fh_even = frame_h & !1;
        let px = ((x * frame_w as f32).round() as u32) & !1;
        let py = ((y * frame_h as f32).round() as u32) & !1;
        let max_w = fw_even.saturating_sub(px);
        let max_h = fh_even.saturating_sub(py);
        let pw = (((w * frame_w as f32).round() as u32) & !1).min(max_w);
        let ph = (((h * frame_h as f32).round() as u32) & !1).min(max_h);

        if pw < MIN_CROP_DIM || ph < MIN_CROP_DIM {
            return None;
        }
        if px == 0 && py == 0 && pw >= fw_even && ph >= fh_even {
            return None;
        }
        Some((px, py, pw, ph))
    }
}

impl PartialEq for CropRect {
    fn eq(&self, other: &Self) -> bool {
        eq_f32(self.x, other.x)
            && eq_f32(self.y, other.y)
            && eq_f32(self.w, other.w)
            && eq_f32(self.h, other.h)
    }
}

impl Eq for CropRect {}

/// Non-destructive video effects applied during export or shrink.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoEffects {
    /// Timed censor boxes (blur, solid fill, or tape banner).
    #[serde(default)]
    pub censors: Vec<CensorRegion>,
    /// Optional normalized crop rectangle.
    #[serde(default)]
    pub crop: Option<CropRect>,
    /// Playback speed multiplier (`0.25..=2.0`, default `1.0`).
    #[serde(default = "default_speed")]
    pub speed: f32,
}

impl Default for VideoEffects {
    fn default() -> Self {
        Self {
            censors: Vec::new(),
            crop: None,
            speed: 1.0,
        }
    }
}

impl VideoEffects {
    /// Clamped, finite playback speed multiplier in `0.25..=2.0`.
    #[inline]
    pub fn effective_speed(&self) -> f32 {
        if self.speed.is_finite() {
            self.speed.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        }
    }

    /// Whether speed differs materially from `1.0`.
    #[inline]
    pub fn has_speed_change(&self) -> bool {
        (self.effective_speed() - 1.0).abs() > 1e-3
    }

    /// True when no censors, no effective crop, and speed is ~1.0.
    pub fn is_empty(&self) -> bool {
        self.censors.is_empty()
            && self.crop.is_none_or(|c| c.is_full_frame())
            && !self.has_speed_change()
    }
}

impl PartialEq for VideoEffects {
    fn eq(&self, other: &Self) -> bool {
        self.censors == other.censors && self.crop == other.crop && eq_f32(self.speed, other.speed)
    }
}

impl Eq for VideoEffects {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_effects_is_empty_checks_all_fields() {
        let empty = VideoEffects::default();
        assert!(empty.is_empty());
        assert!(!empty.has_speed_change());

        let full_crop = VideoEffects {
            crop: Some(CropRect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            }),
            ..Default::default()
        };
        assert!(full_crop.is_empty());

        let near_one_speed = VideoEffects {
            speed: 1.0005,
            ..Default::default()
        };
        assert!(near_one_speed.is_empty());

        let with_speed = VideoEffects {
            speed: 0.5,
            ..Default::default()
        };
        assert!(!with_speed.is_empty());
        assert!(with_speed.has_speed_change());

        let with_crop = VideoEffects {
            crop: Some(CropRect {
                x: 0.1,
                y: 0.1,
                w: 0.5,
                h: 0.5,
            }),
            ..Default::default()
        };
        assert!(!with_crop.is_empty());

        let with_censor = VideoEffects {
            censors: vec![CensorRegion {
                x: 0.1,
                y: 0.2,
                w: 0.3,
                h: 0.1,
                start_ns: 0,
                end_ns: 1_000_000_000,
                style: CensorStyle::Blur,
            }],
            ..Default::default()
        };
        assert!(!with_censor.is_empty());
    }

    #[test]
    fn crop_to_even_pixels_aligns_and_rejects_full_or_tiny() {
        let full = CropRect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        };
        assert_eq!(full.to_even_pixels(1920, 1080), None);

        let sub = CropRect {
            x: 0.25,
            y: 0.25,
            w: 0.5,
            h: 0.5,
        };
        assert_eq!(sub.to_even_pixels(1920, 1080), Some((480, 270, 960, 540)));

        // Odd input dimensions round to even.
        let odd = CropRect {
            x: 0.101,
            y: 0.101,
            w: 0.333,
            h: 0.333,
        };
        let (x, y, w, h) = odd.to_even_pixels(641, 361).unwrap();
        assert_eq!((x % 2, y % 2, w % 2, h % 2), (0, 0, 0, 0));
        assert!(w >= MIN_CROP_DIM && h >= MIN_CROP_DIM);

        // Too small.
        let tiny = CropRect {
            x: 0.5,
            y: 0.5,
            w: 0.001,
            h: 0.001,
        };
        assert_eq!(tiny.to_even_pixels(1920, 1080), None);

        // Non-finite.
        let bad = CropRect {
            x: f32::NAN,
            y: 0.0,
            w: 0.5,
            h: 0.5,
        };
        assert_eq!(bad.to_even_pixels(1920, 1080), None);
    }
}
