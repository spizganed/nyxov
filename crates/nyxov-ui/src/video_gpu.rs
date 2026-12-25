//! The player's GPU path on Linux: an NVDEC frame, scaled to the size on
//! screen and converted to BGRA by `scale_cuda`, reaches the texture on
//! screen without a copy through memory. GPUI's Vulkan device exports a
//! buffer (external memory), CUDA imports it and copies the frame in, and
//! wgpu copies the buffer into a GPU-written dynamic texture. The pixels are
//! the same bytes as on the CPU path, so the colours are the same.
//!
//! If a step fails (no `VK_KHR_external_memory_fd`, CUDA and Vulkan on
//! different GPUs, a lost device), `disable` turns the path off for the
//! process, logs once, and the player copies frames to memory as before.
//!
//! VA-API frames come through a DMA-BUF instead of CUDA (`drm`).

use std::ffi::{c_int, c_uint, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ash::vk;
use ffmpeg_next::ffi;
use gpui_kit::{Bounds, DevicePixels, Pixels, Size, Window};
use gpui_renderer_wgpu::{WgpuContext, WgpuDynamicTexture, wgpu, wgpu_context};

use crate::media::{self, MediaError};

#[path = "video_gpu_drm.rs"]
pub mod drm;

/// A BGRA picture on the GPU.
pub enum GpuFrame {
    Cuda(CudaFrame),
    Drm(drm::DrmFrame),
}

impl GpuFrame {
    pub fn width(&self) -> u32 {
        match self {
            Self::Cuda(f) => f.width(),
            Self::Drm(f) => f.width(),
        }
    }

    pub fn height(&self) -> u32 {
        match self {
            Self::Cuda(f) => f.height(),
            Self::Drm(f) => f.height(),
        }
    }

    /// Tight BGRA rows in memory, for the fallback.
    pub fn download(&self) -> Result<Vec<u8>, MediaError> {
        match self {
            Self::Cuda(f) => f.download(),
            Self::Drm(f) => f.download(),
        }
    }
}

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Whether the decoder should keep CUDA frames for this path.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Turn the path off for the rest of the process. Logs the first time.
pub fn disable(why: &str) {
    if ENABLED.swap(false, Ordering::Relaxed) {
        log::warn!("GPU video path off ({why}); copying frames through memory");
    }
}

type CuResult = c_int;
type CuContext = *mut c_void;
type CuStream = *mut c_void;
type CuExternalMemory = *mut c_void;
type CuDevicePtr = u64;

/// `AVCUDADeviceContext` (libavutil/hwcontext_cuda.h).
#[repr(C)]
struct AvCudaDeviceContext {
    cuda_ctx: CuContext,
    stream: CuStream,
    internal: *mut c_void,
}

/// `CUDA_EXTERNAL_MEMORY_HANDLE_DESC`. `handle` is a union; an fd is its
/// first `int`.
#[repr(C)]
struct ExternalMemoryDesc {
    kind: c_uint,
    handle: [u64; 2],
    size: u64,
    flags: c_uint,
    reserved: [c_uint; 16],
}

/// `CUDA_EXTERNAL_MEMORY_BUFFER_DESC`.
#[repr(C)]
struct ExternalBufferDesc {
    offset: u64,
    size: u64,
    flags: c_uint,
    reserved: [c_uint; 16],
}

/// `CUDA_MEMCPY2D`.
#[repr(C)]
#[derive(Default)]
struct Memcpy2d {
    src_x: usize,
    src_y: usize,
    src_type: c_uint,
    src_host: usize,
    src_device: CuDevicePtr,
    src_array: usize,
    src_pitch: usize,
    dst_x: usize,
    dst_y: usize,
    dst_type: c_uint,
    dst_host: usize,
    dst_device: CuDevicePtr,
    dst_array: usize,
    dst_pitch: usize,
    width: usize,
    height: usize,
}

const CU_MEMORYTYPE_DEVICE: c_uint = 2;
const CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD: c_uint = 1;
const CUDA_EXTERNAL_MEMORY_DEDICATED: c_uint = 1;
const CU_STREAM_NON_BLOCKING: c_uint = 1;
const CU_LIMIT_STACK_SIZE: c_uint = 0;

/// The driver API calls we use. FFmpeg loaded libcuda already.
struct Cuda {
    push: unsafe extern "C" fn(CuContext) -> CuResult,
    pop: unsafe extern "C" fn(*mut CuContext) -> CuResult,
    set_limit: unsafe extern "C" fn(c_uint, usize) -> CuResult,
    get_device: unsafe extern "C" fn(*mut c_int) -> CuResult,
    uuid: unsafe extern "C" fn(*mut [u8; 16], c_int) -> CuResult,
    import: unsafe extern "C" fn(*mut CuExternalMemory, *const ExternalMemoryDesc) -> CuResult,
    map: unsafe extern "C" fn(
        *mut CuDevicePtr,
        CuExternalMemory,
        *const ExternalBufferDesc,
    ) -> CuResult,
    destroy: unsafe extern "C" fn(CuExternalMemory) -> CuResult,
    free: unsafe extern "C" fn(CuDevicePtr) -> CuResult,
    copy: unsafe extern "C" fn(*const Memcpy2d, CuStream) -> CuResult,
    stream_create: unsafe extern "C" fn(*mut CuStream, c_uint) -> CuResult,
    stream_sync: unsafe extern "C" fn(CuStream) -> CuResult,
    stream_destroy: unsafe extern "C" fn(CuStream) -> CuResult,
}

fn cuda() -> Result<&'static Cuda, String> {
    static CUDA: OnceLock<Option<Cuda>> = OnceLock::new();
    // SAFETY: each symbol is the driver API function of that name, cast to
    // its C signature. The library stays loaded for the process.
    CUDA.get_or_init(|| unsafe {
        let lib = libc::dlopen(c"libcuda.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return None;
        }
        /// The symbol `name` as a function pointer `T`.
        unsafe fn find<T>(lib: *mut c_void, name: &str) -> Option<T> {
            let name = std::ffi::CString::new(name).ok()?;
            // SAFETY: the caller names `T` as the symbol's C signature.
            unsafe {
                let p = libc::dlsym(lib, name.as_ptr());
                (!p.is_null()).then(|| std::mem::transmute_copy::<*mut c_void, T>(&p))
            }
        }
        Some(Cuda {
            push: find(lib, "cuCtxPushCurrent_v2")?,
            pop: find(lib, "cuCtxPopCurrent_v2")?,
            set_limit: find(lib, "cuCtxSetLimit")?,
            get_device: find(lib, "cuCtxGetDevice")?,
            uuid: find(lib, "cuDeviceGetUuid")?,
            import: find(lib, "cuImportExternalMemory")?,
            map: find(lib, "cuExternalMemoryGetMappedBuffer")?,
            destroy: find(lib, "cuDestroyExternalMemory")?,
            free: find(lib, "cuMemFree_v2")?,
            copy: find(lib, "cuMemcpy2DAsync_v2")?,
            stream_create: find(lib, "cuStreamCreate")?,
            stream_sync: find(lib, "cuStreamSynchronize")?,
            stream_destroy: find(lib, "cuStreamDestroy_v2")?,
        })
    })
    .as_ref()
    .ok_or_else(|| "libcuda.so.1 not usable".to_string())
}

