//! Frame types that capture backends produce.

#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
use std::sync::Arc;

/// Builds a DRM fourcc code from four ASCII bytes.
pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

/// DRM fourcc codes that Nyxov capture can produce.
///
/// DRM names give the order of a little-endian 32-bit word. `ARGB8888`
/// has the bytes B, G, R, A in memory ("BGRA" for a CPU consumer).
pub mod drm {
    use super::fourcc;

    /// Memory bytes B, G, R, X.
    pub const XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
    /// Memory bytes B, G, R, A.
    pub const ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
    /// Memory bytes R, G, B, X.
    pub const XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
    /// Memory bytes R, G, B, A.
    pub const ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
    /// Memory bytes X, R, G, B.
    pub const BGRX8888: u32 = fourcc(b'B', b'X', b'2', b'4');
    /// Memory bytes A, R, G, B.
    pub const BGRA8888: u32 = fourcc(b'B', b'A', b'2', b'4');
    /// Memory bytes X, B, G, R.
    pub const RGBX8888: u32 = fourcc(b'R', b'X', b'2', b'4');
    /// Memory bytes A, B, G, R.
    pub const RGBA8888: u32 = fourcc(b'R', b'A', b'2', b'4');
    /// 10 bits per color, 2 bits unused or alpha. Only KMS scanout buffers.
    pub const XRGB2101010: u32 = fourcc(b'X', b'R', b'3', b'0');
    pub const ARGB2101010: u32 = fourcc(b'A', b'R', b'3', b'0');
    pub const XBGR2101010: u32 = fourcc(b'X', b'B', b'3', b'0');
    pub const ABGR2101010: u32 = fourcc(b'A', b'B', b'3', b'0');
    /// Y plane, then an interleaved UV plane at half resolution.
    pub const NV12: u32 = fourcc(b'N', b'V', b'1', b'2');

    /// Linear layout (no tiling).
    pub const MOD_LINEAR: u64 = 0;
    /// No explicit modifier. The driver picks the layout (implicit modifier).
    pub const MOD_INVALID: u64 = (1 << 56) - 1;
}

/// Returns a printable name for a DRM fourcc code, for example `XR24`.
pub fn fourcc_name(code: u32) -> String {
    code.to_le_bytes()
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

/// Returns the bytes per pixel of a packed DRM format. NV12 and unknown
/// formats return `None`.
pub fn packed_bytes_per_pixel(drm_fourcc: u32) -> Option<u32> {
    match drm_fourcc {
        drm::XRGB8888
        | drm::ARGB8888
        | drm::XBGR8888
        | drm::ABGR8888
        | drm::BGRX8888
        | drm::BGRA8888
        | drm::RGBX8888
        | drm::RGBA8888 => Some(4),
        _ => None,
    }
}

/// Pixel data of one frame.
#[derive(Debug)]
pub enum FrameData {
    /// CPU memory. The backend copies the pixels out of the shared buffer.
    Shm {
        /// Pixel rows. Each row is `stride` bytes. The encoder shares the
        /// buffer with the frame (no copy) and repeats it in idle slots.
        bytes: Arc<Vec<u8>>,
        /// Bytes from the start of one row to the start of the next row.
        stride: u32,
    },
    /// GPU memory. One entry for each plane. The fds are duplicates that
    /// this frame owns.
    #[cfg(target_os = "linux")]
    DmaBuf {
        /// One fd for each plane. Planes can share the same buffer.
        fds: Vec<OwnedFd>,
        /// Byte offset of each plane in its buffer.
        offsets: Vec<u32>,
        /// Row stride of each plane.
        strides: Vec<u32>,
        /// DRM format modifier of the buffer.
        modifier: u64,
        /// The producer buffer. It goes back to the producer when the frame
        /// drops. Drop the frame only after the GPU read of the buffer is
        /// complete.
        hold: Option<BufferHold>,
        /// The acquire point of explicit sync. The producer may still write
        /// into the buffer until it signals. `None`: no explicit sync.
        acquire: Option<AcquirePoint>,
        /// The mouse pointer to draw on the picture. `None`: it is hidden,
        /// or the producer has drawn it.
        cursor: Option<Cursor>,
    },
    /// GPU memory on Windows: a BGRA texture on the D3D11 device of the
    /// capture. The consumer reads or copies it on the same device.
    #[cfg(windows)]
    D3d11 {
        texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        /// The texture goes back to the capture pool when the frame drops.
        /// Drop it after the copy is queued on the device (the capture
        /// writes the texture again only through the same device), or after
        /// the encoder has read the texture.
        hold: BufferHold,
    },
}

/// The pixels of a mouse pointer: B, G, R, A bytes, premultiplied, without
/// padding.
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
pub struct CursorImage {
    /// Another number for each new image.
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// A mouse pointer on a picture.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    pub image: Arc<CursorImage>,
    /// Left, top, width and height as parts of the picture size.
    pub rect: [f32; 4],
}

/// Waits for the producer to finish its GPU write into a DMA-BUF. The
/// consumer waits before it reads the buffer, off the capture thread.
#[cfg(target_os = "linux")]
pub struct AcquirePoint(Box<dyn Fn(u64) -> Result<(), i32> + Send>);

#[cfg(target_os = "linux")]
impl AcquirePoint {
    /// `wait` waits up to its argument in ms and returns the errno on a
    /// failure (`ETIME` when the point did not signal in time).
    pub fn new(wait: impl Fn(u64) -> Result<(), i32> + Send + 'static) -> Self {
        Self(Box::new(wait))
    }

    /// Waits up to `timeout_ms` for the point to signal.
    pub fn wait(&self, timeout_ms: u64) -> Result<(), i32> {
        (self.0)(timeout_ms)
    }
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for AcquirePoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AcquirePoint")
    }
}

