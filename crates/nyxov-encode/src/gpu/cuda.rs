//! NVIDIA importer: DMA-BUF -> EGLImage -> GL texture -> CUDA frame.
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
use super::vkcopy::VkCopy;
use super::{BufRef, DmaBuf, ImportError, err, hw_device, hw_frame, hw_frames};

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

fn open_vk(cuda: &Arc<Cuda>, device: &BufRef) -> Result<VkCopy, ImportError> {
    VkCopy::open(CudaMemoryApi::new(cuda, device)?)
}

/// Maps memory of another API into the CUDA device.
pub(super) struct CudaMemoryApi {
    cuda: Arc<Cuda>,
    device: BufRef,
    get_device: unsafe extern "C" fn(*mut i32) -> CUresult,
    get_uuid: unsafe extern "C" fn(*mut [u8; 16], i32) -> CUresult,
    import: unsafe extern "C" fn(*mut CUexternalMemory, *const ExternalMemoryDesc) -> CUresult,
    map: unsafe extern "C" fn(*mut u64, CUexternalMemory, *const ExternalBufferDesc) -> CUresult,
    destroy: unsafe extern "C" fn(CUexternalMemory) -> CUresult,
    mem_free: unsafe extern "C" fn(u64) -> CUresult,
}

impl CudaMemoryApi {
    fn new(cuda: &Arc<Cuda>, device: &BufRef) -> Result<Self, ImportError> {
        let lib = &cuda._lib;
        Ok(Self {
            get_device: sym!(lib, "cuCtxGetDevice"),
            get_uuid: sym!(lib, "cuDeviceGetUuid_v2"),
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

    /// The UUID of the CUDA device, which Vulkan reports as well.
    pub(super) fn uuid(&self) -> Result<[u8; 16], ImportError> {
        let (mut device, mut uuid) = (0, [0; 16]);
        with_cuda_ctx(&self.cuda, ctx_of(&self.device), || {
            // SAFETY: the context is current and both out pointers are valid.
            unsafe {
                check((self.get_device)(&mut device), "cuCtxGetDevice")?;
                check((self.get_uuid)(&mut uuid, device), "cuDeviceGetUuid")
            }
        })?;
        Ok(uuid)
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
    /// `NYXOV_VK_COPY=1`: the copy engine copies the frames in place of GL.
    /// `None` after the first frame that it cannot copy.
    vk: Option<VkCopy>,
    /// The target texture registered with CUDA. Null before the first
    /// frame.
    resource: CUgraphicsResource,
    gl: Gl,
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
        let display = Display::open(DeviceMatch::Cuda)?;
        let ordinal = display
            .cuda_device
            .ok_or_else(|| ImportError::new("EGL device has no CUDA device"))?;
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
        let mut gl = Gl::new(display)?;
        nyxov_core::debug::vram_step("gl-ctx");
        let nv12 = std::env::var_os("NYXOV_NV12").is_none_or(|v| v != "0")
            && gl
                .enable_nv12()
                .inspect_err(|e| log::warn!("NV12 pass not available: {e}, using RGB"))
                .is_ok();
        let vk = if std::env::var("NYXOV_VK_COPY").is_ok_and(|v| v == "1") {
            open_vk(&cuda, &device)
                .inspect_err(|e| log::warn!("Vulkan copy not available: {e}, using GL"))
                .ok()
        } else {
            None
        };
        Ok(Self {
            cuda,
            event: None,
            vk,
            resource: std::ptr::null_mut(),
            gl,
            device,
            cuda_ctx,
            stream,
            frames: None,
            nv12,
        })
    }

    pub(super) fn modifiers(&self, fourcc: u32) -> Vec<u64> {
        let mut mods = self.gl.display().modifiers(fourcc);
        // Vulkan cannot copy from the compressed modifiers of EGL.
        if let Some(vk) = &self.vk {
            mods.retain(|&m| vk.can_copy(fourcc, m));
        }
        mods
    }

    /// Unregisters the target texture from CUDA. It is not mapped here.
    fn unregister(&mut self) -> Result<(), ImportError> {
        if self.resource.is_null() {
            return Ok(());
        }
        let _gl = self.gl.current()?;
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

    /// Makes the GL target `w` x `h` and registers it with CUDA, when the
    /// size changed.
    fn prepare(&mut self, w: u32, h: u32) -> Result<(), ImportError> {
        if self.gl.size() == (w, h) && !self.resource.is_null() {
            return Ok(());
        }
        // The texture is about to be deleted. CUDA must drop its
        // registration first.
        self.unregister()?;
        let mut gl = self.gl.current()?;
        let texture = gl.target(w, h)?;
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
        if let Some(vk) = &mut self.vk {
            let copied = if (buf.width, buf.height) == (out_w, out_h) {
                vk.import(buf)
            } else {
                err("the picture needs scaling")
            };
            match copied {
                Ok(out) => return Ok((out, None)),
                // For good: a change between the paths gives the encoder
                // another frame format, and it must open again each time.
                Err(e) => log::warn!("Vulkan copy: {e}; using GL from now on"),
            }
            self.vk = None;
        }
        if defer && self.event.is_none() {
            // Without an event the import waits.
            self.event = CudaEvent::new(&self.cuda, &self.device)
                .inspect_err(|e| log::warn!("{e}"))
                .ok()
                .map(Arc::new);
        }
        let event = self.event.clone().filter(|_| defer);
        let (ew, eh) = nv12_size(out_w, out_h);
        if self.nv12
            && let Err(e) = self.prepare(ew, eh * 3 / 2)
        {
            // After the first frame the RGB frame comes from a new frames
            // context: the encoder rejects it (`BadFrame`) and the pipeline
            // opens it again for RGB.
            log::warn!("NV12 pass failed: {e}, using RGB");
            self.nv12 = false;
            self.unregister()?;
            self.gl.disable_nv12();
        }
        // The bytes per row and the rows of the target. NV12: the CbCr rows
        // follow the Y rows, in the target and in the CUDA frame.
        let (mut out, row_bytes, rows) = if self.nv12 {
            let out = self.frame(ffi::AVPixelFormat::AV_PIX_FMT_NV12, ew, eh)?;
            (out, ew, eh * 3 / 2)
        } else {
            self.prepare(out_w, out_h)?;
            // A GL RGBA8 texture has the bytes R, G, B, A in memory.
            let out = self.frame(ffi::AVPixelFormat::AV_PIX_FMT_RGB0, out_w, out_h)?;
            (out, out_w * 4, out_h)
        };
        // CUDA maps a GL resource only while its GL context is current, so
        // the guard lives until the unmap.
        let mut gl = self.gl.current()?;
        let drawn = if self.nv12 {
            gl.convert_nv12(buf, out_w, out_h)
        } else {
            gl.blit(buf)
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
mod tests {
    use super::*;
    use crate::gpu::DmaBufPlane;
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

    const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

    fn gpu_buffer(w: u32, h: u32, modifiers: &[u64]) -> (OwnedFd, u32, u64) {
        try_gpu_buffer(w, h, modifiers).expect("GBM makes no buffer")
    }

    /// An empty GPU buffer from GBM: its fd, pitch and modifier.
    fn try_gpu_buffer(w: u32, h: u32, modifiers: &[u64]) -> Option<(OwnedFd, u32, u64)> {
        type Ptr = *mut c_void;
        let node = std::fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/dri/renderD128")
            .unwrap();
        // SAFETY: the signatures are those of `gbm.h`. The device and the
        // buffer live until the end of the block; the fd stays valid after.
        unsafe {
            let lib = Library::new("libgbm.so.1").unwrap();
            let create_device: unsafe extern "C" fn(i32) -> Ptr =
                *lib.get(b"gbm_create_device\0").unwrap();
            let create: unsafe extern "C" fn(Ptr, u32, u32, u32, *const u64, u32) -> Ptr =
                *lib.get(b"gbm_bo_create_with_modifiers\0").unwrap();
            let get_fd: unsafe extern "C" fn(Ptr) -> i32 = *lib.get(b"gbm_bo_get_fd\0").unwrap();
            let get_stride: unsafe extern "C" fn(Ptr) -> u32 =
                *lib.get(b"gbm_bo_get_stride\0").unwrap();
            let get_modifier: unsafe extern "C" fn(Ptr) -> u64 =
                *lib.get(b"gbm_bo_get_modifier\0").unwrap();
            let destroy: unsafe extern "C" fn(Ptr) = *lib.get(b"gbm_bo_destroy\0").unwrap();
            let destroy_device: unsafe extern "C" fn(Ptr) =
                *lib.get(b"gbm_device_destroy\0").unwrap();
            let dev = create_device(node.as_raw_fd());
            assert!(!dev.is_null());
            let n = modifiers.len() as u32;
            let bo = create(dev, w, h, XRGB8888, modifiers.as_ptr(), n);
            if bo.is_null() {
                destroy_device(dev);
                return None;
            }
            let out = (
                OwnedFd::from_raw_fd(get_fd(bo)),
                get_stride(bo),
                get_modifier(bo),
            );
            destroy(bo);
            destroy_device(dev);
            Some(out)
        }
    }

    /// The import buffer of `gpu_buffer`.
    fn dmabuf(b: &(OwnedFd, u32, u64), width: u32, height: u32) -> DmaBuf<'_> {
        DmaBuf {
            width,
            height,
            fourcc: XRGB8888,
            modifier: b.2,
            planes: vec![DmaBufPlane {
                fd: b.0.as_fd(),
                offset: 0,
                pitch: b.1,
            }],
        }
    }

    /// The pixels of a GPU frame in CPU memory.
    fn download(gpu: &frame::Video) -> frame::Video {
        let mut cpu = frame::Video::empty();
        // SAFETY: both are valid frames; FFmpeg allocates `cpu`.
        let r = unsafe { ffi::av_hwframe_transfer_data(cpu.as_mut_ptr(), gpu.as_ptr(), 0) };
        assert_eq!(r, 0);
        cpu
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
        let mut raw = CudaImporter::open().unwrap();
        let b = gpu_buffer(w, h, &raw.modifiers(XRGB8888));
        let buf = dmabuf(&b, w, h);
        for seed in 1..20 {
            raw.gl.fill(&buf, &noise(w, h, seed)).unwrap();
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
            let mut imp = Importer::open(nyxov_core::Vendor::Nvidia).unwrap();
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

    /// The Vulkan copy gives the pixels of the GL blit for each modifier that
    /// KWin can pick, and goes back to GL for a frame that needs scaling.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn vulkan_copy_gives_the_pixels_of_gl() {
        let mut gl = CudaImporter::open().unwrap();
        gl.nv12 = false;
        gl.gl.disable_nv12();
        let mut vk = CudaImporter::open().unwrap();
        vk.vk = Some(open_vk(&vk.cuda, &vk.device).unwrap());
        let modifiers = vk.modifiers(XRGB8888);
        println!("EGL {:#x?}", gl.modifiers(XRGB8888));
        println!("Vulkan {modifiers:#x?}");
        let mut tested = 0;
        for modifier in modifiers {
            for (w, h) in [(1920, 1080), (1366, 768)] {
                let Some(b) = try_gpu_buffer(w, h, &[modifier]) else {
                    println!("{modifier:#x}: GBM makes no buffer");
                    continue;
                };
                let buf = dmabuf(&b, w, h);
                // Two pictures in one buffer: the import is cached.
                for seed in [1, 2] {
                    gl.gl.fill(&buf, &noise(w, h, seed)).unwrap();
                    let (a, _) = gl.import(&buf, w, h, false).unwrap();
                    let (b, _) = vk.import(&buf, w, h, false).unwrap();
                    assert!(vk.vk.is_some(), "{modifier:#x} went back to GL");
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
                tested += 1;
                println!("{modifier:#x} {w}x{h}: same pixels");
            }
        }
        assert!(tested > 0);
        let b = gpu_buffer(2560, 1440, &gl.modifiers(XRGB8888));
        let (f, _) = vk
            .import(&dmabuf(&b, 2560, 1440), 1920, 1080, false)
            .unwrap();
        assert_eq!((f.width(), f.height()), (1920, 1080));
        assert!(vk.vk.is_none(), "a scaled frame goes through GL");
    }

    /// Encodes with the Vulkan copy in a start and stop loop: every frame
    /// comes out, and no file descriptor or video memory stays behind.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn vulkan_copy_starts_and_stops_without_a_leak() {
        let fds = || std::fs::read_dir("/proc/self/fd").unwrap().count();
        let vram = || {
            let out = std::process::Command::new("nvidia-smi")
                .args([
                    "--query-compute-apps=pid,used_memory",
                    "--format=csv,noheader",
                ])
                .output()
                .unwrap();
            let out = String::from_utf8(out.stdout).unwrap();
            let pid = std::process::id().to_string();
            out.lines()
                .find(|l| l.split(',').next() == Some(&pid))
                .map(str::to_owned)
        };
        let c = nvenc_candidates();
        let (w, h) = (1920, 1080);
        let mut first = None;
        for round in 0..12 {
            let mut imp = CudaImporter::open().unwrap();
            imp.vk = Some(open_vk(&imp.cuda, &imp.device).unwrap());
            let modifiers = imp.modifiers(XRGB8888);
            let mut enc: Option<crate::Encoder> = None;
            let mut packets = 0;
            // KWin's 3 buffers, and new ones in the middle.
            let mut bufs: Vec<_> = (0..3).map(|_| gpu_buffer(w, h, &modifiers)).collect();
            for i in 0..60usize {
                if i == 30 {
                    bufs = (0..3).map(|_| gpu_buffer(w, h, &modifiers)).collect();
                }
                let (frame, _) = imp
                    .import(&dmabuf(&bufs[i % 3], w, h), w, h, false)
                    .unwrap();
                assert!(imp.vk.is_some());
                let f = crate::GpuFrame {
                    frame,
                    backend: crate::Backend::Nvenc,
                    pts_ns: i as i64 * 16_666_667,
                };
                let enc = enc.get_or_insert_with(|| crate::Encoder::open_gpu(&c, &f, 60).unwrap());
                packets += enc.encode_gpu(f).unwrap().len();
            }
            let inside = vram();
            // The importer goes first: the encoder keeps the memory alive.
            drop(imp);
            packets += enc.take().unwrap().finish().unwrap().len();
            assert_eq!(packets, 60);
            drop(bufs);
            println!(
                "round {round}: {} fds, open {inside:?}, closed {:?}",
                fds(),
                vram()
            );
            // The first rounds load the libraries.
            if round == 2 {
                first = Some(fds());
            }
        }
        assert_eq!(Some(fds()), first, "file descriptors leak");
    }

    /// Prints the time of one import that waits, for each path.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn import_time_per_path() {
        use std::time::{Duration, Instant};
        let (w, h) = (1920, 1080);
        for path in ["GL NV12", "GL RGB", "Vulkan copy"] {
            let mut imp = CudaImporter::open().unwrap();
            match path {
                "GL RGB" => {
                    imp.nv12 = false;
                    imp.gl.disable_nv12();
                }
                "Vulkan copy" => imp.vk = Some(open_vk(&imp.cuda, &imp.device).unwrap()),
                _ => {}
            }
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
            let (fd, pitch, modifier) = gpu_buffer(w, h, &modifiers);
            let buf = DmaBuf {
                width: w,
                height: h,
                fourcc: XRGB8888,
                modifier,
                planes: vec![DmaBufPlane {
                    fd: fd.as_fd(),
                    offset: 0,
                    pitch,
                }],
            };
            let f = imp.import(&buf, i * 16_666_667).unwrap();
            assert_eq!((f.width(), f.height()), (1920, 1080), "{w}x{h}");
            let enc = enc.get_or_insert_with(|| crate::Encoder::open_gpu(&c, &f, 60).unwrap());
            packets += enc.encode_gpu(f).unwrap().len();
        }
        packets += enc.unwrap().finish().unwrap().len();
        assert_eq!(packets, 120);

        imp.follow_size();
        let (fd, pitch, modifier) = gpu_buffer(1280, 960, &modifiers);
        let buf = DmaBuf {
            width: 1280,
            height: 960,
            fourcc: XRGB8888,
            modifier,
            planes: vec![DmaBufPlane {
                fd: fd.as_fd(),
                offset: 0,
                pitch,
            }],
        };
        let f = imp.import(&buf, 0).unwrap();
        assert_eq!((f.width(), f.height()), (1280, 960));
    }

    /// A black source must give black in every pixel of both planes, for
    /// odd and downscaled sizes too.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn nv12_covers_odd_and_scaled_sizes_and_rgb_still_works() {
        let mut imp = CudaImporter::open().unwrap();
        assert!(imp.nv12, "NV12 is the default");
        let modifiers = imp.modifiers(XRGB8888);
        for (src, out, want) in [
            ((1920, 1080), (1920, 1080), (1920, 1080)),
            ((1365, 767), (1365, 767), (1364, 766)),
            ((1919, 1079), (1280, 720), (1280, 720)),
            ((2560, 1440), (1706, 960), (1706, 960)),
        ] {
            let (fd, pitch, modifier) = gpu_buffer(src.0, src.1, &modifiers);
            let buf = DmaBuf {
                width: src.0,
                height: src.1,
                fourcc: XRGB8888,
                modifier,
                planes: vec![DmaBufPlane {
                    fd: fd.as_fd(),
                    offset: 0,
                    pitch,
                }],
            };
            imp.nv12 = true;
            imp.gl.enable_nv12().unwrap();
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
            imp.gl.disable_nv12();
            let (rgb, _) = imp.import(&buf, out.0, out.1, false).unwrap();
            assert_eq!((rgb.width(), rgb.height()), out);
        }
    }
}
