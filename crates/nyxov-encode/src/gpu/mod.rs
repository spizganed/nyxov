//! GPU import of DMA-BUF frames for the hardware encoders (zero-copy
//! capture).
//!
//! - NVIDIA ([`cuda`]): the copy engine copies the DMA-BUF with Vulkan into
//!   memory that CUDA maps, and NVENC converts the RGB to YUV itself. Frames
//!   that need scaling go through GL and a `cuMemcpy2D`.
//! - AMD and Intel ([`vaapi`]): the DMA-BUF becomes an FFmpeg DRM PRIME
//!   frame. A filter graph maps it to VA-API (`hwmap`) and converts it to
//!   NV12 (`scale_vaapi`). Not tested on hardware.
//! - Windows NVIDIA and AMD ([`d3d11`]): NVENC reads the D3D11 textures of
//!   the capture. For AMF, or to scale, they are copied on the GPU into
//!   FFmpeg D3D11 BGRA frames.
//!   AMF on AMD is not tested on hardware.
//!
//! Both importers load their libraries at run time (`dlopen` through
//! `libloading`, or FFmpeg), so the binary runs without them. If no
//! importer opens, the capture offers SHM only.
//!
//! The import is complete when [`Importer::import`] returns: the GPU has
//! read the DMA-BUF. The caller can then give the buffer back to the
//! producer.

#[cfg(target_os = "linux")]
mod cuda;
#[cfg(target_os = "windows")]
mod d3d11;
#[cfg(target_os = "linux")]
mod egl;
#[cfg(target_os = "linux")]
mod pointer;
#[cfg(target_os = "linux")]
mod vaapi;
#[cfg(target_os = "linux")]
mod vkcopy;

use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::os::fd::BorrowedFd;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use ffmpeg_next::ffi;
use ffmpeg_next::frame;
use nyxov_core::Vendor;

use crate::backend::Backend;

/// One plane of a DMA-BUF.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
pub struct DmaBufPlane<'a> {
    pub fd: BorrowedFd<'a>,
    /// Byte offset of the plane in its buffer.
    pub offset: u32,
    /// Bytes from the start of one row to the start of the next row.
    pub pitch: u32,
}

/// A DMA-BUF frame to import.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
pub struct DmaBuf<'a> {
    pub width: u32,
    pub height: u32,
    /// DRM fourcc code.
    pub fourcc: u32,
    /// DRM format modifier. All planes use the same modifier.
    pub modifier: u64,
    pub planes: Vec<DmaBufPlane<'a>>,
    /// Drawn on the frame on NVIDIA. VA-API ignores it.
    pub cursor: Option<DmaBufCursor<'a>>,
}

/// A mouse pointer to draw on a frame.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
pub struct DmaBufCursor<'a> {
    /// Another number for each new image.
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    /// B, G, R, A bytes, premultiplied, without padding.
    pub pixels: &'a [u8],
    /// Left, top, width and height as parts of the frame size.
    pub rect: [f32; 4],
}

/// A hardware frame for the encoder (CUDA or VA-API). It holds a
/// reference to its hardware frames context.
pub struct GpuFrame {
    pub(crate) frame: frame::Video,
    pub(crate) backend: Backend,
    /// Presentation time in nanoseconds.
    pub pts_ns: i64,
}

impl GpuFrame {
    pub fn width(&self) -> u32 {
        self.frame.width()
    }

    pub fn height(&self) -> u32 {
        self.frame.height()
    }

    /// The encoder backend that takes this frame.
    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// A new reference to the same hardware surface, with the time
    /// `pts_ns`. The encoder can take the surface again: a repeated frame
    /// costs no copy.
    pub fn new_ref(&self, pts_ns: i64) -> Result<GpuFrame, ImportError> {
        // SAFETY: `self.frame` owns a valid `AVFrame`. `av_frame_clone`
        // returns a new frame that refers to the same buffers, or null.
        let ptr = unsafe { ffi::av_frame_clone(self.frame.as_ptr()) };
        if ptr.is_null() {
            return err("av_frame_clone: out of memory");
        }
        Ok(GpuFrame {
            // SAFETY: `ptr` is a new frame that nothing else owns.
            frame: unsafe { frame::Video::wrap(ptr) },
            backend: self.backend,
            pts_ns,
        })
    }
}

