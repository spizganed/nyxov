//! NVIDIA importer. Two ways from a DMA-BUF to a CUDA frame:
//!
//! - The copy engine copies it with Vulkan ([`super::vkcopy`]). The game keeps
//!   the graphics engine, so this is the default.
//! - DMA-BUF -> EGLImage -> GL texture -> CUDA frame, for frames that need
//!   scaling and for what Vulkan cannot copy.
//!
//! The CUDA context is the one of the FFmpeg CUDA device, so NVENC uses the
//! frames with no copy. The copy runs on the stream of the device, so NVENC
//! (which uses that stream for its input) orders after it. `libcuda.so.1`
//! loads at run time.
//!
//! All unsafe CUDA calls of the importer are in this module.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;

use ffmpeg_next::ffi;
use ffmpeg_next::frame;
use libloading::Library;

use super::egl::{DeviceMatch, Display, Gl, nv12_size};
use super::vkcopy::{self, VkCopy, formats};
use super::{
    BufRef, DmaBuf, ImportError, NO_TEN_BIT, err, hw_device, hw_frame, hw_frames, is_ten_bit,
};

type CUresult = i32;
type CUcontext = *mut c_void;
type CUgraphicsResource = *mut c_void;
type CUarray = *mut c_void;
type CUstream = *mut c_void;
type CUevent = *mut c_void;
type CUexternalMemory = *mut c_void;

const GL_TEXTURE_2D: u32 = 0x0DE1;
const CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY: u32 = 1;
const CU_MEMORYTYPE_DEVICE: u32 = 2;
const CU_MEMORYTYPE_ARRAY: u32 = 3;
const CU_STREAM_NON_BLOCKING: u32 = 1;
const CU_LIMIT_STACK_SIZE: u32 = 0;
const CU_EVENT_BLOCKING_SYNC: u32 = 1;
const CU_EVENT_DISABLE_TIMING: u32 = 2;
const CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD: u32 = 1;
const CUDA_EXTERNAL_MEMORY_DEDICATED: u32 = 1;

/// `CUDA_MEMCPY2D` (v2) from `cuda.h`.
#[repr(C)]
struct Memcpy2D {
    src_x_in_bytes: usize,
    src_y: usize,
    src_memory_type: u32,
    src_host: *const c_void,
    src_device: u64,
    src_array: CUarray,
    src_pitch: usize,
    dst_x_in_bytes: usize,
    dst_y: usize,
    dst_memory_type: u32,
    dst_host: *mut c_void,
    dst_device: u64,
    dst_array: CUarray,
    dst_pitch: usize,
    width_in_bytes: usize,
    height: usize,
}

/// CUDA driver functions.
struct Cuda {
    _lib: Library,
    ctx_push: unsafe extern "C" fn(CUcontext) -> CUresult,
    ctx_pop: unsafe extern "C" fn(*mut CUcontext) -> CUresult,
    ctx_set_limit: unsafe extern "C" fn(u32, usize) -> CUresult,
    stream_create: unsafe extern "C" fn(*mut CUstream, u32) -> CUresult,
    stream_synchronize: unsafe extern "C" fn(CUstream) -> CUresult,
    event_create: unsafe extern "C" fn(*mut CUevent, u32) -> CUresult,
    event_record: unsafe extern "C" fn(CUevent, CUstream) -> CUresult,
    event_synchronize: unsafe extern "C" fn(CUevent) -> CUresult,
    event_destroy: unsafe extern "C" fn(CUevent) -> CUresult,
    gl_register_image: unsafe extern "C" fn(*mut CUgraphicsResource, u32, u32, u32) -> CUresult,
    unregister: unsafe extern "C" fn(CUgraphicsResource) -> CUresult,
    map: unsafe extern "C" fn(u32, *mut CUgraphicsResource, CUstream) -> CUresult,
    unmap: unsafe extern "C" fn(u32, *mut CUgraphicsResource, CUstream) -> CUresult,
    mapped_array: unsafe extern "C" fn(*mut CUarray, CUgraphicsResource, u32, u32) -> CUresult,
    memcpy_2d_async: unsafe extern "C" fn(*const Memcpy2D, CUstream) -> CUresult,
}

macro_rules! sym {
    ($lib:expr, $name:literal) => {
        // SAFETY: the symbol has the C type of the field that receives it
        // (from `cuda.h`). The library stays loaded in `Cuda`.
        *unsafe { $lib.get(concat!($name, "\0").as_bytes()) }
            .map_err(|e| ImportError::new(format!("{}: {e}", $name)))?
    };
}

impl Cuda {
    fn load() -> Result<Self, ImportError> {
        // SAFETY: libcuda runs no init code that depends on us. FFmpeg
        // loads the same library, so both share one driver instance.
        let lib = unsafe { Library::new("libcuda.so.1") }
            .map_err(|e| ImportError::new(format!("libcuda.so.1: {e}")))?;
        Ok(Self {
            ctx_push: sym!(lib, "cuCtxPushCurrent_v2"),
            ctx_pop: sym!(lib, "cuCtxPopCurrent_v2"),
            ctx_set_limit: sym!(lib, "cuCtxSetLimit"),
            stream_create: sym!(lib, "cuStreamCreate"),
            stream_synchronize: sym!(lib, "cuStreamSynchronize"),
            event_create: sym!(lib, "cuEventCreate"),
            event_record: sym!(lib, "cuEventRecord"),
            event_synchronize: sym!(lib, "cuEventSynchronize"),
            event_destroy: sym!(lib, "cuEventDestroy_v2"),
            gl_register_image: sym!(lib, "cuGraphicsGLRegisterImage"),
            unregister: sym!(lib, "cuGraphicsUnregisterResource"),
            map: sym!(lib, "cuGraphicsMapResources"),
            unmap: sym!(lib, "cuGraphicsUnmapResources"),
            mapped_array: sym!(lib, "cuGraphicsSubResourceGetMappedArray"),
            memcpy_2d_async: sym!(lib, "cuMemcpy2DAsync_v2"),
            _lib: lib,
        })
    }
}

fn check(r: CUresult, what: &str) -> Result<(), ImportError> {
    if r == 0 {
        Ok(())
    } else {
        err(format!("{what}: CUDA error {r}"))
    }
}

/// Marks the end of an import on the CUDA stream. It owns a reference to
/// the CUDA device, so it can outlive the importer.
pub(super) struct CudaEvent {
    cuda: Arc<Cuda>,
    device: BufRef,
    event: CUevent,
}

// SAFETY: a CUDA event has no thread affinity, and each call pushes the
// context on the calling thread. Its functions are thread-safe.
unsafe impl Send for CudaEvent {}
// SAFETY: as above.
unsafe impl Sync for CudaEvent {}

impl CudaEvent {
    fn new(cuda: &Arc<Cuda>, device: &BufRef) -> Result<Self, ImportError> {
        let device = device.new_ref()?;
        let mut event = std::ptr::null_mut();
        with_cuda_ctx(cuda, ctx_of(&device), || {
            // SAFETY: the context is current; `event` is a valid out pointer.
            check(
                unsafe {
                    (cuda.event_create)(
                        &mut event,
                        CU_EVENT_BLOCKING_SYNC | CU_EVENT_DISABLE_TIMING,
                    )
                },
                "cuEventCreate",
            )
        })?;
        Ok(Self {
            cuda: Arc::clone(cuda),
            device,
            event,
        })
    }

    /// Waits until the GPU has done the work before the last record.
    pub(super) fn wait(&self) -> Result<(), ImportError> {
        with_cuda_ctx(&self.cuda, ctx_of(&self.device), || {
            // SAFETY: the context of the event is current and the event lives.
            check(
                unsafe { (self.cuda.event_synchronize)(self.event) },
                "cuEventSynchronize",
            )
        })
    }
}