/// Keeps a producer buffer out of the producer pool. The producer does not
/// write into the buffer while this value lives. When the value drops, the
/// buffer goes back to the producer.
pub struct BufferHold(#[allow(dead_code)] Box<dyn Send>);

impl BufferHold {
    /// `inner` gives the buffer back in its `Drop`.
    pub fn new(inner: Box<dyn Send>) -> Self {
        Self(inner)
    }
}

impl std::fmt::Debug for BufferHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BufferHold")
    }
}

/// One captured video frame.
#[derive(Debug)]
pub struct CapturedFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// DRM fourcc code (see [`drm`]).
    pub format: u32,
    /// Raw SPA video format, if the frame comes from PipeWire.
    pub spa_format: Option<u32>,
    /// Presentation time in nanoseconds, on the `CLOCK_MONOTONIC` clock.
    pub pts_ns: u64,
    /// Pixel data.
    pub data: FrameData,
}

/// Reads the monotonic clock in nanoseconds (`CLOCK_MONOTONIC` on Unix,
/// `QueryPerformanceCounter` on Windows).
pub fn monotonic_ns() -> u64 {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid out pointer. CLOCK_MONOTONIC always exists on Linux.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
    }
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        use windows::Win32::System::Performance::{
            QueryPerformanceCounter, QueryPerformanceFrequency,
        };
        static FREQ: OnceLock<u64> = OnceLock::new();
        let freq = *FREQ.get_or_init(|| {
            let mut f = 0i64;
            let _ = unsafe { QueryPerformanceFrequency(&mut f) };
            f.max(1) as u64
        });
        let mut c = 0i64;
        let _ = unsafe { QueryPerformanceCounter(&mut c) };
        ((c.max(0) as u128) * 1_000_000_000 / (freq as u128)) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fourcc_matches_drm_values() {
        // Values from drm_fourcc.h.
        assert_eq!(drm::XRGB8888, 0x3432_5258);
        assert_eq!(drm::ARGB8888, 0x3432_5241);
        assert_eq!(drm::NV12, 0x3231_564e);
        assert_eq!(drm::XRGB2101010, 0x3033_5258);
        assert_eq!(drm::ARGB2101010, 0x3033_5241);
        assert_eq!(drm::XBGR2101010, 0x3033_4258);
        assert_eq!(drm::ABGR2101010, 0x3033_4241);
        assert_eq!(drm::MOD_INVALID, 0x00ff_ffff_ffff_ffff);
    }

    #[test]
    fn fourcc_name_prints_ascii() {
        assert_eq!(fourcc_name(drm::XRGB8888), "XR24");
        assert_eq!(fourcc_name(0), "????");
    }

    #[test]
    fn packed_bpp() {
        assert_eq!(packed_bytes_per_pixel(drm::ARGB8888), Some(4));
        assert_eq!(packed_bytes_per_pixel(drm::NV12), None);
    }

    #[test]
    fn monotonic_increases() {
        let a = monotonic_ns();
        let b = monotonic_ns();
        assert!(b >= a);
    }
}