impl std::fmt::Debug for GpuFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuFrame")
            .field("width", &self.width())
            .field("height", &self.height())
            .field("backend", &self.backend)
            .finish()
    }
}

/// An import or importer setup failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    pub msg: String,
    /// The GPU driver rejects this buffer (its modifier or layout). Other
    /// failures (memory, a CUDA error, a resize) are transient or belong
    /// to the importer, so the modifier stays.
    pub rejected: bool,
}

impl ImportError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            msg: msg.into(),
            rejected: false,
        }
    }

    /// An error for a buffer that the driver or the plane list rejects.
    pub fn rejected(msg: impl Into<String>) -> Self {
        Self {
            msg: msg.into(),
            rejected: true,
        }
    }
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for ImportError {}

pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T, ImportError> {
    Err(ImportError::new(msg))
}

/// Turns a negative FFmpeg return value into an error.
pub(crate) fn av_check(ret: i32, what: &str) -> Result<i32, ImportError> {
    if ret < 0 {
        err(format!("{what}: {}", ffmpeg_next::Error::from(ret)))
    } else {
        Ok(ret)
    }
}

/// An owned `AVBufferRef` (a device or frames context).
pub(crate) struct BufRef(*mut ffi::AVBufferRef);

impl BufRef {
    /// Takes ownership of `ptr`. Null gives `None`.
    ///
    /// # Safety
    /// `ptr` is null or a valid reference that nothing else unrefs.
    pub(crate) unsafe fn from_raw(ptr: *mut ffi::AVBufferRef) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    pub(crate) fn as_ptr(&self) -> *mut ffi::AVBufferRef {
        self.0
    }

    /// Gives up ownership of the reference.
    pub(crate) fn into_raw(self) -> *mut ffi::AVBufferRef {
        let p = self.0;
        std::mem::forget(self);
        p
    }

    /// A new reference to the same buffer.
    pub(crate) fn new_ref(&self) -> Result<Self, ImportError> {
        // SAFETY: `self.0` is a valid reference. `av_buffer_ref` returns a
        // new reference or null.
        unsafe { Self::from_raw(ffi::av_buffer_ref(self.0)) }
            .ok_or_else(|| ImportError::new("av_buffer_ref: out of memory"))
    }
}

impl Drop for BufRef {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a reference that this value owns.
        unsafe { ffi::av_buffer_unref(&mut self.0) };
    }
}

// SAFETY: FFmpeg buffer references count with atomics. A device or frames
// context has no thread affinity; the owner uses it from one thread at a
// time.
unsafe impl Send for BufRef {}

/// Creates an FFmpeg hardware device context. `opts` are the device
/// options of `av_hwdevice_ctx_create`.
pub(crate) fn hw_device(
    kind: ffi::AVHWDeviceType,
    device: Option<&str>,
    opts: &[(&str, &str)],
) -> Result<BufRef, ImportError> {
    let dev = device
        .map(CString::new)
        .transpose()
        .map_err(|_| ImportError::new("device name has a NUL byte"))?;
    let mut dict = ffmpeg_next::Dictionary::new();
    for (k, v) in opts {
        dict.set(k, v);
    }
    let mut out = std::ptr::null_mut();
    // SAFETY: `out` is a valid out pointer. `dev` and `dict` live during
    // the call; FFmpeg only reads the dictionary.
    let ret = unsafe {
        ffi::av_hwdevice_ctx_create(
            &mut out,
            kind,
            dev.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            dict.as_mut_ptr(),
            0,
        )
    };
    av_check(ret, &format!("av_hwdevice_ctx_create {kind:?}"))?;
    // SAFETY: on success `out` is a new reference that we own.
    unsafe { BufRef::from_raw(out) }.ok_or_else(|| ImportError::new("no device context"))
}

/// Creates a hardware frames context of `format` frames with `sw_format`
/// data on `device`. `pool` 0 gives a dynamic pool.
#[cfg(target_os = "linux")]
pub(crate) fn hw_frames(
    device: &BufRef,
    format: ffi::AVPixelFormat,
    sw_format: ffi::AVPixelFormat,
    width: u32,
    height: u32,
    pool: i32,
) -> Result<BufRef, ImportError> {
    // SAFETY: `device` is a valid device reference. The new frames
    // reference is owned by `frames`, and `data` points to its
    // `AVHWFramesContext` until init.
    unsafe {
        let frames = BufRef::from_raw(ffi::av_hwframe_ctx_alloc(device.as_ptr()))
            .ok_or_else(|| ImportError::new("av_hwframe_ctx_alloc failed"))?;
        let ctx = (*frames.as_ptr()).data.cast::<ffi::AVHWFramesContext>();
        (*ctx).format = format;
        (*ctx).sw_format = sw_format;
        (*ctx).width = width as i32;
        (*ctx).height = height as i32;
        (*ctx).initial_pool_size = pool;
        av_check(
            ffi::av_hwframe_ctx_init(frames.as_ptr()),
            "av_hwframe_ctx_init",
        )?;
        Ok(frames)
    }
}