impl Drop for CudaEvent {
    fn drop(&mut self) {
        let _ = with_cuda_ctx(&self.cuda, ctx_of(&self.device), || {
            // SAFETY: nothing uses the event after this. `device` still holds
            // its context.
            check(
                unsafe { (self.cuda.event_destroy)(self.event) },
                "cuEventDestroy",
            )
        });
    }
}

/// `CUDA_EXTERNAL_MEMORY_HANDLE_DESC`. `handle` is a union; an fd is its
/// first `int`.
#[repr(C)]
struct ExternalMemoryDesc {
    kind: u32,
    handle: [u64; 2],
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

/// `CUDA_EXTERNAL_MEMORY_BUFFER_DESC`.
#[repr(C)]
struct ExternalBufferDesc {
    offset: u64,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

/// The Vulkan part, or `None` with a warning when it failed.
fn off_with_warning<T>(r: Result<T, ImportError>) -> Option<T> {
    r.inspect_err(|e| log::warn!("Vulkan copy not available: {e}, using GL"))
        .ok()
}

/// The CUDA ordinal of the GPU with this UUID.
fn ordinal_of(cuda: &Cuda, uuid: [u8; 16]) -> Result<i32, ImportError> {
    type Init = unsafe extern "C" fn(u32) -> CUresult;
    type Count = unsafe extern "C" fn(*mut i32) -> CUresult;
    type Uuid = unsafe extern "C" fn(*mut [u8; 16], i32) -> CUresult;
    let init: Init = sym!(cuda._lib, "cuInit");
    let count: Count = sym!(cuda._lib, "cuDeviceGetCount");
    let get_uuid: Uuid = sym!(cuda._lib, "cuDeviceGetUuid_v2");
    let mut n = 0;
    // SAFETY: cuInit can run more than once; `n` is a valid out pointer.
    unsafe {
        check(init(0), "cuInit")?;
        check(count(&mut n), "cuDeviceGetCount")?;
    }
    (0..n)
        .find(|&i| {
            let mut id = [0; 16];
            // A device handle is its ordinal.
            // SAFETY: `i` is a device; `id` is a valid out pointer.
            (unsafe { get_uuid(&mut id, i) }) == 0 && id == uuid
        })
        .ok_or_else(|| ImportError::new("no CUDA device for the Vulkan device"))
}

/// Maps memory of another API into the CUDA device.
pub(super) struct CudaMemoryApi {
    cuda: Arc<Cuda>,
    device: BufRef,
    import: unsafe extern "C" fn(*mut CUexternalMemory, *const ExternalMemoryDesc) -> CUresult,
    map: unsafe extern "C" fn(*mut u64, CUexternalMemory, *const ExternalBufferDesc) -> CUresult,
    destroy: unsafe extern "C" fn(CUexternalMemory) -> CUresult,
    mem_free: unsafe extern "C" fn(u64) -> CUresult,
}

impl CudaMemoryApi {
    fn new(cuda: &Arc<Cuda>, device: &BufRef) -> Result<Self, ImportError> {
        let lib = &cuda._lib;
        Ok(Self {
            import: sym!(lib, "cuImportExternalMemory"),
            map: sym!(lib, "cuExternalMemoryGetMappedBuffer"),
            destroy: sym!(lib, "cuDestroyExternalMemory"),
            mem_free: sym!(lib, "cuMemFree_v2"),
            cuda: Arc::clone(cuda),
            device: device.new_ref()?,
        })
    }

    pub(super) fn device(&self) -> &BufRef {
        &self.device
    }

    /// Maps the first `bytes` of a dedicated Vulkan allocation of `size`
    /// bytes, exported as the opaque fd `fd`.
    pub(super) fn import(
        &self,
        fd: OwnedFd,
        size: u64,
        bytes: u64,
    ) -> Result<CudaBuffer, ImportError> {
        let mut out = CudaBuffer {
            cuda: Arc::clone(&self.cuda),
            device: self.device.new_ref()?,
            destroy: self.destroy,
            mem_free: self.mem_free,
            memory: std::ptr::null_mut(),
            ptr: 0,
        };
        with_cuda_ctx(&self.cuda, ctx_of(&self.device), || {
            let desc = ExternalMemoryDesc {
                kind: CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD,
                handle: [fd.as_raw_fd() as u64, 0],
                size,
                flags: CUDA_EXTERNAL_MEMORY_DEDICATED,
                reserved: [0; 16],
            };
            // SAFETY: the context is current, `desc` describes a live fd, and
            // `out` frees what exists when a call fails.
            unsafe {
                check(
                    (self.import)(&mut out.memory, &desc),
                    "cuImportExternalMemory",
                )?;
                // CUDA owns the fd after a successful import.
                let _ = fd.into_raw_fd();
                let desc = ExternalBufferDesc {
                    offset: 0,
                    size: bytes,
                    flags: 0,
                    reserved: [0; 16],
                };
                check(
                    (self.map)(&mut out.ptr, out.memory, &desc),
                    "cuExternalMemoryGetMappedBuffer",
                )
            }
        })?;
        Ok(out)
    }
}

/// Memory of another API at a CUDA address.
pub(super) struct CudaBuffer {
    cuda: Arc<Cuda>,
    device: BufRef,
    destroy: unsafe extern "C" fn(CUexternalMemory) -> CUresult,
    mem_free: unsafe extern "C" fn(u64) -> CUresult,
    memory: CUexternalMemory,
    ptr: u64,
}

// SAFETY: the handles have no thread affinity: each call pushes the context
// on the calling thread.
unsafe impl Send for CudaBuffer {}
// SAFETY: a shared reference only gives the address.
unsafe impl Sync for CudaBuffer {}

impl CudaBuffer {
    pub(super) fn ptr(&self) -> u64 {
        self.ptr
    }
}

impl Drop for CudaBuffer {
    fn drop(&mut self) {
        let _ = with_cuda_ctx(&self.cuda, ctx_of(&self.device), || {
            // SAFETY: the owner drops this when no frame and no encoder use
            // the memory. The mapping goes before the memory.
            unsafe {
                if self.ptr != 0 {
                    check((self.mem_free)(self.ptr), "cuMemFree")?;
                }
                if !self.memory.is_null() {
                    check((self.destroy)(self.memory), "cuDestroyExternalMemory")?;
                }
            }
            Ok(())
        })
        .inspect_err(|e| log::warn!("{e}"));
    }
}

/// The CUDA context of an FFmpeg CUDA device.
fn ctx_of(device: &BufRef) -> CUcontext {
    // SAFETY: every `BufRef` in this module that comes here is a CUDA device
    // context, whose `hwctx` is an `AVCUDADeviceContext`.
    unsafe {
        let dev = (*device.as_ptr()).data.cast::<ffi::AVHWDeviceContext>();
        (*(*dev).hwctx.cast::<ffi::AVCUDADeviceContext>())
            .cuda_ctx
            .cast()
    }
}

/// The NVIDIA importer.
pub struct CudaImporter {
    cuda: Arc<Cuda>,
    /// The end of the last import that did not wait.
    event: Option<Arc<CudaEvent>>,
    /// The copy engine. `None` with `NYXOV_VK_COPY=0` and after a Vulkan
    /// error.
    vk: Option<VkCopy>,
    /// The size of the frames for the encoder. A new size opens it again.
    size: (u32, u32),
    /// The frames of the copy engine for `size`: their context and format.
    /// The open encoder takes no others, so frames that go through GL use
    /// them too. `None`: GL makes all frames, in NV12.
    rgb: Option<(BufRef, ffi::AVPixelFormat)>,
    /// The target texture registered with CUDA. Null before the first
    /// frame.
    resource: CUgraphicsResource,
    /// The CUDA ordinal of the GPU.
    ordinal: i32,
    /// Made for the first frame that needs it: EGL also loads Mesa and LLVM
    /// into the process.
    gl: Option<Gl>,
    device: BufRef,
    cuda_ctx: CUcontext,
    /// The stream of the device context. The context owns it.
    stream: CUstream,
    /// CUDA frames context for the current software format and size.
    frames: Option<(BufRef, ffi::AVPixelFormat, u32, u32)>,
    /// GL converts to NV12. `NYXOV_NV12=0` gives NVENC RGB frames: the
    /// same FPS, 24 MiB more VRAM at 1080p.
    nv12: bool,
}

// SAFETY: the GL context is made current and the CUDA context is pushed on
// the calling thread in each call. The owner uses the importer from one
// thread at a time (`&mut self`).
unsafe impl Send for CudaImporter {}

impl CudaImporter {
    pub(super) fn open() -> Result<Self, ImportError> {
        let cuda = Arc::new(Cuda::load()?);
        let copy = std::env::var_os("NYXOV_VK_COPY").is_none_or(|v| v != "0");
        let vk = copy
            .then(|| {
                let d = vkcopy::Device::open()?;
                Ok((ordinal_of(&cuda, d.uuid)?, d))
            })
            .and_then(off_with_warning);
        // The EGL display stays initialized, so `open_gl` gets the same one.
        let ordinal = match &vk {
            Some((ordinal, _)) => *ordinal,
            None => Display::open(DeviceMatch::Cuda(None))?
                .cuda_device
                .ok_or_else(|| ImportError::new("EGL device has no CUDA device"))?,
        };
        let device = hw_device(
            ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
            Some(&ordinal.to_string()),
            &[],
        )?;
        // SAFETY: a CUDA device context has an `AVCUDADeviceContext` as its
        // `hwctx`. No encoder uses the device yet, so the stream can be set.
        // FFmpeg creates its own context (no `primary_ctx` option), and its
        // destruction frees the stream.
        let (cuda_ctx, stream) = unsafe {
            let dev = (*device.as_ptr()).data.cast::<ffi::AVHWDeviceContext>();
            let hwctx = (*dev).hwctx.cast::<ffi::AVCUDADeviceContext>();
            let cuda_ctx: CUcontext = (*hwctx).cuda_ctx.cast();
            let mut stream = std::ptr::null_mut();
            with_cuda_ctx(&cuda, cuda_ctx, || {
                // The context reserves kernel stack for every GPU thread:
                // 30 MiB of VRAM at the default 1 KiB. We run no kernels, and
                // the driver grows the stack for an NVENC kernel that needs
                // more.
                let rc = (cuda.ctx_set_limit)(CU_LIMIT_STACK_SIZE, 16);
                if rc != 0 {
                    log::warn!("cuCtxSetLimit(stack) failed: {rc}");
                }
                check(
                    (cuda.stream_create)(&mut stream, CU_STREAM_NON_BLOCKING),
                    "cuStreamCreate",
                )
            })?;
            (*hwctx).stream = stream.cast();
            (cuda_ctx, stream)
        };
        nyxov_core::debug::vram_step("cuda-ctx");
        let vk = vk
            .map(|(_, d)| VkCopy::open(d, CudaMemoryApi::new(&cuda, &device)?))
            .and_then(off_with_warning);
        let mut out = Self {
            cuda,
            event: None,
            vk,
            size: (0, 0),
            rgb: None,
            resource: std::ptr::null_mut(),
            ordinal,
            gl: None,
            device,
            cuda_ctx,
            stream,
            frames: None,
            nv12: std::env::var_os("NYXOV_NV12").is_none_or(|v| v != "0"),
        };
        if out.vk.is_none() {
            out.open_gl()?;
        }
        Ok(out)
    }

