//! Platform-free parts of the DXGI backend: error classes, the mouse
//! cursor overlay, and the frame buffer pool. Unit tests run on any host.

use std::sync::Arc;

/// `DXGI_ERROR_ACCESS_LOST`: mode switch, secure desktop, fullscreen app.
pub(crate) const HR_ACCESS_LOST: i32 = 0x887A_0026_u32 as i32;
/// `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE`: too many duplications or the
/// desktop is not available for now.
pub(crate) const HR_NOT_CURRENTLY_AVAILABLE: i32 = 0x887A_0022_u32 as i32;
/// `DXGI_ERROR_SESSION_DISCONNECTED`: remote session or fast user switch.
pub(crate) const HR_SESSION_DISCONNECTED: i32 = 0x887A_0028_u32 as i32;
/// `E_ACCESSDENIED`: `DuplicateOutput` on the secure desktop (Win+L, UAC).
pub(crate) const HR_E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;

/// `true` for errors that end when the user unlocks, answers the UAC
/// prompt or the machine wakes. The backend retries them and does not stop.
pub(crate) fn is_transient(hr: i32) -> bool {
    matches!(
        hr,
        HR_ACCESS_LOST | HR_NOT_CURRENTLY_AVAILABLE | HR_SESSION_DISCONNECTED | HR_E_ACCESSDENIED
    )
}

/// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShapeKind {
    /// 1 bpp AND mask, then 1 bpp XOR mask; `height` counts both masks.
    Monochrome,
    /// 32 bpp BGRA with straight alpha.
    Color,
    /// 32 bpp BGR; alpha 0 replaces the pixel, alpha 0xFF XORs it.
    MaskedColor,
}

impl ShapeKind {
    pub(crate) fn from_dxgi(t: u32) -> Option<Self> {
        match t {
            1 => Some(Self::Monochrome),
            2 => Some(Self::Color),
            4 => Some(Self::MaskedColor),
            _ => None,
        }
    }
}

/// A pointer shape from `GetFramePointerShape`.
#[derive(Debug, Clone)]
pub(crate) struct PointerShape {
    kind: ShapeKind,
    width: usize,
    /// Visible rows (half the DXGI height for monochrome).
    height: usize,
    pitch: usize,
    data: Vec<u8>,
}

impl PointerShape {
    /// `None` when the type is unknown or `data` is too short.
    pub(crate) fn new(
        kind: u32,
        width: u32,
        height: u32,
        pitch: u32,
        data: Vec<u8>,
    ) -> Option<Self> {
        let kind = ShapeKind::from_dxgi(kind)?;
        let (width, height, pitch) = (width as usize, height as usize, pitch as usize);
        let min_pitch = match kind {
            ShapeKind::Monochrome => width.div_ceil(8),
            _ => width * 4,
        };
        if pitch < min_pitch || data.len() < pitch * height {
            return None;
        }
        let height = if kind == ShapeKind::Monochrome {
            height / 2
        } else {
            height
        };
        Some(Self {
            kind,
            width,
            height,
            pitch,
            data,
        })
    }
}

/// The current pointer: shape, position (top-left of the shape in output
/// pixels) and visibility.
#[derive(Debug, Clone, Default)]
pub(crate) struct Cursor {
    pub shape: Option<PointerShape>,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
}