/// Gets an empty hardware frame from `frames`.
pub(crate) fn hw_frame(frames: &BufRef) -> Result<frame::Video, ImportError> {
    let mut out = frame::Video::empty();
    // SAFETY: `out` owns a valid empty `AVFrame`. `frames` is a valid
    // initialized frames context.
    let ret = unsafe { ffi::av_hwframe_get_buffer(frames.as_ptr(), out.as_mut_ptr(), 0) };
    av_check(ret, "av_hwframe_get_buffer")?;
    Ok(out)
}

/// The software format of the hardware frames context `frames`.
pub(crate) fn sw_format_of(frames: &BufRef) -> ffmpeg_next::format::Pixel {
    // SAFETY: `frames` is a valid reference to an `AVHWFramesContext`.
    unsafe {
        (*(*frames.as_ptr()).data.cast::<ffi::AVHWFramesContext>())
            .sw_format
            .into()
    }
}

/// Set when the encoder refused a 10-bit picture. The importer then makes
/// 8-bit frames of the next ones, with GL.
pub(crate) static NO_TEN_BIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 10-bit packed RGB.
pub(crate) fn is_ten_bit(sw: ffi::AVPixelFormat) -> bool {
    use ffi::AVPixelFormat as P;
    matches!(sw, P::AV_PIX_FMT_X2RGB10LE | P::AV_PIX_FMT_X2BGR10LE)
}

/// Packed RGB that NVENC converts itself.
fn is_rgb(sw: ffi::AVPixelFormat) -> bool {
    use ffi::AVPixelFormat as P;
    matches!(sw, P::AV_PIX_FMT_BGR0 | P::AV_PIX_FMT_RGB0) || is_ten_bit(sw)
}

/// Whether an encoder that opened with the frames context `enc` takes
/// frames of `frame`: the same context, or on VA-API another one of the same
/// device and format (the import graph makes a new one for a new source
/// size). NVENC takes any RGB, also mixed: a 10-bit desktop, then the 8-bit
/// picture of a game. The caller compares the frame size.
///
/// # Safety
/// Both are null or valid references to an `AVHWFramesContext`.
pub(crate) unsafe fn same_frames(
    enc: *const ffi::AVBufferRef,
    frame: *const ffi::AVBufferRef,
) -> bool {
    // SAFETY: see the function contract.
    unsafe {
        if enc.is_null() || frame.is_null() {
            return false;
        }
        if (*enc).data == (*frame).data {
            return true;
        }
        let a = &*(*enc).data.cast::<ffi::AVHWFramesContext>();
        let b = &*(*frame).data.cast::<ffi::AVHWFramesContext>();
        let kind = match a.format {
            ffi::AVPixelFormat::AV_PIX_FMT_VAAPI => b.sw_format == a.sw_format,
            ffi::AVPixelFormat::AV_PIX_FMT_CUDA => is_rgb(a.sw_format) && is_rgb(b.sw_format),
            _ => false,
        };
        kind && b.format == a.format && b.device_ctx == a.device_ctx
    }
}