    /// Makes the GL context when there is none.
    fn open_gl(&mut self) -> Result<&mut Gl, ImportError> {
        if self.gl.is_none() {
            let mut gl = Gl::new(Display::open(DeviceMatch::Cuda(Some(self.ordinal)))?)?;
            nyxov_core::debug::vram_step("gl-ctx");
            // Also for RGB: the mouse pointer needs its shaders.
            self.nv12 &= gl
                .enable_nv12()
                .inspect_err(|e| {
                    log::warn!("NV12 pass not available: {e}, using RGB without a mouse pointer");
                })
                .is_ok();
            self.gl = Some(gl);
        }
        Ok(self.gl.as_mut().expect("GL is open"))
    }

    /// The modifiers to offer. With the copy engine, those that Vulkan can
    /// copy from; GL can read them too.
    pub(super) fn modifiers(&self, fourcc: u32) -> Vec<u64> {
        match (&self.vk, &self.gl) {
            (Some(vk), _) => vk.modifiers(fourcc),
            (None, Some(gl)) => gl.display().modifiers(fourcc),
            (None, None) => Vec::new(),
        }
    }

    /// Unregisters the target texture from CUDA. It is not mapped here.
    fn unregister(&mut self) -> Result<(), ImportError> {
        if self.resource.is_null() {
            return Ok(());
        }
        let Some(gl) = &mut self.gl else {
            return Ok(());
        };
        let _gl = gl.current()?;
        with_cuda_ctx(&self.cuda, self.cuda_ctx, || {
            // SAFETY: the resource is registered and not mapped.
            let rc = unsafe { (self.cuda.unregister)(self.resource) };
            if rc != 0 {
                log::warn!("cuGraphicsUnregisterResource failed: {rc}");
            }
            self.resource = std::ptr::null_mut();
            Ok(())
        })
    }

    /// A new CUDA frame of `sw` data and size `w` x `h`. The frames
    /// context stays while the format and size stay.
    fn frame(
        &mut self,
        sw: ffi::AVPixelFormat,
        w: u32,
        h: u32,
    ) -> Result<frame::Video, ImportError> {
        if !matches!(&self.frames, Some((_, f, fw, fh)) if (*f, *fw, *fh) == (sw, w, h)) {
            self.frames = None;
            let frames = hw_frames(
                &self.device,
                ffi::AVPixelFormat::AV_PIX_FMT_CUDA,
                sw,
                w,
                h,
                0,
            )?;
            self.frames = Some((frames, sw, w, h));
        }
        hw_frame(&self.frames.as_ref().expect("frames are set").0)
    }

    /// Makes the GL target `w` x `h`, in RGBA8 or in R8, and registers it with
    /// CUDA, when it changed.
    fn prepare(&mut self, w: u32, h: u32, rgba: bool) -> Result<(), ImportError> {
        if self.open_gl()?.has_target((w, h), rgba) && !self.resource.is_null() {
            return Ok(());
        }
        // The texture is about to be deleted. CUDA must drop its
        // registration first.
        self.unregister()?;
        let mut gl = self.gl.as_mut().expect("GL is open").current()?;
        let texture = gl.target(w, h, rgba)?;
        with_cuda_ctx(&self.cuda, self.cuda_ctx, || {
            // SAFETY: the GL context is current (`gl`), and `texture` is a
            // complete RGBA8 or R8 2D texture.
            check(
                unsafe {
                    (self.cuda.gl_register_image)(
                        &mut self.resource,
                        texture,
                        GL_TEXTURE_2D,
                        CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY,
                    )
                },
                "cuGraphicsGLRegisterImage",
            )
        })
    }

    /// Imports one frame. Without `defer` the GPU has read `buf` on return.
    /// With it, the GPU may still read `buf` until the returned event is
    /// done; NVENC orders after the copy by itself. No event: the read is
    /// done. After an error the GPU does not read `buf`.
    pub(super) fn import(
        &mut self,
        buf: &DmaBuf<'_>,
        out_w: u32,
        out_h: u32,
        defer: bool,
    ) -> Result<(frame::Video, Option<Arc<CudaEvent>>), ImportError> {
        let size = nv12_size(out_w, out_h);
        if let Some(out) = self.copy(buf, size) {
            return Ok((out, None));
        }
        self.draw(buf, (out_w, out_h), defer)
    }