impl Cursor {
    /// Draws the pointer onto a BGRA frame of `fw`x`fh` pixels with
    /// `stride` bytes per row. Parts outside the frame are clipped.
    pub(crate) fn blend(&self, frame: &mut [u8], fw: u32, fh: u32, stride: usize) {
        let Some(s) = self.shape.as_ref().filter(|_| self.visible) else {
            return;
        };
        let clip = |pos: i32, len: usize, max: u32| {
            let start = (-i64::from(pos)).clamp(0, len as i64) as usize;
            let end = (i64::from(max) - i64::from(pos)).clamp(0, len as i64) as usize;
            start..end.max(start)
        };
        let cols = clip(self.x, s.width, fw);
        for row in clip(self.y, s.height, fh) {
            let fy = (self.y + row as i32) as usize;
            let line = &mut frame[fy * stride..];
            for col in cols.clone() {
                let fx = (self.x + col as i32) as usize;
                let d = &mut line[fx * 4..fx * 4 + 3];
                match s.kind {
                    ShapeKind::Monochrome => {
                        let bit = 0x80u8 >> (col % 8);
                        let and = s.data[row * s.pitch + col / 8] & bit != 0;
                        let xor = s.data[(row + s.height) * s.pitch + col / 8] & bit != 0;
                        for c in d {
                            let v = if and { *c } else { 0 };
                            *c = if xor { !v } else { v };
                        }
                    }
                    ShapeKind::Color => {
                        let p = &s.data[row * s.pitch + col * 4..][..4];
                        let a = u32::from(p[3]);
                        for (c, &src) in d.iter_mut().zip(p) {
                            *c = ((u32::from(src) * a + u32::from(*c) * (255 - a) + 127) / 255)
                                as u8;
                        }
                    }
                    ShapeKind::MaskedColor => {
                        let p = &s.data[row * s.pitch + col * 4..][..4];
                        if p[3] == 0 {
                            d.copy_from_slice(&p[..3]);
                        } else {
                            for (c, &src) in d.iter_mut().zip(p) {
                                *c ^= src;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Buffers that the pool keeps. The channel holds 3 frames and the
/// consumer keeps about 2 more.
const POOL_MAX: usize = 6;

/// Returns the index of a pool buffer of `len` bytes that no consumer
/// holds, so the caller can write it with `Arc::get_mut`. Allocates when
/// all buffers are in use.
pub(crate) fn pool_take(pool: &mut Vec<Arc<Vec<u8>>>, len: usize) -> usize {
    pool.retain(|b| b.len() == len);
    if let Some(i) = pool.iter_mut().position(|b| Arc::get_mut(b).is_some()) {
        return i;
    }
    if pool.len() >= POOL_MAX {
        pool.remove(0);
    }
    pool.push(Arc::new(vec![0; len]));
    pool.len() - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_errors() {
        for hr in [
            HR_ACCESS_LOST,
            HR_NOT_CURRENTLY_AVAILABLE,
            HR_SESSION_DISCONNECTED,
            HR_E_ACCESSDENIED,
        ] {
            assert!(is_transient(hr), "{hr:#x}");
        }
        // DXGI_ERROR_DEVICE_REMOVED, E_INVALIDARG, S_OK.
        for hr in [0x887A_0005_u32 as i32, 0x8007_0057_u32 as i32, 0] {
            assert!(!is_transient(hr), "{hr:#x}");
        }
    }

    fn frame(w: usize, h: usize, px: [u8; 4]) -> Vec<u8> {
        px.repeat(w * h)
    }

    fn px(f: &[u8], stride: usize, x: usize, y: usize) -> [u8; 4] {
        f[y * stride + x * 4..][..4].try_into().unwrap()
    }

    fn cursor(kind: u32, w: u32, h: u32, pitch: u32, data: Vec<u8>, x: i32, y: i32) -> Cursor {
        Cursor {
            shape: Some(PointerShape::new(kind, w, h, pitch, data).unwrap()),
            x,
            y,
            visible: true,
        }
    }

    #[test]
    fn color_blends_straight_alpha_and_clips() {
        // 2x1: opaque red, half-transparent white.
        let data = vec![0, 0, 255, 255, 255, 255, 255, 128];
        let mut f = frame(3, 2, [0, 0, 0, 7]);
        cursor(2, 2, 1, 8, data.clone(), 1, 1).blend(&mut f, 3, 2, 12);
        assert_eq!(px(&f, 12, 1, 1), [0, 0, 255, 7]);
        assert_eq!(px(&f, 12, 2, 1), [128, 128, 128, 7]);
        assert_eq!(px(&f, 12, 0, 0), [0, 0, 0, 7]);
        // Off the left and right edges: only the in-frame pixels change.
        let mut f = frame(3, 2, [0, 0, 0, 0]);
        cursor(2, 2, 1, 8, data.clone(), -1, 0).blend(&mut f, 3, 2, 12);
        assert_eq!(px(&f, 12, 0, 0), [128, 128, 128, 0]);
        let mut f = frame(3, 2, [0, 0, 0, 0]);
        cursor(2, 2, 1, 8, data.clone(), 2, 0).blend(&mut f, 3, 2, 12);
        assert_eq!(px(&f, 12, 2, 0), [0, 0, 255, 0]);
        // Fully outside or hidden: nothing changes.
        let mut f = frame(3, 2, [1, 2, 3, 4]);
        let before = f.clone();
        cursor(2, 2, 1, 8, data.clone(), 5, 5).blend(&mut f, 3, 2, 12);
        cursor(2, 2, 1, 8, data.clone(), -9, -9).blend(&mut f, 3, 2, 12);
        let mut hidden = cursor(2, 2, 1, 8, data, 0, 0);
        hidden.visible = false;
        hidden.blend(&mut f, 3, 2, 12);
        assert_eq!(f, before);
    }

    #[test]
    fn monochrome_and_xor_masks() {
        // 4x1 pixels -> DXGI height 2 (AND row, XOR row), pitch 1.
        // Pixels: (and,xor) = (0,0) black, (0,1) white, (1,0) keep, (1,1) invert.
        let and = 0b0011_0000;
        let xor = 0b0101_0000;
        let mut f = frame(4, 1, [10, 20, 30, 40]);
        cursor(1, 4, 2, 1, vec![and, xor], 0, 0).blend(&mut f, 4, 1, 16);
        assert_eq!(px(&f, 16, 0, 0), [0, 0, 0, 40]);
        assert_eq!(px(&f, 16, 1, 0), [255, 255, 255, 40]);
        assert_eq!(px(&f, 16, 2, 0), [10, 20, 30, 40]);
        assert_eq!(px(&f, 16, 3, 0), [245, 235, 225, 40]);
    }

    #[test]
    fn masked_color_replaces_or_xors() {
        let data = vec![1, 2, 3, 0, 0xFF, 0x0F, 0, 0xFF];
        let mut f = frame(2, 1, [0x10, 0x10, 0x10, 9]);
        cursor(4, 2, 1, 8, data, 0, 0).blend(&mut f, 2, 1, 8);
        assert_eq!(px(&f, 8, 0, 0), [1, 2, 3, 9]);
        assert_eq!(px(&f, 8, 1, 0), [0xEF, 0x1F, 0x10, 9]);
    }

    #[test]
    fn shape_rejects_bad_input() {
        assert!(PointerShape::new(3, 1, 1, 4, vec![0; 4]).is_none());
        assert!(PointerShape::new(2, 2, 2, 8, vec![0; 15]).is_none());
        assert!(PointerShape::new(2, 2, 1, 4, vec![0; 8]).is_none());
        assert!(PointerShape::new(1, 9, 2, 1, vec![0; 2]).is_none());
    }

    #[test]
    fn pool_reuses_free_buffers() {
        let mut pool = Vec::new();
        let i = pool_take(&mut pool, 8);
        let held = Arc::clone(&pool[i]);
        // In use: a second buffer.
        let j = pool_take(&mut pool, 8);
        assert_ne!(i, j);
        assert_eq!(pool.len(), 2);
        drop(held);
        // Both free now: reuse, no growth.
        pool_take(&mut pool, 8);
        assert_eq!(pool.len(), 2);
        // A new size drops the old buffers.
        pool_take(&mut pool, 4);
        assert_eq!(pool.len(), 1);
        // Never more than POOL_MAX.
        let held: Vec<_> = (0..10)
            .map(|_| {
                let k = pool_take(&mut pool, 4);
                Arc::clone(&pool[k])
            })
            .collect();
        assert!(pool.len() <= POOL_MAX);
        drop(held);
    }
}
