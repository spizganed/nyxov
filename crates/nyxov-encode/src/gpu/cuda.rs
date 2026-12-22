//! NVIDIA importer: DMA-BUF -> EGLImage -> GL texture -> CUDA frame.
//!
//! The CUDA context is the one of the FFmpeg CUDA device, so NVENC uses the
//! frames with no copy. The copy runs on the stream of the device, so NVENC
//! (which uses that stream for its input) orders after it. `libcuda.so.1`
//! loads at run time.
//!
//! All unsafe CUDA calls of the importer are in this module.

use std::ffi::c_void;

use ffmpeg_next::ffi;
use ffmpeg_next::frame;
use libloading::Library;

use super::egl::{DeviceMatch, Display, Gl, nv12_size};
use super::{BufRef, DmaBuf, ImportError, err, hw_device, hw_frame, hw_frames};

type CUresult = i32;
type CUcontext = *mut c_void;
type CUgraphicsResource = *mut c_void;
type CUarray = *mut c_void;
type CUstream = *mut c_void;

const GL_TEXTURE_2D: u32 = 0x0DE1;
const CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY: u32 = 1;
const CU_MEMORYTYPE_DEVICE: u32 = 2;
const CU_MEMORYTYPE_ARRAY: u32 = 3;
const CU_STREAM_NON_BLOCKING: u32 = 1;
const CU_LIMIT_STACK_SIZE: u32 = 0;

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

/// The NVIDIA importer.
pub struct CudaImporter {
    cuda: Cuda,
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
        let cuda = Cuda::load()?;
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
        Ok(Self {
            cuda,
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
        self.gl.display().modifiers(fourcc)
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

    pub(super) fn import(
        &mut self,
        buf: &DmaBuf<'_>,
        out_w: u32,
        out_h: u32,
    ) -> Result<frame::Video, ImportError> {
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
        if self.nv12 {
            gl.convert_nv12(buf, out_w, out_h)?;
        } else {
            gl.blit(buf)?;
        }
        with_cuda_ctx(&self.cuda, self.cuda_ctx, || {
            // SAFETY: the resource is registered with the current context.
            // Work on `stream` after the map waits for the GL work. The array
            // is valid until unmap. `out` is a CUDA frame with `rows` rows of
            // `row_bytes` from `data[0]`, at pitch `linesize[0]`.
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
                    r = (self.cuda.stream_synchronize)(self.stream);
                }
                check(r, "CUDA copy")
            }
        })?;
        drop(gl);
        Ok(out)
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

    /// An empty GPU buffer from GBM: its fd, pitch and modifier.
    fn gpu_buffer(fourcc: u32, w: u32, h: u32, modifiers: &[u64]) -> (OwnedFd, u32, u64) {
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
            let bo = create(dev, w, h, fourcc, modifiers.as_ptr(), n);
            assert!(!bo.is_null(), "no {w}x{h} buffer");
            let out = (
                OwnedFd::from_raw_fd(get_fd(bo)),
                get_stride(bo),
                get_modifier(bo),
            );
            destroy(bo);
            destroy_device(dev);
            out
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
            let (fd, pitch, modifier) = gpu_buffer(XRGB8888, w, h, &modifiers);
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
                cursor: None,
            };
            let f = imp.import(&buf, i * 16_666_667).unwrap();
            assert_eq!((f.width(), f.height()), (1920, 1080), "{w}x{h}");
            let enc = enc.get_or_insert_with(|| crate::Encoder::open_gpu(&c, &f, 60).unwrap());
            packets += enc.encode_gpu(f).unwrap().len();
        }
        packets += enc.unwrap().finish().unwrap().len();
        assert_eq!(packets, 120);

        imp.follow_size();
        let (fd, pitch, modifier) = gpu_buffer(XRGB8888, 1280, 960, &modifiers);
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
            cursor: None,
        };
        let f = imp.import(&buf, 0).unwrap();
        assert_eq!((f.width(), f.height()), (1280, 960));
    }

    /// A white pointer on a black picture: white in its rectangle, black
    /// around it, no color in both.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn the_pointer_is_drawn_in_its_rectangle_only() {
        let mut imp = CudaImporter::open().unwrap();
        let (fd, pitch, modifier) = gpu_buffer(XRGB8888, 1920, 1080, &imp.modifiers(XRGB8888));
        let pixels = [255u8; 64 * 64 * 4];
        let buf = DmaBuf {
            width: 1920,
            height: 1080,
            fourcc: XRGB8888,
            modifier,
            planes: vec![DmaBufPlane {
                fd: fd.as_fd(),
                offset: 0,
                pitch,
            }],
            cursor: Some(crate::gpu::DmaBufCursor {
                serial: 1,
                width: 64,
                height: 64,
                pixels: &pixels,
                rect: [0.5, 0.5, 64.0 / 1920.0, 64.0 / 1080.0],
            }),
        };
        let gpu = imp.import(&buf, 1920, 1080).unwrap();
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
    }

    /// A black source must give black in every pixel of both planes, for
    /// odd and downscaled sizes too.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn nv12_covers_odd_and_scaled_sizes_and_rgb_still_works() {
        let mut imp = CudaImporter::open().unwrap();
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
            let (fd, pitch, modifier) = gpu_buffer(fourcc, src.0, src.1, &modifiers);
            let buf = DmaBuf {
                width: src.0,
                height: src.1,
                fourcc,
                modifier,
                planes: vec![DmaBufPlane {
                    fd: fd.as_fd(),
                    offset: 0,
                    pitch,
                }],
                cursor: None,
            };
            imp.nv12 = true;
            imp.gl.enable_nv12().unwrap();
            let gpu = imp.import(&buf, out.0, out.1).unwrap();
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
            let rgb = imp.import(&buf, out.0, out.1).unwrap();
            assert_eq!((rgb.width(), rgb.height()), out);
        }
    }
}