    /// Copies `buf` on the copy engine, when its picture has `size` without a
    /// change. `None`: the frame must go through GL.
    fn copy(&mut self, buf: &DmaBuf<'_>, size: (u32, u32)) -> Option<frame::Video> {
        let new_size = self.size != size;
        if new_size {
            self.size = size;
            self.rgb = None;
        }
        let vk = self.vk.as_mut()?;
        let (_, sw) = formats(buf.fourcc)?;
        let fits = (buf.width & !1, buf.height & !1) == size
            && vk.can_copy(buf.fourcc, buf.modifier)
            // Only the first frame of a size decides how the encoder opens.
            && (new_size || self.rgb.is_some());
        if !fits {
            return None;
        }
        let copied = (|| {
            if new_size {
                vk.new_size();
                // GL draws 8 bits.
                let sw = match sw {
                    ffi::AVPixelFormat::AV_PIX_FMT_RGB0 => sw,
                    _ => ffi::AVPixelFormat::AV_PIX_FMT_BGR0,
                };
                self.rgb = Some((vk.frames(sw, size)?, sw));
            }
            // GL draws the pointer. The encoder takes both kinds of frames.
            let refused = is_ten_bit(sw) && NO_TEN_BIT.load(std::sync::atomic::Ordering::Relaxed);
            if buf.cursor.is_some() || refused {
                return Ok(None);
            }
            vk.import(buf, size).map(Some)
        })();
        copied
            .inspect_err(|e| {
                log::warn!("Vulkan copy failed: {e}; using GL from now on");
                self.vk = None;
                // The encoder is not open yet: it can take NV12.
                if new_size {
                    self.rgb = None;
                }
            })
            .ok()
            .flatten()
    }

    /// Draws `buf` with GL and copies the result into a CUDA frame.
    fn draw(
        &mut self,
        buf: &DmaBuf<'_>,
        (out_w, out_h): (u32, u32),
        defer: bool,
    ) -> Result<(frame::Video, Option<Arc<CudaEvent>>), ImportError> {
        if defer && self.event.is_none() {
            // Without an event the import waits.
            self.event = CudaEvent::new(&self.cuda, &self.device)
                .inspect_err(|e| log::warn!("{e}"))
                .ok()
                .map(Arc::new);
        }
        let event = self.event.clone().filter(|_| defer);
        let (ew, eh) = nv12_size(out_w, out_h);
        self.open_gl()?;
        if self.rgb.is_none()
            && self.nv12
            && let Err(e) = self.prepare(ew, eh * 3 / 2, false)
        {
            // After the first frame the RGB frame comes from a new frames
            // context: the encoder rejects it (`BadFrame`) and the pipeline
            // opens it again for RGB.
            log::warn!("NV12 pass failed: {e}, using RGB");
            self.nv12 = false;
            self.unregister()?;
        }
        // The bytes per row and the rows of the target. NV12: the CbCr rows
        // follow the Y rows, in the target and in the CUDA frame.
        let mut buf = buf.clone();
        let nv12 = self.nv12 && self.rgb.is_none();
        let mut swap = false;
        let (mut out, row_bytes, rows) = if let Some((frames, sw)) = &self.rgb {
            let out = hw_frame(frames)?;
            swap = *sw == ffi::AVPixelFormat::AV_PIX_FMT_BGR0;
            buf.fourcc = gl_name(buf.fourcc, swap);
            self.prepare(ew, eh, true)?;
            (out, ew * 4, eh)
        } else if nv12 {
            let out = self.frame(ffi::AVPixelFormat::AV_PIX_FMT_NV12, ew, eh)?;
            (out, ew, eh * 3 / 2)
        } else {
            self.prepare(out_w, out_h, true)?;
            // A GL RGBA8 texture has the bytes R, G, B, A in memory.
            let out = self.frame(ffi::AVPixelFormat::AV_PIX_FMT_RGB0, out_w, out_h)?;
            (out, out_w * 4, out_h)
        };
        // CUDA maps a GL resource only while its GL context is current, so
        // the guard lives until the unmap.
        let mut gl = self.gl.as_mut().expect("GL is open").current()?;
        let drawn = if nv12 {
            gl.convert_nv12(&buf, out_w, out_h)
        } else {
            gl.blit(&buf, swap)
        };
        let done = drawn.and_then(|()| {
            with_cuda_ctx(&self.cuda, self.cuda_ctx, || {
                // SAFETY: the resource is registered with the current context.
                // Work on `stream` after the map waits for the GL work. The
                // array is valid until unmap. `out` is a CUDA frame with
                // `rows` rows of `row_bytes` from `data[0]`, at pitch
                // `linesize[0]`.
                unsafe {
                    check(
                        (self.cuda.map)(1, &mut self.resource, self.stream),
                        "cuGraphicsMapResources",
                    )?;
                    let mut array = std::ptr::null_mut();
                    let mut r = (self.cuda.mapped_array)(&mut array, self.resource, 0, 0);
                    if r == 0 {
                        r = copy_to_frame(
                            &self.cuda,
                            self.stream,
                            array,
                            out.as_mut_ptr(),
                            row_bytes as usize,
                            rows as usize,
                        );
                    }
                    let rc = (self.cuda.unmap)(1, &mut self.resource, self.stream);
                    if rc != 0 {
                        log::warn!("cuGraphicsUnmapResources failed: {rc}");
                    }
                    // The DMA-BUF must not be in use when the caller gives it
                    // back to the producer. The copy reads the target, which
                    // the GL work wrote, so its end means both are done.
                    if r == 0 {
                        r = match &event {
                            Some(e) => (self.cuda.event_record)(e.event, self.stream),
                            None => (self.cuda.stream_synchronize)(self.stream),
                        };
                    }
                    check(r, "CUDA copy")
                }
            })
        });
        if let Err(e) = done {
            // The draw may be queued, and it reads the DMA-BUF.
            gl.finish();
            return Err(e);
        }
        drop(gl);
        Ok((out, event))
    }
}

/// The name that GL must read a source of `fourcc` by, so that a target
/// with the bytes R, G, B, A gets them as B, G, R, A (`swap`) or as they are.
fn gl_name(fourcc: u32, swap: bool) -> u32 {
    let mut name = fourcc.to_le_bytes();
    if swap {
        name[1] = match name[1] {
            b'R' => b'B',
            b'B' => b'R',
            other => other,
        };
    }
    u32::from_le_bytes(name)
}

/// Queues a copy of `rows` rows of `width_in_bytes` from `array` to the
/// start of the CUDA frame `f`.
///
/// # Safety
/// The CUDA context is current, `array` is a mapped array of at least
/// that size and `f` is a CUDA frame that is that large.
unsafe fn copy_to_frame(
    cuda: &Cuda,
    stream: CUstream,
    array: CUarray,
    f: *mut ffi::AVFrame,
    width_in_bytes: usize,
    rows: usize,
) -> CUresult {
    // SAFETY: see the function contract.
    unsafe {
        let copy = Memcpy2D {
            src_x_in_bytes: 0,
            src_y: 0,
            src_memory_type: CU_MEMORYTYPE_ARRAY,
            src_host: std::ptr::null(),
            src_device: 0,
            src_array: array,
            src_pitch: 0,
            dst_x_in_bytes: 0,
            dst_y: 0,
            dst_memory_type: CU_MEMORYTYPE_DEVICE,
            dst_host: std::ptr::null_mut(),
            dst_device: (*f).data[0] as u64,
            dst_array: std::ptr::null_mut(),
            dst_pitch: (*f).linesize[0] as usize,
            width_in_bytes,
            height: rows,
        };
        (cuda.memcpy_2d_async)(&copy, stream)
    }
}

/// Runs `f` with `cuda_ctx` current on this thread.
fn with_cuda_ctx<T>(
    cuda: &Cuda,
    cuda_ctx: *mut c_void,
    f: impl FnOnce() -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    // SAFETY: `cuda_ctx` lives as long as the owning device context.
    check(unsafe { (cuda.ctx_push)(cuda_ctx) }, "cuCtxPushCurrent")?;
    /// Pops the pushed context on drop, also when `f` panics.
    struct Pop<'a>(&'a Cuda);
    impl Drop for Pop<'_> {
        fn drop(&mut self) {
            let mut old = std::ptr::null_mut();
            // SAFETY: pops the context that the push above made current.
            unsafe { (self.0.ctx_pop)(&mut old) };
        }
    }
    let _pop = Pop(cuda);
    f()
}

