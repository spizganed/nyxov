//! Platform-free parts of the DXGI backend: error classes and the mouse
//! cursor overlay. Unit tests run on any host.

/// `DXGI_ERROR_NOT_FOUND`: output disappeared during hot-swap.
pub(crate) const HR_NOT_FOUND: i32 = 0x887A_0002_u32 as i32;
/// `DXGI_ERROR_DEVICE_REMOVED`: GPU reset or driver restart.
pub(crate) const HR_DEVICE_REMOVED: i32 = 0x887A_0005_u32 as i32;
/// `DXGI_ERROR_DEVICE_RESET`: GPU command reset.
pub(crate) const HR_DEVICE_RESET: i32 = 0x887A_0007_u32 as i32;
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
/// prompt, reconnects a monitor, or the machine wakes. The backend retries
/// them and does not stop.
pub(crate) fn is_transient(hr: i32) -> bool {
    matches!(
        hr,
        HR_NOT_FOUND
            | HR_DEVICE_REMOVED
            | HR_DEVICE_RESET
            | HR_ACCESS_LOST
            | HR_NOT_CURRENTLY_AVAILABLE
            | HR_SESSION_DISCONNECTED
            | HR_E_ACCESSDENIED
    )
}

/// `true` when the existing D3D11 device cannot be reused and must be dropped.
pub(crate) fn is_device_lost(hr: i32) -> bool {
    matches!(hr, HR_DEVICE_REMOVED | HR_DEVICE_RESET)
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
        self.blend_at(frame, (0, 0), fw, fh, stride);
    }

    /// The part of the pointer inside a `fw`x`fh` frame, as `(x, y, w, h)`.
    /// `None` when nothing of it is drawn.
    pub(crate) fn rect(&self, fw: u32, fh: u32) -> Option<(u32, u32, u32, u32)> {
        let s = self.shape.as_ref().filter(|_| self.visible)?;
        let x0 = self.x.clamp(0, fw as i32);
        let y0 = self.y.clamp(0, fh as i32);
        let x1 = (i64::from(self.x) + s.width as i64).clamp(0, i64::from(fw)) as i32;
        let y1 = (i64::from(self.y) + s.height as i64).clamp(0, i64::from(fh)) as i32;
        (x1 > x0 && y1 > y0).then(|| (x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// Like `blend`, for a frame whose top-left pixel is at `origin` in
    /// output pixels (a part of the output).
    pub(crate) fn blend_at(
        &self,
        frame: &mut [u8],
        origin: (u32, u32),
        fw: u32,
        fh: u32,
        stride: usize,
    ) {
        let Some(s) = self.shape.as_ref().filter(|_| self.visible) else {
            return;
        };
        let (px, py) = (self.x - origin.0 as i32, self.y - origin.1 as i32);
        let clip = |pos: i32, len: usize, max: u32| {
            let start = (-i64::from(pos)).clamp(0, len as i64) as usize;
            let end = (i64::from(max) - i64::from(pos)).clamp(0, len as i64) as usize;
            start..end.max(start)
        };
        let cols = clip(px, s.width, fw);
        for row in clip(py, s.height, fh) {
            let fy = (py + row as i32) as usize;
            let line = &mut frame[fy * stride..];
            for col in cols.clone() {
                let fx = (px + col as i32) as usize;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_errors() {
        for hr in [
            HR_NOT_FOUND,
            HR_DEVICE_REMOVED,
            HR_DEVICE_RESET,
            HR_ACCESS_LOST,
            HR_NOT_CURRENTLY_AVAILABLE,
            HR_SESSION_DISCONNECTED,
            HR_E_ACCESSDENIED,
        ] {
            assert!(is_transient(hr), "{hr:#x}");
        }
        // E_INVALIDARG, S_OK.
        for hr in [0x8007_0057_u32 as i32, 0] {
            assert!(!is_transient(hr), "{hr:#x}");
        }
        assert!(is_device_lost(HR_DEVICE_REMOVED));
        assert!(is_device_lost(HR_DEVICE_RESET));
        assert!(!is_device_lost(HR_ACCESS_LOST));
        assert!(!is_device_lost(HR_NOT_FOUND));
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
    fn blend_at_a_cut_out_rect_matches_the_full_frame() {
        // 2x2 colour pointer at (2, 1) on a 5x3 frame, half off the bottom.
        let data = vec![0, 0, 255, 255, 9, 9, 9, 128, 255, 0, 0, 64, 1, 2, 3, 255];
        let c = cursor(2, 2, 2, 8, data, 2, 2);
        assert_eq!(c.rect(5, 3), Some((2, 2, 2, 1)));
        let mut full = frame(5, 3, [40, 50, 60, 255]);
        c.blend(&mut full, 5, 3, 20);
        let (x, y, w, h) = c.rect(5, 3).unwrap();
        let mut part = frame(w as usize, h as usize, [40, 50, 60, 255]);
        c.blend_at(&mut part, (x, y), w, h, w as usize * 4);
        for (r, cc) in [(0, 0), (0, 1)] {
            assert_eq!(
                px(&part, w as usize * 4, cc, r),
                px(&full, 20, x as usize + cc, y as usize + r)
            );
        }
        // Hidden or fully off the frame: nothing to draw.
        assert_eq!(cursor(2, 2, 2, 8, vec![0; 16], 5, 0).rect(5, 3), None);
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
}