fn check(rc: CuResult, what: &str) -> Result<(), String> {
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("{what} failed ({rc})"))
    }
}

/// A CUDA context made current on this thread until drop.
struct Current(&'static Cuda);

impl Current {
    fn push(cu: &'static Cuda, ctx: CuContext) -> Result<Self, String> {
        // SAFETY: `ctx` is a live context (its device reference is held).
        check(unsafe { (cu.push)(ctx) }, "cuCtxPushCurrent")?;
        Ok(Self(cu))
    }
}

impl Drop for Current {
    fn drop(&mut self) {
        let mut old = std::ptr::null_mut();
        // SAFETY: pops the context that `push` made current.
        unsafe { (self.0.pop)(&mut old) };
    }
}

/// Shrink the stack that CUDA keeps in VRAM for every GPU thread, on the
/// device of `ctx` (a decoder that is not open yet). 30 MiB less; the driver
/// grows it when a kernel needs more.
pub fn small_stack(ctx: &mut ffmpeg_next::codec::context::Context) {
    let Ok(cu) = cuda() else { return };
    // SAFETY: `attach_hw` set a CUDA device on this valid context.
    unsafe {
        let device = (*(*ctx.as_mut_ptr()).hw_device_ctx)
            .data
            .cast::<ffi::AVHWDeviceContext>();
        let hw = (*device).hwctx.cast::<AvCudaDeviceContext>();
        if let Ok(_current) = Current::push(cu, (*hw).cuda_ctx) {
            (cu.set_limit)(CU_LIMIT_STACK_SIZE, 16);
        }
    }
}

/// The device reference, CUDA context and stream of a CUDA frame.
///
/// # Safety
/// `f` must be a valid frame with a CUDA `hw_frames_ctx`.
unsafe fn device_of(
    f: *const ffi::AVFrame,
) -> Result<(*mut ffi::AVBufferRef, CuContext, CuStream), String> {
    // SAFETY: the caller's guarantee; the device context of a CUDA frames
    // context holds an `AVCUDADeviceContext`. Each link is checked for null.
    unsafe {
        let buf = (*f).hw_frames_ctx;
        if buf.is_null() || (*buf).data.is_null() {
            return Err("the frame has no frames context".into());
        }
        let frames = (*buf).data.cast::<ffi::AVHWFramesContext>();
        if (*frames).device_ctx.is_null() || (*(*frames).device_ctx).hwctx.is_null() {
            return Err("the frames context has no CUDA device".into());
        }
        let hw = (*(*frames).device_ctx).hwctx.cast::<AvCudaDeviceContext>();
        Ok(((*frames).device_ref, (*hw).cuda_ctx, (*hw).stream))
    }
}

/// A BGRA frame in CUDA memory from `scale_cuda`, finished on the GPU.
pub struct CudaFrame(*mut ffi::AVFrame);

// SAFETY: the frame is only read after `take`; FFmpeg's buffer references
// and CUDA calls are thread safe.
unsafe impl Send for CudaFrame {}
unsafe impl Sync for CudaFrame {}

impl CudaFrame {
    /// Wait until the GPU wrote `f`, then move it out (`f` is left empty).
    /// On an error `f` is unchanged.
    pub fn take(f: &mut ffmpeg_next::frame::Video) -> Result<Self, String> {
        let cu = cuda()?;
        // SAFETY: `f` is checked to be a CUDA frame. The new frame takes
        // over its references.
        unsafe {
            let f = f.as_mut_ptr();
            if (*f).format != ffi::AVPixelFormat::AV_PIX_FMT_CUDA as c_int
                || (*f).hw_frames_ctx.is_null()
            {
                return Err("not a CUDA frame".into());
            }
            let (_, ctx, stream) = device_of(f)?;
            let frames = (*(*f).hw_frames_ctx).data.cast::<ffi::AVHWFramesContext>();
            if (*frames).sw_format != ffi::AVPixelFormat::AV_PIX_FMT_BGRA {
                return Err("the GPU scaler gave no BGRA".into());
            }
            // The copy in `Target::show` reads `height` rows of `width * 4`
            // bytes at `linesize` from `data[0]`.
            let row = i64::from((*f).width).checked_mul(4);
            if (*f).width <= 0
                || (*f).height <= 0
                || (*f).data[0].is_null()
                || row.is_none_or(|row| i64::from((*f).linesize[0]) < row)
            {
                return Err("the CUDA frame has a bad size or pitch".into());
            }
            let current = Current::push(cu, ctx)?;
            check((cu.stream_sync)(stream), "cuStreamSynchronize")?;
            drop(current);
            let out = ffi::av_frame_alloc();
            if out.is_null() {
                return Err("av_frame_alloc failed".into());
            }
            ffi::av_frame_move_ref(out, f);
            Ok(Self(out))
        }
    }

    pub fn width(&self) -> u32 {
        // SAFETY: a valid frame.
        unsafe { (*self.0).width as u32 }
    }

    pub fn height(&self) -> u32 {
        // SAFETY: a valid frame.
        unsafe { (*self.0).height as u32 }
    }

    /// Tight BGRA rows in memory, for the fallback.
    pub fn download(&self) -> Result<Vec<u8>, MediaError> {
        media::download_bgra(self.0).map(|(_, _, bgra)| bgra)
    }
}

impl Drop for CudaFrame {
    fn drop(&mut self) {
        // SAFETY: the frame belongs to this value.
        unsafe { ffi::av_frame_free(&mut self.0) };
    }
}

/// A Vulkan buffer imported into CUDA. Drop frees the CUDA side; the wgpu
/// buffer owns the Vulkan memory.
struct Import {
    cu: &'static Cuda,
    /// Keeps the CUDA context alive.
    device: *mut ffi::AVBufferRef,
    ctx: CuContext,
    memory: CuExternalMemory,
    ptr: CuDevicePtr,
    stream: CuStream,
}

impl Import {
    /// Copy `frame` into the buffer, with rows of `pitch` bytes, and wait.
    fn write(&self, frame: &CudaFrame, pitch: u32) -> Result<(), String> {
        // SAFETY: `frame` holds a finished CUDA frame of this size; the
        // buffer holds `pitch * h` bytes. The copy ends before the push
        // guard drops.
        unsafe {
            let f = &*frame.0;
            let copy = Memcpy2d {
                src_type: CU_MEMORYTYPE_DEVICE,
                src_device: f.data[0] as CuDevicePtr,
                src_pitch: f.linesize[0] as usize,
                dst_type: CU_MEMORYTYPE_DEVICE,
                dst_device: self.ptr,
                dst_pitch: pitch as usize,
                width: frame.width() as usize * 4,
                height: frame.height() as usize,
                ..Default::default()
            };
            let cu = self.cu;
            let _current = Current::push(cu, self.ctx)?;
            check((cu.copy)(&copy, self.stream), "cuMemcpy2DAsync")?;
            check((cu.stream_sync)(self.stream), "cuStreamSynchronize")?;
        }
        Ok(())
    }
}

impl Drop for Import {
    fn drop(&mut self) {
        // SAFETY: each handle was made in this context and is freed once.
        unsafe {
            if let Ok(_current) = Current::push(self.cu, self.ctx) {
                if self.ptr != 0 {
                    (self.cu.free)(self.ptr);
                }
                if !self.memory.is_null() {
                    (self.cu.destroy)(self.memory);
                }
                if !self.stream.is_null() {
                    (self.cu.stream_destroy)(self.stream);
                }
            }
            ffi::av_buffer_unref(&mut self.device);
        }
    }
}

/// How the pixels get into the buffer of a [`Target`].
enum Source {
    Cuda(Import),
    /// The image of the last frame. The GPU may still read it.
    Drm(Option<Box<drm::Image>>),
}

/// The texture on screen for frames of one size from one decoder.
pub struct Target {
    // Fields drop in order: the import before the buffer and the device.
    source: Source,
    buffer: wgpu::Buffer,
    texture: WgpuDynamicTexture,
    context: WgpuContext,
    size: Size<DevicePixels>,
    /// Bytes per buffer row (wgpu needs 256-byte rows for a copy).
    pitch: u32,
    /// The copy that reads the buffer, until the GPU ran it.
    pending: Option<wgpu::SubmissionIndex>,
}

impl Target {
    pub fn new(frame: &GpuFrame) -> Result<Self, String> {
        let context = wgpu_context().ok_or("no wgpu context")?;
        if context.device_lost() {
            return Err("device lost".into());
        }
        // The frame is BGRA; an Rgba8Unorm texture would swap red and blue.
        if context.color_texture_format() != wgpu::TextureFormat::Bgra8Unorm {
            return Err(format!(
                "texture format {:?}",
                context.color_texture_format()
            ));
        }
        let (w, h) = (frame.width(), frame.height());
        let pitch = w
            .checked_mul(4)
            .map(|row| row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT))
            .ok_or("the frame is too wide")?;
        let bytes = u64::from(pitch) * u64::from(h);
        let (source, buffer) = match frame {
            GpuFrame::Cuda(f) => {
                let (import, buffer) = import_buffer(&context, bytes, f)?;
                (Source::Cuda(import), buffer)
            }
            GpuFrame::Drm(_) => {
                let (buffer, fd, _) = export_buffer(&context, bytes, None)?;
                // SAFETY: a new fd that nobody else has.
                unsafe { libc::close(fd) };
                (Source::Drm(None), buffer)
            }
        };
        let size = Size {
            width: DevicePixels(w as i32),
            height: DevicePixels(h as i32),
        };
        let texture = context
            .create_dynamic_texture(size)
            .map_err(|e| format!("{e:#}"))?;
        Ok(Self {
            source,
            buffer,
            texture,
            context,
            size,
            pitch,
            pending: None,
        })
    }

    /// The texture's size in pixels.
    pub fn size(&self) -> Size<DevicePixels> {
        self.size
    }

    /// The device is lost: drop this target now, so the dead device goes.
    pub fn lost(&self) -> bool {
        self.context.device_lost()
    }

    /// Whether `frame` can go into this texture: same size, same decoder,
    /// and the device still draws the windows.
    pub fn fits(&self, frame: &GpuFrame) -> bool {
        let same_device = match (&self.source, frame) {
            // SAFETY: both are valid buffer references.
            (Source::Cuda(import), GpuFrame::Cuda(f)) => unsafe {
                device_of(f.0).is_ok_and(|(d, ..)| (*d).data == (*import.device).data)
            },
            (Source::Drm(_), GpuFrame::Drm(_)) => true,
            _ => false,
        };
        self.size.width.0 as u32 == frame.width()
            && self.size.height.0 as u32 == frame.height()
            && same_device
            && !self.context.device_lost()
            && wgpu_context()
                .is_some_and(|c| std::sync::Arc::ptr_eq(&c.device, &self.context.device))
    }

    /// Copy `frame` into the texture (all on the GPU). Call during paint.
    pub fn show(&mut self, frame: &GpuFrame, window: &mut Window) -> Result<(), String> {
        // The last copy must be done: it reads the buffer and the image.
        self.wait()?;
        let (w, h) = (frame.width(), frame.height());
        match (&mut self.source, frame) {
            (Source::Cuda(import), GpuFrame::Cuda(f)) => import.write(f, self.pitch)?,
            (Source::Drm(image), GpuFrame::Drm(f)) => {
                *image = Some(Box::new(drm::Image::import(&self.context, f)?));
            }
            _ => return Err("a frame of another decoder".into()),
        }
        let image = match (&self.source, frame) {
            (Source::Drm(Some(image)), GpuFrame::Drm(f)) => Some((image, f)),
            _ => None,
        };
        let (device, queue, buffer, pitch) = (
            &self.context.device,
            &self.context.queue,
            &self.buffer,
            self.pitch,
        );
        // gpui-fast's device error handler only records errors, so catch a
        // failed copy here.
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let index = self
            .texture
            .render(window, |view| {
                let mut encoder = device.create_command_encoder(&Default::default());
                if let Some((image, f)) = image {
                    image
                        .copy(&mut encoder, buffer, f, pitch)
                        .map_err(std::io::Error::other)?;
                }
                encoder.copy_buffer_to_texture(
                    wgpu::TexelCopyBufferInfo {
                        buffer,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(pitch),
                            rows_per_image: None,
                        },
                    },
                    view.texture().as_image_copy(),
                    wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                );
                Ok(queue.submit([encoder.finish()]))
            })
            .map_err(|e| format!("{e:#}"));
        if let Some(e) = gpui_kit::block_on(scope.pop()) {
            return Err(format!("frame copy: {e}"));
        }
        self.pending = index?;
        Ok(())
    }

    /// Wait until the GPU ran the last copy.
    fn wait(&mut self) -> Result<(), String> {
        let Some(index) = self.pending.take() else {
            return Ok(());
        };
        (self.context.device)
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: Some(Duration::from_secs(1)),
            })
            .map(drop)
            .map_err(|e| format!("wait for the GPU: {e}"))
    }

    pub fn paint(&self, window: &mut Window, bounds: Bounds<Pixels>) -> Result<(), String> {
        self.texture
            .paint(window, bounds)
            .map_err(|e| format!("{e:#}"))
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        // Vulkan must not lose an image that the GPU still reads.
        if matches!(self.source, Source::Drm(Some(_))) {
            let _ = self.wait();
        }
    }
}