impl Drop for CudaImporter {
    fn drop(&mut self) {
        let _ = self.unregister();
    }
}

#[cfg(test)]
use super::DmaBufPlane;
#[cfg(test)]
#[path = "../../tests/common/gbm.rs"]
mod gbm;

#[cfg(test)]
mod tests {
    use super::gbm::{XRGB8888, dmabuf, gpu_buffer, gpu_buffer_of};
    use super::*;

    /// The pixels of a GPU frame in CPU memory.
    fn download(gpu: &frame::Video) -> frame::Video {
        let mut cpu = frame::Video::empty();
        // SAFETY: both are valid frames; FFmpeg allocates `cpu`.
        let r = unsafe { ffi::av_hwframe_transfer_data(cpu.as_mut_ptr(), gpu.as_ptr(), 0) };
        assert_eq!(r, 0);
        cpu
    }

    #[test]
    fn gl_reads_the_source_in_the_byte_order_of_the_encoder() {
        let name = |n: &[u8; 4], swap| gl_name(u32::from_le_bytes(*n), swap).to_le_bytes();
        assert_eq!(&name(b"XR24", false), b"XR24");
        assert_eq!(&name(b"XR24", true), b"XB24");
        assert_eq!(&name(b"AB24", true), b"AR24");
        // 10 bits stay 10 bits: another size of the channels is garbage.
        assert_eq!(&name(b"AB30", true), b"AR30");
        assert_eq!(&name(b"XR30", false), b"XR30");
    }