/// An NV12 frames context next to `frames` when those are CUDA frames with RGB
/// data. An NVENC encoder that opens with it gets the matrix of its colour
/// tags in the VUI, and NVENC converts RGB input with the matrix of the VUI.
/// FFmpeg would write BT.601 there for RGB frames. `None` for other frames.
#[cfg(target_os = "linux")]
pub(crate) fn nvenc_open_frames(frames: &BufRef) -> Option<BufRef> {
    use ffi::AVPixelFormat as P;
    // SAFETY: `frames` is a valid reference to an `AVHWFramesContext`, whose
    // `device_ref` is a valid reference; `av_buffer_ref` makes a new one.
    let (device, w, h) = unsafe {
        let c = &*(*frames.as_ptr()).data.cast::<ffi::AVHWFramesContext>();
        if c.format != P::AV_PIX_FMT_CUDA || !is_rgb(c.sw_format) {
            return None;
        }
        let device = BufRef::from_raw(ffi::av_buffer_ref(c.device_ref))?;
        (device, c.width as u32, c.height as u32)
    };
    // It allocates no frame.
    hw_frames(&device, P::AV_PIX_FMT_CUDA, P::AV_PIX_FMT_NV12, w, h, 0)
        .inspect_err(|e| log::warn!("BT.709 for RGB frames: {e}"))
        .ok()
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn nvenc_open_frames(_frames: &BufRef) -> Option<BufRef> {
    None
}

/// A new reference to the hardware frames context of `f`.
pub(crate) fn frames_of(f: &frame::Video) -> Option<BufRef> {
    // SAFETY: `f` owns a valid `AVFrame`. A non-null `hw_frames_ctx` is a
    // valid reference; `av_buffer_ref` makes a new one.
    unsafe {
        let ctx = (*f.as_ptr()).hw_frames_ctx;
        if ctx.is_null() {
            None
        } else {
            BufRef::from_raw(ffi::av_buffer_ref(ctx))
        }
    }
}

/// A VA-API frames context (NV12) on the render node of `vendor` (the GPU
/// from [`set_render_gpu`] when it is of `vendor`), for the
/// upload of CPU frames.
#[cfg(target_os = "linux")]
pub(crate) fn vaapi_upload_frames(
    vendor: Vendor,
    width: u32,
    height: u32,
) -> Result<BufRef, ImportError> {
    let node = vaapi_render_node(vaapi_vendor_ids(vendor), None)
        .ok_or_else(|| ImportError::new(format!("no {vendor:?} render node")))?;
    let device = hw_device(
        ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
        Some(&node.to_string_lossy()),
        &[],
    )?;
    hw_frames(
        &device,
        ffi::AVPixelFormat::AV_PIX_FMT_VAAPI,
        ffi::AVPixelFormat::AV_PIX_FMT_NV12,
        width,
        height,
        0,
    )
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn vaapi_upload_frames(
    _vendor: Vendor,
    _width: u32,
    _height: u32,
) -> Result<BufRef, ImportError> {
    err("VA-API is only available on Linux")
}

/// Copies the CPU frame `sw` into a new hardware frame from `frames`.
pub(crate) fn upload(frames: &BufRef, sw: &frame::Video) -> Result<frame::Video, ImportError> {
    let mut hw = hw_frame(frames)?;
    // SAFETY: both frames are valid; `hw` has buffers of the frames
    // context, whose software format is the format of `sw`.
    let ret = unsafe { ffi::av_hwframe_transfer_data(hw.as_mut_ptr(), sw.as_ptr(), 0) };
    av_check(ret, "av_hwframe_transfer_data")?;
    Ok(hw)
}

/// FFmpeg software format of a packed RGB DRM fourcc.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn sw_format(fourcc: u32) -> Option<ffi::AVPixelFormat> {
    use ffi::AVPixelFormat as P;
    // DRM names give the order of a little-endian word; FFmpeg names give
    // the memory byte order.
    Some(match &fourcc.to_le_bytes() {
        b"XR24" => P::AV_PIX_FMT_BGR0,
        b"AR24" => P::AV_PIX_FMT_BGRA,
        b"XB24" => P::AV_PIX_FMT_RGB0,
        b"AB24" => P::AV_PIX_FMT_RGBA,
        // KMS scanout buffers. FFmpeg has no format with the 2 alpha bits.
        b"XR30" | b"AR30" => P::AV_PIX_FMT_X2RGB10LE,
        b"XB30" | b"AB30" => P::AV_PIX_FMT_X2BGR10LE,
        _ => return None,
    })
}

/// PCI vendor IDs.
#[cfg(all(target_os = "linux", test))]
const PCI_NVIDIA: u16 = 0x10de;
#[cfg(target_os = "linux")]
const PCI_AMD: u16 = 0x1002;
#[cfg(target_os = "linux")]
const PCI_INTEL: u16 = 0x8086;

/// A DRM render node of the system.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenderNode {
    /// `/dev/dri/renderD*`.
    pub(crate) path: PathBuf,
    /// PCI vendor ID.
    pub(crate) vendor: u16,
    /// PCI device ID, 0 when sysfs does not give it.
    pub(crate) device_id: u16,
    /// Resolved sysfs path of the PCI device. Two nodes with the same
    /// path belong to one GPU.
    pub(crate) device: PathBuf,
}