/// A Vulkan buffer of `bytes` that CUDA, on the device of `frame`, can write.
fn import_buffer(
    context: &WgpuContext,
    bytes: u64,
    frame: &CudaFrame,
) -> Result<(Import, wgpu::Buffer), String> {
    let cu = cuda()?;
    // SAFETY: `frame` is a CUDA frame. `Import` owns each handle as soon
    // as it exists, so an early return frees it.
    unsafe {
        let (device, ctx, _) = device_of(frame.0)?;
        let mut cuda = Import {
            cu,
            device: ffi::av_buffer_ref(device),
            ctx,
            memory: std::ptr::null_mut(),
            ptr: 0,
            stream: std::ptr::null_mut(),
        };
        if cuda.device.is_null() {
            return Err("av_buffer_ref failed".into());
        }
        let _current = Current::push(cu, ctx)?;
        let mut dev = 0;
        check((cu.get_device)(&mut dev), "cuCtxGetDevice")?;
        let mut uuid = [0; 16];
        check((cu.uuid)(&mut uuid, dev), "cuDeviceGetUuid")?;
        let (buffer, fd, alloc) = export_buffer(context, bytes, Some(uuid))?;
        let desc = ExternalMemoryDesc {
            kind: CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD,
            handle: [fd as u32 as u64, 0],
            size: alloc,
            flags: CUDA_EXTERNAL_MEMORY_DEDICATED,
            reserved: [0; 16],
        };
        // On success CUDA owns the fd.
        if let Err(e) = check(
            (cu.import)(&mut cuda.memory, &desc),
            "cuImportExternalMemory",
        ) {
            libc::close(fd);
            return Err(e);
        }
        let desc = ExternalBufferDesc {
            offset: 0,
            size: bytes,
            flags: 0,
            reserved: [0; 16],
        };
        check(
            (cu.map)(&mut cuda.ptr, cuda.memory, &desc),
            "cuExternalMemoryGetMappedBuffer",
        )?;
        check(
            (cu.stream_create)(&mut cuda.stream, CU_STREAM_NON_BLOCKING),
            "cuStreamCreate",
        )?;
        Ok((cuda, buffer))
    }
}