    /// RGBA pixels without a pattern that a wrong tiling could hide.
    fn noise(w: u32, h: u32, seed: u32) -> Vec<u8> {
        let mut x = seed.wrapping_mul(0x9E37_79B9) | 1;
        (0..w * h)
            .flat_map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x.to_le_bytes()
            })
            .collect()
    }

    fn nvenc_candidates() -> Vec<crate::Candidate> {
        use nyxov_core::{ProfileSet, Vendor};
        let profile = ProfileSet::builtin()
            .resolve(Vendor::Nvidia, "turing", None)
            .unwrap()
            .clone();
        crate::candidates(&profile, u32::MAX, crate::BackendPreference::Auto).unwrap()
    }

    /// The deferred import gives the same pixels as the import that waits,
    /// and its `PendingRead` can outlive the importer. Prints where the time
    /// goes.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn deferred_import_gives_the_same_pixels() {
        use crate::gpu::Importer;
        use std::time::{Duration, Instant};
        let (w, h) = (1920, 1080);
        let mut raw = open_path("GL NV12");
        let b = gpu_buffer(w, h, &raw.modifiers(XRGB8888));
        let buf = dmabuf(&b, w, h);
        for seed in 1..20 {
            raw.open_gl()
                .unwrap()
                .fill(&buf, &noise(w, h, seed))
                .unwrap();
            let (now, none) = raw.import(&buf, w, h, false).unwrap();
            assert!(none.is_none());
            let (later, event) = raw.import(&buf, w, h, true).unwrap();
            event
                .expect("a deferred import has an event")
                .wait()
                .unwrap();
            let (now, later) = (download(&now), download(&later));
            assert!(now.data(0) == later.data(0) && now.data(1) == later.data(1));
        }

        let c = nvenc_candidates();
        for defer in [false, true] {
            let mut imp = Importer {
                inner: crate::gpu::ImporterInner::Cuda(Box::new(open_path("GL NV12"))),
                max_resolution: None,
                output: None,
            };
            let mut enc: Option<crate::Encoder> = None;
            let mut last = None;
            // Import, encode, wait: sum and maximum.
            let mut t = [(Duration::ZERO, Duration::ZERO); 3];
            let mut add = |i: usize, d: Duration| t[i] = (t[i].0 + d, t[i].1.max(d));
            for i in 0..180i64 {
                let start = Instant::now();
                let (f, read) = if defer {
                    imp.import_deferred(&buf, i * 16_666_667).unwrap()
                } else {
                    (imp.import(&buf, i * 16_666_667).unwrap(), None)
                };
                let imported = Instant::now();
                assert_eq!(read.is_some(), defer);
                let first = enc.is_none();
                let enc = enc.get_or_insert_with(|| crate::Encoder::open_gpu(&c, &f, 60).unwrap());
                let opened = Instant::now();
                enc.encode_gpu(f).unwrap();
                let encoded = Instant::now();
                last = read;
                if i < 179 {
                    drop(last.take());
                }
                if !first {
                    add(0, imported - start);
                    add(1, encoded - opened);
                    add(2, encoded.elapsed());
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            drop(imp);
            drop(last);
            for (name, (sum, max)) in ["import", "encode", "wait"].iter().zip(t) {
                println!("defer={defer} {name}: mean {:?}, max {max:?}", sum / 179);
            }
        }
    }

    /// An importer that takes one way for all frames of its first size.
    fn open_path(path: &str) -> CudaImporter {
        let mut imp = CudaImporter::open().unwrap();
        if path == "Vulkan copy" {
            assert!(imp.vk.is_some());
        } else {
            imp.vk = None;
            imp.open_gl().unwrap();
            imp.nv12 = path == "GL NV12";
        }
        imp
    }

    /// The Vulkan copy gives the pixels of the GL blit for each modifier that
    /// we offer first.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn vulkan_copy_gives_the_pixels_of_gl() {
        let mut gl = open_path("GL RGB");
        let mut vk = open_path("Vulkan copy");
        let first = vk.modifiers(XRGB8888);
        let egl = gl.modifiers(XRGB8888);
        println!("Vulkan {first:#x?}, EGL {egl:#x?}");
        assert!(!first.is_empty());
        for fourcc in [b"XR24", b"AR24", b"XB24", b"AB24"].map(|f| u32::from_le_bytes(*f)) {
            let egl = gl.modifiers(fourcc);
            assert!(vk.modifiers(fourcc).iter().all(|m| egl.contains(m)));
        }
        for modifier in first {
            for (w, h) in [(1920, 1080), (1366, 768)] {
                let b = gpu_buffer(w, h, &[modifier]);
                let buf = dmabuf(&b, w, h);
                // Two pictures in one buffer: the import is cached.
                for seed in [1, 2] {
                    gl.open_gl()
                        .unwrap()
                        .fill(&buf, &noise(w, h, seed))
                        .unwrap();
                    let (a, _) = gl.import(&buf, w, h, false).unwrap();
                    let (b, _) = vk.import(&buf, w, h, false).unwrap();
                    let (a, b) = (download(&a), download(&b));
                    assert_eq!(a.format(), ffmpeg_next::format::Pixel::RGBZ);
                    assert_eq!(b.format(), ffmpeg_next::format::Pixel::BGRZ);
                    for y in 0..h as usize {
                        let row = |f: &frame::Video| {
                            f.data(0)[y * f.stride(0)..][..w as usize * 4].to_vec()
                        };
                        for (x, (p, q)) in row(&a).chunks(4).zip(row(&b).chunks(4)).enumerate() {
                            assert!(
                                p[..3] == [q[2], q[1], q[0]],
                                "{modifier:#x} {w}x{h} at {x},{y}: GL {p:?}, Vulkan {q:?}"
                            );
                        }
                    }
                }
            }
        }
        assert!(vk.vk.is_some() && vk.gl.is_none(), "no frame went to GL");
    }

    /// A modifier that the copy engine cannot read goes through GL as before,
    /// and the copy engine stays for the next stream.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn compressed_buffers_go_through_gl() {
        let mut imp = open_path("Vulkan copy");
        let first = imp.modifiers(XRGB8888);
        let mut compressed = open_path("GL RGB").modifiers(XRGB8888);
        compressed.retain(|m| !first.contains(m));
        let b = gpu_buffer(1920, 1080, &compressed);
        assert!(compressed.contains(&b.2));
        let (f, _) = imp
            .import(&dmabuf(&b, 1920, 1080), 1920, 1080, false)
            .unwrap();
        assert_eq!(download(&f).format(), ffmpeg_next::format::Pixel::NV12);
        let b = gpu_buffer(1280, 720, &first);
        let (f, _) = imp
            .import(&dmabuf(&b, 1280, 720), 1280, 720, false)
            .unwrap();
        assert_eq!(download(&f).format(), ffmpeg_next::format::Pixel::BGRZ);
    }

    /// Frames of another size, with an odd size or after a Vulkan error go
    /// through GL into the open encoder, with the right colours. The copy
    /// engine takes the next frame that fits, also with R and B swapped.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn the_encoder_stays_open_when_frames_change_to_gl() {
        const XBGR8888: u32 = u32::from_le_bytes(*b"XB24");
        let c = nvenc_candidates();
        for out in [(1920, 1080), (1365, 767)] {
            let mut imp = open_path("Vulkan copy");
            let modifiers = imp.modifiers(XRGB8888);
            let mut enc: Option<crate::Encoder> = None;
            let (mut n, mut packets) = (0, 0);
            for (step, (w, h), fourcc) in [
                ("copy", out, XRGB8888),
                ("GL", (1280, 960), XRGB8888),
                ("copy", out, XRGB8888),
                ("GL", (2561, 1441), XRGB8888),
                ("copy", out, XBGR8888),
                ("copy", out, XRGB8888),
                ("lost", out, XRGB8888),
                ("lost", (1280, 960), XRGB8888),
                ("lost", out, XBGR8888),
            ] {
                if step == "lost" {
                    imp.vk = None;
                }
                let b = gpu_buffer(w, h, &modifiers);
                let mut buf = dmabuf(&b, w, h);
                buf.fourcc = fourcc;
                let colour = [200, 100, 50, 255];
                // The first call makes GL ready: it is not part of the check.
                let mut painter = open_path("GL RGB");
                painter
                    .open_gl()
                    .unwrap()
                    .fill(&buf, &colour.repeat((w * h) as usize))
                    .unwrap();
                for _ in 0..5 {
                    let before = imp.vk.as_ref().map(VkCopy::copies);
                    let (f, _) = imp.import(&buf, out.0, out.1, n % 2 == 0).unwrap();
                    let copied = imp.vk.as_ref().map(VkCopy::copies) != before;
                    assert_eq!(copied, step == "copy", "{step} {w}x{h}");
                    assert_eq!((f.width(), f.height()), nv12_size(out.0, out.1));
                    let cpu = download(&f);
                    let (format, bytes) = match copied && fourcc == XBGR8888 {
                        true => (ffmpeg_next::format::Pixel::RGBZ, [200, 100, 50]),
                        false => (ffmpeg_next::format::Pixel::BGRZ, [50, 100, 200]),
                    };
                    assert_eq!(cpu.format(), format);
                    for y in 0..f.height() as usize {
                        let row = &cpu.data(0)[y * cpu.stride(0)..][..f.width() as usize * 4];
                        assert!(
                            row.chunks(4).all(|p| p[..3] == bytes),
                            "{step} {w}x{h} row {y}: {:?}",
                            &row[..4]
                        );
                    }
                    let f = crate::GpuFrame {
                        frame: f,
                        backend: crate::Backend::Nvenc,
                        pts_ns: n * 16_666_667,
                    };
                    let enc =
                        enc.get_or_insert_with(|| crate::Encoder::open_gpu(&c, &f, 60).unwrap());
                    packets += enc.encode_gpu(f).unwrap().len();
                    n += 1;
                }
            }
            packets += enc.unwrap().finish().unwrap().len();
            assert_eq!(packets as i64, n);
        }
    }

    /// Encodes `rgba` and gives back the decoded RGB, converted with the
    /// colour tags of the stream, and the tags. `qp`: `None` keeps the profile.
    fn through_the_encoder(
        path: &str,
        codec: &str,
        rgba: &[u8],
        (w, h): (u32, u32),
        qp: Option<u32>,
    ) -> (Vec<[f64; 3]>, String) {
        use ffmpeg_next as ff;
        let mut c = nvenc_candidates();
        c.retain(|c| c.encoder == codec);
        for (_, v) in c
            .iter_mut()
            .flat_map(|c| c.option_sets.iter_mut().flatten())
            .filter(|(k, _)| *k == "qp")
        {
            if let Some(qp) = qp {
                *v = qp.to_string();
            }
        }
        // "<path> AB30": a 10-bit source.
        let (path, fourcc) = match path.strip_suffix(" AB30") {
            Some(p) => (p, u32::from_le_bytes(*b"AB30")),
            None => (path, XRGB8888),
        };
        let mut imp = open_path(path);
        let b = gpu_buffer_of(fourcc, w, h, &imp.modifiers(fourcc));
        let buf = DmaBuf {
            fourcc,
            ..dmabuf(&b, w, h)
        };
        imp.open_gl().unwrap().fill(&buf, rgba).unwrap();
        let (frame, _) = imp.import(&buf, w, h, false).unwrap();
        let f = crate::GpuFrame {
            frame,
            backend: crate::Backend::Nvenc,
            pts_ns: 0,
        };
        let mut enc = crate::Encoder::open_gpu(&c, &f, 60).unwrap();
        let par = enc.stream_params().parameters.clone();
        let mut dec = ff::codec::context::Context::from_parameters(par)
            .unwrap()
            .decoder()
            .video()
            .unwrap();
        let mut packets = enc.encode_gpu(f).unwrap();
        packets.extend(enc.finish().unwrap());
        for p in packets {
            dec.send_packet(&ff::Packet::copy(&p.data)).unwrap();
        }
        dec.send_eof().unwrap();
        let mut o = frame::Video::empty();
        dec.receive_frame(&mut o).unwrap();
        assert_eq!(o.color_range(), ff::color::Range::MPEG);
        let (kr, kb) = match o.color_space() {
            ff::color::Space::BT709 => (0.2126, 0.0722),
            ff::color::Space::BT470BG => (0.299, 0.114),
            s => panic!("colour space {s:?}"),
        };
        let kg = 1.0 - kr - kb;
        let at = |p: usize, x: usize, y: usize| f64::from(o.data(p)[y * o.stride(p) + x]);
        let mut out = Vec::new();
        for y in 0..h as usize {
            for x in 0..w as usize {
                let l = (at(0, x, y) - 16.0) / 219.0;
                let u = (at(1, x / 2, y / 2) - 128.0) / 224.0;
                let v = (at(2, x / 2, y / 2) - 128.0) / 224.0;
                let r = l + 2.0 * (1.0 - kr) * v;
                let b = l + 2.0 * (1.0 - kb) * u;
                let g = (l - kr * r - kb * b) / kg;
                out.push([r, g, b].map(|c| (c * 255.0).clamp(0.0, 255.0)));
            }
        }
        (out, format!("{:?} {:?}", o.color_space(), o.color_range()))
    }

    /// NVENC converts the RGB of the copy engine with BT.709 in limited range,
    /// as the tags say, and the colours are as near to the source as those of
    /// the GL pass. Prints the errors.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn colours_of_the_copy_match_the_source() {
        let (w, h) = (1280u32, 720u32);
        let pixels = |f: &dyn Fn(u32, u32) -> [u8; 3]| -> Vec<u8> {
            (0..w * h)
                .flat_map(|i| {
                    let [r, g, b] = f(i % w, i / w);
                    [r, g, b, 255]
                })
                .collect()
        };
        let flat = [
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 0],
            [0, 255, 255],
            [255, 0, 255],
            [255, 255, 255],
            [0, 0, 0],
            [128, 128, 128],
            [16, 16, 16],
            [235, 235, 235],
            [200, 100, 50],
            [220, 170, 140],
            [30, 60, 120],
            [90, 140, 60],
            [10, 10, 30],
        ];
        let flats = pixels(&|x, y| flat[(x / 320 + y / 180 * 4) as usize]);
        let gradients = pixels(&|x, y| {
            let v = (x * 255 / (w - 1)) as u8;
            match y / 120 {
                0 => [v, v, v],
                1 => [v, 0, 0],
                2 => [0, v, 0],
                3 => [0, 0, v],
                4 => [255, v, 255 - v],
                _ => [v, 255 - v, 128],
            }
        });
        // Strokes of one pixel, as in thin text: a 5 x 7 letter "A".
        let glyph = [0x0Eu8, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11, 0];
        let text = pixels(&|x, y| {
            let ink = glyph[(y % 8) as usize] >> (x % 6) & 1 != 0 && x % 6 < 5;
            let (fg, bg) = [
                ([255, 0, 0], [0, 0, 0]),
                ([0, 255, 0], [40, 40, 40]),
                ([80, 160, 255], [20, 20, 30]),
                ([255, 255, 255], [0, 0, 160]),
            ][(y / 180) as usize];
            if ink { fg } else { bg }
        });
        for codec in ["hevc_nvenc", "h264_nvenc"] {
            for (name, src) in [("flat", &flats), ("gradient", &gradients), ("text", &text)] {
                for qp in [Some(1), None] {
                    let mut mean = Vec::new();
                    for path in ["GL NV12", "Vulkan copy", "Vulkan copy AB30"] {
                        let (got, tags) = through_the_encoder(path, codec, src, (w, h), qp);
                        assert_eq!(tags, "BT709 MPEG", "{path}");
                        let (mut sum, mut max, mut sq) = ([0.0f64; 3], 0.0f64, 0.0);
                        let mut n = 0.0;
                        for (i, (g, s)) in got.iter().zip(src.chunks(4)).enumerate() {
                            // Patch edges are chroma subsampling, not colour.
                            let (x, y) = (i as u32 % w, i as u32 / w);
                            if name == "flat"
                                && (x % 320 < 8 || y % 180 < 8 || x % 320 > 311 || y % 180 > 171)
                            {
                                continue;
                            }
                            n += 1.0;
                            for k in 0..3 {
                                let d = g[k] - f64::from(s[k]);
                                sum[k] += d;
                                max = max.max(d.abs());
                                sq += d * d;
                            }
                        }
                        let psnr = 10.0 * (255.0 * 255.0 * 3.0 * n / sq).log10();
                        println!(
                            "{codec} qp {qp:?} {name}, {path}: mean shift R {:+.2} G {:+.2} B {:+.2}, \
                             largest error {max:.0}, PSNR {psnr:.1} dB",
                            sum[0] / n,
                            sum[1] / n,
                            sum[2] / n
                        );
                        if name == "flat" && qp.is_some() {
                            assert!(max < 4.0, "{path}: {max}");
                        }
                        mean.push(psnr);
                    }
                    assert!(mean[1] > mean[0] - 1.5, "{codec} {name}: {mean:?}");
                    // One more rounding, from 10 to 8 bits.
                    assert!(mean[2] > mean[0] - 2.0, "{codec} {name}: {mean:?}");
                }
            }
        }
    }

    /// Prints the time of one import that waits, for each path.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn import_time_per_path() {
        use std::time::{Duration, Instant};
        let (w, h) = (1920, 1080);
        for path in ["GL NV12", "GL RGB", "Vulkan copy"] {
            let mut imp = open_path(path);
            let b = gpu_buffer(w, h, &imp.modifiers(XRGB8888));
            let buf = dmabuf(&b, w, h);
            for pause in [0, 16] {
                let mut times: Vec<Duration> = (0..200)
                    .map(|_| {
                        std::thread::sleep(Duration::from_millis(pause));
                        let start = Instant::now();
                        imp.import(&buf, w, h, false).unwrap();
                        start.elapsed()
                    })
                    .skip(20)
                    .collect();
                times.sort();
                println!(
                    "{path}, pause {pause} ms: median {:?}, 95 % {:?}",
                    times[90], times[171]
                );
            }
        }
    }

    /// A new source size goes on in the open NVENC encoder.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn nvenc_goes_on_when_the_source_size_changes() {
        use crate::gpu::Importer;
        use nyxov_core::{ProfileSet, Vendor};
        let profile = ProfileSet::builtin()
            .resolve(Vendor::Nvidia, "turing", None)
            .unwrap()
            .clone();
        let c = crate::candidates(&profile, u32::MAX, crate::BackendPreference::Auto).unwrap();
        let mut imp = Importer::open(Vendor::Nvidia).unwrap();
        let modifiers = imp.modifiers(XRGB8888);
        let mut enc: Option<crate::Encoder> = None;
        let mut packets = 0;
        let sizes = [(1920, 1080), (1280, 960), (1920, 1080), (2560, 1440)];
        for i in 0..120i64 {
            let (w, h) = sizes[i as usize / 30];
            let b = gpu_buffer(w, h, &modifiers);
            let buf = dmabuf(&b, w, h);
            let f = imp.import(&buf, i * 16_666_667).unwrap();
            assert_eq!((f.width(), f.height()), (1920, 1080), "{w}x{h}");
            let enc = enc.get_or_insert_with(|| crate::Encoder::open_gpu(&c, &f, 60).unwrap());
            packets += enc.encode_gpu(f).unwrap().len();
        }
        packets += enc.unwrap().finish().unwrap().len();
        assert_eq!(packets, 120);

        imp.follow_size();
        let b = gpu_buffer(1280, 960, &modifiers);
        let buf = dmabuf(&b, 1280, 960);
        let f = imp.import(&buf, 0).unwrap();
        assert_eq!((f.width(), f.height()), (1280, 960));
    }

    /// A white pointer on a black picture: white in its rectangle, black
    /// around it, no color in both.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn the_pointer_is_drawn_in_its_rectangle_only() {
        let mut imp = open_path("GL NV12");
        let mut copy = open_path("Vulkan copy");
        let b = gpu_buffer(1920, 1080, &copy.modifiers(XRGB8888));
        let pixels = [255u8; 64 * 64 * 4];
        let buf = DmaBuf {
            cursor: Some(crate::gpu::DmaBufCursor {
                serial: 1,
                width: 64,
                height: 64,
                pixels: &pixels,
                rect: [0.5, 0.5, 64.0 / 1920.0, 64.0 / 1080.0],
            }),
            ..dmabuf(&b, 1920, 1080)
        };
        let (gpu, _) = imp.import(&buf, 1920, 1080, false).unwrap();
        let mut cpu = frame::Video::empty();
        // SAFETY: both are valid frames; FFmpeg allocates `cpu`.
        let r = unsafe { ffi::av_hwframe_transfer_data(cpu.as_mut_ptr(), gpu.as_ptr(), 0) };
        assert_eq!(r, 0);
        let y = |x: usize, y: usize| cpu.data(0)[y * cpu.stride(0) + x];
        for (x, row) in [(960, 540), (1023, 540), (960, 603), (1023, 603)] {
            assert_eq!(y(x, row), 235, "{x},{row}");
        }
        for (x, row) in [(958, 560), (1025, 560), (980, 538), (980, 605)] {
            assert_eq!(y(x, row), 16, "{x},{row}");
        }
        for row in 0..540 {
            let row = &cpu.data(1)[row * cpu.stride(1)..][..1920];
            assert!(row.iter().all(|&b| b == 128));
        }

        // RGB from the start, as with `NYXOV_NV12=0`.
        let mut rgb = CudaImporter::open().unwrap();
        (rgb.vk, rgb.nv12) = (None, false);
        let (gpu, _) = rgb.import(&buf, 1920, 1080, false).unwrap();
        let cpu = download(&gpu);
        assert_eq!(cpu.format(), ffmpeg_next::format::Pixel::RGBZ);
        let b = |x: usize, y: usize| cpu.data(0)[y * cpu.stride(0) + x * 4];
        assert_eq!((b(960, 540), b(1023, 603)), (255, 255));
        assert_eq!((b(959, 540), b(1024, 603)), (0, 0));

        // With the copy engine: GL draws the frames with a pointer, and the
        // copy takes the others, all in one kind of frames.
        for (cursor, white) in [(buf.cursor, 255), (None, 0), (buf.cursor, 255)] {
            let buf = DmaBuf {
                cursor,
                ..buf.clone()
            };
            let (gpu, _) = copy.import(&buf, 1920, 1080, false).unwrap();
            let cpu = download(&gpu);
            assert_eq!(cpu.format(), ffmpeg_next::format::Pixel::BGRZ);
            let b = |x: usize, y: usize| cpu.data(0)[y * cpu.stride(0) + x * 4];
            assert_eq!((b(960, 540), b(1023, 603)), (white, white));
            assert_eq!((b(959, 540), b(1024, 603)), (0, 0));
        }
        let copies = copy.vk.as_ref().map(VkCopy::copies);
        assert_eq!(copies, Some(1), "no copy failed");
    }

    /// The recorder starts on a 10-bit desktop, then a game shows its own
    /// 8-bit picture, and back: one encoder takes all of them from the copy
    /// engine, and the picture stays the same.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn one_encoder_takes_10_bit_and_8_bit_copies() {
        use ffmpeg_next as ff;
        let (w, h) = (1280u32, 720u32);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i % w / 5) as u8, (i / w / 3) as u8, 90, 255])
            .collect();
        for codec in ["h264_nvenc", "hevc_nvenc"] {
            let mut c = nvenc_candidates();
            c.retain(|c| c.encoder == codec);
            let mut imp = open_path("Vulkan copy");
            // GBM makes only the first two. The others have their layout.
            let made = [*b"AB30", *b"XR24"].map(|name| {
                let fourcc = u32::from_le_bytes(name);
                gpu_buffer_of(fourcc, w, h, &imp.modifiers(fourcc))
            });
            let names = [*b"AB30", *b"XR24", *b"XR30", *b"XB24"].map(u32::from_le_bytes);
            let mut enc: Option<crate::Encoder> = None;
            let mut packets = Vec::new();
            for i in 0..40 {
                let k = i / 5 % 4;
                let buf = DmaBuf {
                    fourcc: names[k],
                    ..dmabuf(&made[k % 2], w, h)
                };
                imp.open_gl().unwrap().fill(&buf, &rgba).unwrap();
                let f = crate::GpuFrame {
                    frame: imp.import(&buf, w, h, false).unwrap().0,
                    backend: crate::Backend::Nvenc,
                    pts_ns: i as i64 * 16_666_667,
                };
                let enc = enc.get_or_insert_with(|| crate::Encoder::open_gpu(&c, &f, 60).unwrap());
                packets.extend(enc.encode_gpu(f).unwrap());
            }
            assert_eq!(imp.vk.as_ref().map(VkCopy::copies), Some(40));
            let mut enc = enc.unwrap();
            packets.extend(enc.finish().unwrap());
            let par = enc.stream_params().parameters.clone();
            let mut dec = ff::codec::context::Context::from_parameters(par)
                .unwrap()
                .decoder()
                .video()
                .unwrap();
            let (mut first, mut n, mut o) = (None, 0, frame::Video::empty());
            let mut take = |dec: &mut ff::decoder::Video| {
                while dec.receive_frame(&mut o).is_ok() {
                    assert_eq!(o.format(), ff::format::Pixel::YUV420P, "8 bits");
                    let spots: Vec<i32> = (0..3)
                        .flat_map(|p| [(40, 40), (300, 100), (600, 340)].map(|(x, y)| (p, x, y)))
                        .map(|(p, x, y)| i32::from(o.data(p)[y * o.stride(p) + x]))
                        .collect();
                    let want = first.get_or_insert_with(|| spots.clone());
                    for (a, b) in want.iter().zip(&spots) {
                        assert!(
                            (a - b).abs() <= 3,
                            "{codec}, picture {n}: {want:?} {spots:?}"
                        );
                    }
                    n += 1;
                }
            };
            for p in packets {
                dec.send_packet(&ff::Packet::copy(&p.data)).unwrap();
                take(&mut dec);
            }
            dec.send_eof().unwrap();
            take(&mut dec);
            assert_eq!(n, 40);
        }
    }

    /// A black source must give black in every pixel of both planes, for
    /// odd and downscaled sizes too.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn nv12_covers_odd_and_scaled_sizes_and_rgb_still_works() {
        let mut imp = open_path("GL NV12");
        assert!(imp.nv12, "NV12 is the default");
        // AB30: a KMS scanout buffer.
        let ab30 = u32::from_le_bytes(*b"AB30");
        for (fourcc, src, out, want) in [
            (XRGB8888, (1920, 1080), (1920, 1080), (1920, 1080)),
            (ab30, (1920, 1080), (1920, 1080), (1920, 1080)),
            (XRGB8888, (1365, 767), (1365, 767), (1364, 766)),
            (XRGB8888, (1919, 1079), (1280, 720), (1280, 720)),
            (XRGB8888, (2560, 1440), (1706, 960), (1706, 960)),
        ] {
            let modifiers = imp.modifiers(fourcc);
            let b = gpu_buffer_of(fourcc, src.0, src.1, &modifiers);
            let buf = DmaBuf {
                fourcc,
                ..dmabuf(&b, src.0, src.1)
            };
            imp.nv12 = true;
            let (gpu, _) = imp.import(&buf, out.0, out.1, false).unwrap();
            assert_eq!((gpu.width(), gpu.height()), want, "{src:?} -> {out:?}");
            let mut cpu = frame::Video::empty();
            // SAFETY: both are valid frames; FFmpeg allocates `cpu`.
            let r = unsafe { ffi::av_hwframe_transfer_data(cpu.as_mut_ptr(), gpu.as_ptr(), 0) };
            assert_eq!(r, 0);
            assert_eq!(cpu.format(), ffmpeg_next::format::Pixel::NV12);
            for (plane, rows, value) in [(0, want.1, 16u8), (1, want.1 / 2, 128)] {
                for y in 0..rows as usize {
                    let row = &cpu.data(plane)[y * cpu.stride(plane)..][..want.0 as usize];
                    let bad = row.iter().position(|&b| b != value);
                    assert_eq!(bad, None, "{src:?} -> {out:?} plane {plane} row {y}");
                }
            }

            // The same steps as the fallback in `import`.
            imp.nv12 = false;
            imp.unregister().unwrap();
            let (rgb, _) = imp.import(&buf, out.0, out.1, false).unwrap();
            assert_eq!((rgb.width(), rgb.height()), out);
        }
    }
}