/// Render nodes and their PCI vendor, from `sys` (`/sys/class/drm`),
/// sorted by path.
#[cfg(target_os = "linux")]
pub(crate) fn render_nodes(sys: &Path) -> Vec<RenderNode> {
    let mut out: Vec<RenderNode> = std::fs::read_dir(sys)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if !name.starts_with("renderD") {
                return None;
            }
            let dev = e.path().join("device");
            let hex = |f: &str| {
                let t = std::fs::read_to_string(dev.join(f)).ok()?;
                u16::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok()
            };
            Some(RenderNode {
                path: Path::new("/dev/dri").join(name),
                vendor: hex("vendor")?,
                device_id: hex("device").unwrap_or(0),
                device: std::fs::canonicalize(&dev).unwrap_or(dev),
            })
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// The sysfs PCI device of a DRM device number (a card or a render node),
/// for example from the main device of the DMA-BUF feedback.
#[cfg(target_os = "linux")]
fn device_of(dev: u64) -> Option<PathBuf> {
    let (major, minor) = (libc::major(dev), libc::minor(dev));
    std::fs::canonicalize(format!("/sys/dev/char/{major}:{minor}/device")).ok()
}

/// The render node on the GPU `device` when it is one of `vendors`, else
/// the first render node of a vendor in `vendors`.
#[cfg(target_os = "linux")]
pub(crate) fn pick_render_node(
    nodes: &[RenderNode],
    vendors: &[u16],
    device: Option<&Path>,
) -> Option<PathBuf> {
    let mut of_vendor = nodes.iter().filter(|n| vendors.contains(&n.vendor));
    of_vendor
        .clone()
        .find(|n| device.is_some_and(|d| n.device == d))
        .or_else(|| of_vendor.next())
        .map(|n| n.path.clone())
}

/// PCI `(vendor, device)` of the GPU that encodes (see [`set_render_gpu`]).
static RENDER_GPU: Mutex<Option<(u16, u16)>> = Mutex::new(None);

/// Set the GPU that encodes, as PCI `(vendor, device)`: the config `gpu`
/// pick of the daemon. VA-API import, upload and probe then open its
/// render node, so import and encode run on one GPU. Without it, VA-API
/// opens the first render node of the vendor. On Windows, AMF and QSV
/// open on its DXGI adapter (see [`adapter_device`]).
pub fn set_render_gpu(gpu: Option<(u16, u16)>) {
    *RENDER_GPU.lock().unwrap_or_else(PoisonError::into_inner) = gpu;
}

/// The GPU from [`set_render_gpu`].
pub fn render_gpu() -> Option<(u16, u16)> {
    *RENDER_GPU.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The device for a `backend` encoder of CPU frames on the GPU from
/// [`set_render_gpu`]. Without it, FFmpeg opens AMF and QSV on the default
/// DXGI adapter. `None` for other backends, a GPU of another vendor, or a
/// failure (the encoder then opens on the default adapter).
///
/// - AMF: a D3D11VA device on the DXGI adapter of the GPU. FFmpeg's AMF
///   encoder uses it, or derives its AMF device from it.
/// - QSV: a QSV device whose D3D11VA child device is on that adapter, as
///   `-qsv_device <index>` of the ffmpeg CLI.
#[cfg(target_os = "windows")]
pub(crate) fn adapter_device(backend: Backend) -> Option<BufRef> {
    let gpu = render_gpu()?;
    let vendor = nyxov_core::gpu::vendor_from_pci(gpu.0)?;
    let index = match backend {
        Backend::Nvenc | Backend::Amf | Backend::Qsv
            if crate::backend::hw_backend_for_platform(vendor, true) == backend =>
        {
            nyxov_core::gpu::dxgi_adapter_index(gpu)?.to_string()
        }
        _ => return None,
    };
    let device = if matches!(backend, Backend::Nvenc | Backend::Amf) {
        hw_device(
            ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
            Some(&index),
            &[],
        )
    } else {
        hw_device(
            ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_QSV,
            None,
            &[("child_device_type", "d3d11va"), ("child_device", &index)],
        )
    };
    device
        .inspect_err(|e| log::warn!("{backend:?} on DXGI adapter {index}: {e}"))
        .ok()
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn adapter_device(_backend: Backend) -> Option<BufRef> {
    None
}

/// The sysfs device of the render node of the PCI GPU `(vendor, device)`.
#[cfg(target_os = "linux")]
fn node_device(nodes: &[RenderNode], gpu: (u16, u16)) -> Option<PathBuf> {
    nodes
        .iter()
        .find(|n| (n.vendor, n.device_id) == gpu)
        .map(|n| n.device.clone())
}

/// The VA-API render node of a vendor: the node of the GPU from
/// [`set_render_gpu`], else of `dev` (the number of the DRM device of the
/// DMA-BUFs, when known), else the first node of the vendor.
#[cfg(target_os = "linux")]
fn vaapi_render_node(vendors: &[u16], dev: Option<u64>) -> Option<PathBuf> {
    let nodes = render_nodes(Path::new("/sys/class/drm"));
    let device = render_gpu()
        .and_then(|g| node_device(&nodes, g))
        .or_else(|| dev.and_then(device_of));
    pick_render_node(&nodes, vendors, device.as_deref())
}

/// The PCI vendor IDs of the VA-API GPUs of a vendor.
#[cfg(target_os = "linux")]
fn vaapi_vendor_ids(vendor: Vendor) -> &'static [u16] {
    match vendor {
        Vendor::Amd => &[PCI_AMD],
        Vendor::Intel => &[PCI_INTEL],
        Vendor::Nvidia => &[],
    }
}

#[cfg(target_os = "linux")]
enum ImporterInner {
    Cuda(Box<cuda::CudaImporter>),
    Vaapi(Box<vaapi::VaapiImporter>),
}

/// The GPU may still read the DMA-BUF of an import
/// ([`Importer::import_deferred`]). The drop waits until it is done, so drop
/// this before the DMA-BUF goes back to the producer. It can outlive the
/// importer.
#[cfg(target_os = "linux")]
pub struct PendingRead(std::sync::Arc<cuda::CudaEvent>);

#[cfg(target_os = "linux")]
impl Drop for PendingRead {
    fn drop(&mut self) {
        // It fails only when the CUDA context is lost: no work runs then.
        if let Err(e) = self.0.wait() {
            log::warn!("DMA-BUF import: {e}");
        }
    }
}

/// Imports DMA-BUF frames into hardware frames for one encoder backend.
#[cfg(target_os = "linux")]
pub struct Importer {
    inner: ImporterInner,
    /// Optional `(max_w, max_h)` cap applied on the GPU during import.
    max_resolution: Option<(u32, u32)>,
    /// Output size of the first frame. Later frames scale to it.
    output: Option<(u32, u32)>,
}

#[cfg(target_os = "linux")]
impl Importer {
    /// Opens the importer for a GPU vendor: CUDA for NVIDIA, VA-API for AMD
    /// and Intel. Fails when the libraries or the device are missing.
    pub fn open(vendor: Vendor) -> Result<Self, ImportError> {
        Self::open_on(vendor, None)
    }

    /// Like `open`. For AMD and Intel, the importer uses the render node of
    /// the GPU from [`set_render_gpu`], else of `device` (the number
    /// (`dev_t`) of the DRM device that makes the DMA-BUFs, when the
    /// capture knows it), else the first render node of the vendor.
    pub fn open_on(vendor: Vendor, device: Option<u64>) -> Result<Self, ImportError> {
        crate::init().map_err(|e| ImportError::new(e.to_string()))?;
        let inner = match vendor {
            Vendor::Nvidia => ImporterInner::Cuda(Box::new(cuda::CudaImporter::open()?)),
            Vendor::Amd | Vendor::Intel => {
                let node = vaapi_render_node(vaapi_vendor_ids(vendor), device)
                    .ok_or_else(|| ImportError::new(format!("no {vendor:?} render node")))?;
                ImporterInner::Vaapi(Box::new(vaapi::VaapiImporter::open(&node)?))
            }
        };
        Ok(Self {
            inner,
            max_resolution: None,
            output: None,
        })
    }

    /// Sets the maximum output `(width, height)` for imported GPU frames.
    /// Frames larger than the cap are downscaled on the GPU keeping aspect
    /// ratio and even dimensions.
    pub fn set_max_resolution(&mut self, max: Option<(u32, u32)>) {
        self.max_resolution = max;
    }

    /// The next frame sets the output size again. Without this call a frame
    /// of another size is scaled to the size of the first one, so the open
    /// encoder goes on.
    pub fn follow_size(&mut self) {
        self.output = None;
    }

    /// The encoder backend of the frames.
    pub fn backend(&self) -> Backend {
        match &self.inner {
            ImporterInner::Cuda(_) => Backend::Nvenc,
            ImporterInner::Vaapi(_) => Backend::Vaapi,
        }
    }

    /// The modifiers that the importer can import for a DRM fourcc, best
    /// first. Empty when the format is not supported.
    pub fn modifiers(&self, fourcc: u32) -> Vec<u64> {
        if sw_format(fourcc).is_none() {
            return Vec::new();
        }
        match &self.inner {
            ImporterInner::Cuda(i) => i.modifiers(fourcc),
            ImporterInner::Vaapi(i) => i.modifiers(fourcc),
        }
    }

    /// Imports one frame. On return the GPU has read the DMA-BUF.
    pub fn import(&mut self, buf: &DmaBuf<'_>, pts_ns: i64) -> Result<GpuFrame, ImportError> {
        Ok(self.import_with(buf, pts_ns, false)?.0)
    }

    /// Like `import`, but on NVIDIA it does not wait for the GPU. The
    /// encoder can take the frame at once. The DMA-BUF must stay with the
    /// caller until the [`PendingRead`] is dropped. `None`, or an error: the
    /// GPU does not read the DMA-BUF any more.
    pub fn import_deferred(
        &mut self,
        buf: &DmaBuf<'_>,
        pts_ns: i64,
    ) -> Result<(GpuFrame, Option<PendingRead>), ImportError> {
        self.import_with(buf, pts_ns, true)
    }

    fn import_with(
        &mut self,
        buf: &DmaBuf<'_>,
        pts_ns: i64,
        defer: bool,
    ) -> Result<(GpuFrame, Option<PendingRead>), ImportError> {
        if buf.planes.is_empty() || buf.planes.len() > 4 {
            return Err(ImportError::rejected(format!(
                "{} planes",
                buf.planes.len()
            )));
        }
        if buf.width == 0 || buf.height == 0 {
            return Err(ImportError::rejected("zero size"));
        }
        #[cfg(feature = "test-reject")]
        if let Ok(v) = std::env::var("NYXOV_TEST_REJECT_MODIFIER")
            && u64::from_str_radix(v.trim_start_matches("0x"), 16) == Ok(buf.modifier)
        {
            return Err(ImportError::rejected("forced rejection (test build)"));
        }
        let max = self.max_resolution;
        let (out_w, out_h) = *self.output.get_or_insert_with(|| match max {
            Some((mw, mh)) => nyxov_core::cap_resolution(buf.width, buf.height, mw, mh),
            None => (buf.width, buf.height),
        });
        let (frame, event) = match &mut self.inner {
            ImporterInner::Cuda(i) => i.import(buf, out_w, out_h, defer)?,
            ImporterInner::Vaapi(i) => (i.import(buf, out_w, out_h)?, None),
        };
        let frame = GpuFrame {
            frame,
            backend: self.backend(),
            pts_ns,
        };
        Ok((frame, event.map(PendingRead)))
    }
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for Importer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Importer({:?})", self.backend())
    }
}

#[cfg(target_os = "windows")]
pub use d3d11::Importer;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
#[derive(Debug)]
pub struct Importer;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
impl Importer {
    pub fn open(_vendor: Vendor) -> Result<Self, ImportError> {
        err("DMA-BUF importer is only available on Linux")
    }

    pub fn open_on(_vendor: Vendor, _device: Option<u64>) -> Result<Self, ImportError> {
        err("DMA-BUF importer is only available on Linux")
    }

    pub fn set_max_resolution(&mut self, _max: Option<(u32, u32)>) {}

    pub fn follow_size(&mut self) {}

    pub fn backend(&self) -> Backend {
        Backend::Nvenc
    }

    pub fn modifiers(&self, _fourcc: u32) -> Vec<u64> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn node(name: &str, vendor: u16, device: &str) -> RenderNode {
        RenderNode {
            path: PathBuf::from("/dev/dri").join(name),
            vendor,
            device_id: 0,
            device: PathBuf::from(device),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn render_node_pick() {
        let nodes = vec![
            node("renderD128", PCI_NVIDIA, "/pci/0"),
            node("renderD129", PCI_AMD, "/pci/1"),
            node("renderD130", PCI_INTEL, "/pci/2"),
            node("renderD131", PCI_AMD, "/pci/3"),
        ];
        let both = [PCI_AMD, PCI_INTEL];
        let pick = |v: &[u16], d: Option<&str>| pick_render_node(&nodes, v, d.map(Path::new));
        // No device: the first node of the vendor.
        assert_eq!(
            pick(&[PCI_AMD], None),
            Some(PathBuf::from("/dev/dri/renderD129"))
        );
        assert_eq!(
            pick(&[PCI_INTEL], None),
            Some(PathBuf::from("/dev/dri/renderD130"))
        );
        // The device of the DMA-BUFs wins.
        assert_eq!(
            pick(&[PCI_AMD], Some("/pci/3")),
            Some(PathBuf::from("/dev/dri/renderD131"))
        );
        assert_eq!(
            pick(&both, Some("/pci/2")),
            Some(PathBuf::from("/dev/dri/renderD130"))
        );
        // A device of another vendor, or an unknown one, does not count.
        assert_eq!(
            pick(&[PCI_AMD], Some("/pci/2")),
            Some(PathBuf::from("/dev/dri/renderD129"))
        );
        assert_eq!(
            pick(&[PCI_AMD], Some("/pci/9")),
            Some(PathBuf::from("/dev/dri/renderD129"))
        );
        assert_eq!(pick(&[], None), None);
        assert_eq!(pick_render_node(&nodes[..1], &both, None), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn chosen_gpu_picks_its_render_node() {
        // Ryzen APU on renderD128, RX 7900 on renderD129.
        let apu = RenderNode {
            device_id: 0x1638,
            ..node("renderD128", PCI_AMD, "/pci/0")
        };
        let rx = RenderNode {
            device_id: 0x744c,
            ..node("renderD129", PCI_AMD, "/pci/1")
        };
        let nodes = [apu, rx];
        let pick = |gpu| {
            let d = node_device(&nodes, gpu);
            pick_render_node(&nodes, &[PCI_AMD], d.as_deref())
        };
        let d129 = Some(PathBuf::from("/dev/dri/renderD129"));
        let d128 = Some(PathBuf::from("/dev/dri/renderD128"));
        assert_eq!(pick((PCI_AMD, 0x744c)), d129);
        assert_eq!(pick((PCI_AMD, 0x1638)), d128);
        // An unknown GPU: the first node of the vendor.
        assert_eq!(pick((PCI_AMD, 0x1234)), d128);
    }

    #[test]
    fn render_gpu_round_trips() {
        set_render_gpu(Some((0x1002, 0x744c)));
        assert_eq!(render_gpu(), Some((0x1002, 0x744c)));
        set_render_gpu(None);
        assert_eq!(render_gpu(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn render_nodes_read_sysfs() {
        let dir = tempfile::tempdir().unwrap();
        for (name, vendor) in [("renderD129", "0x8086\n"), ("card0", "0x10de\n")] {
            let dev = dir.path().join(name).join("device");
            std::fs::create_dir_all(&dev).unwrap();
            std::fs::write(dev.join("vendor"), vendor).unwrap();
            std::fs::write(dev.join("device"), "0x9a49\n").unwrap();
        }
        let nodes = render_nodes(dir.path());
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].path, PathBuf::from("/dev/dri/renderD129"));
        assert_eq!(nodes[0].vendor, PCI_INTEL);
        assert_eq!(nodes[0].device_id, 0x9a49);
        assert_eq!(
            nodes[0].device,
            std::fs::canonicalize(dir.path().join("renderD129/device")).unwrap()
        );
    }

    #[test]
    fn sw_formats_follow_memory_order() {
        use ffi::AVPixelFormat as P;
        let fourcc = |s: &[u8; 4]| u32::from_le_bytes(*s);
        assert_eq!(sw_format(fourcc(b"XR24")), Some(P::AV_PIX_FMT_BGR0));
        assert_eq!(sw_format(fourcc(b"XB24")), Some(P::AV_PIX_FMT_RGB0));
        assert_eq!(sw_format(fourcc(b"XR30")), Some(P::AV_PIX_FMT_X2RGB10LE));
        assert_eq!(sw_format(0x3033_4241), Some(P::AV_PIX_FMT_X2BGR10LE));
        assert_eq!(sw_format(fourcc(b"NV12")), None);
    }
}