/// A device-local Vulkan buffer of `bytes` on GPUI's device, exported as an
/// opaque fd. Returns the wgpu buffer (it owns the memory), the fd and the
/// allocation size. With the `uuid` of a CUDA device the buffer must be on it.
fn export_buffer(
    context: &WgpuContext,
    bytes: u64,
    uuid: Option<[u8; 16]>,
) -> Result<(wgpu::Buffer, c_int, u64), String> {
    let opaque = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
    // SAFETY: plain Vulkan on the handles of GPUI's live device. Each
    // object is freed on an error; after binding, wgpu owns them.
    unsafe {
        let hal = context
            .device
            .as_hal::<wgpu::hal::api::Vulkan>()
            .ok_or("not Vulkan")?;
        if !hal
            .enabled_device_extensions()
            .contains(&ash::khr::external_memory_fd::NAME)
        {
            return Err("no VK_KHR_external_memory_fd".into());
        }
        let instance = hal.shared_instance().raw_instance();
        let device = hal.raw_device();
        let physical = hal.raw_physical_device();
        let mut id = vk::PhysicalDeviceIDProperties::default();
        instance.get_physical_device_properties2(
            physical,
            &mut vk::PhysicalDeviceProperties2::default().push_next(&mut id),
        );
        if uuid.is_some_and(|u| id.device_uuid != u) {
            return Err("CUDA and Vulkan use different GPUs".into());
        }
        let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(opaque);
        let info = vk::BufferCreateInfo::default()
            .size(bytes)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut external);
        let buffer = device
            .create_buffer(&info, None)
            .map_err(|e| format!("vkCreateBuffer: {e}"))?;
        let req = device.get_buffer_memory_requirements(buffer);
        let types = instance.get_physical_device_memory_properties(physical);
        let Some(index) = (0..types.memory_type_count).find(|&i| {
            req.memory_type_bits & (1 << i) != 0
                && types.memory_types[i as usize]
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        }) else {
            device.destroy_buffer(buffer, None);
            return Err("no device-local memory for the buffer".into());
        };
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(opaque);
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(index)
            .push_next(&mut export)
            .push_next(&mut dedicated);
        let memory = match device.allocate_memory(&alloc, None) {
            Ok(memory) => memory,
            Err(e) => {
                device.destroy_buffer(buffer, None);
                return Err(format!("vkAllocateMemory: {e}"));
            }
        };
        if let Err(e) = device.bind_buffer_memory(buffer, memory, 0) {
            device.destroy_buffer(buffer, None);
            device.free_memory(memory, None);
            return Err(format!("vkBindBufferMemory: {e}"));
        }
        let fd = ash::khr::external_memory_fd::Device::new(instance, device).get_memory_fd(
            &vk::MemoryGetFdInfoKHR::default()
                .memory(memory)
                .handle_type(opaque),
        );
        drop(hal);
        let buffer = context
            .device
            .create_buffer_from_hal::<wgpu::hal::api::Vulkan>(
                wgpu::hal::vulkan::Buffer::from_raw_managed(buffer, memory, 0, req.size),
                &wgpu::BufferDescriptor {
                    label: Some("video frame"),
                    size: bytes,
                    usage: wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                },
            );
        let fd = fd.map_err(|e| format!("vkGetMemoryFdKHR: {e}"))?;
        Ok((buffer, fd, req.size))
    }
}
