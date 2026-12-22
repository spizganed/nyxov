//! EGL and GL through `dlopen`: the EGL device of a GPU, the DMA-BUF
//! modifier query, the DMA-BUF import as an EGLImage, and a GL blit of
//! that image into a texture that CUDA can map.
//!
//! All unsafe EGL and GL calls of the importers are in this module.

// The `load!(proc ..)` macro casts a proc address to the type of the field
// that receives it. The field has the type, so a turbofish adds nothing.
#![allow(clippy::missing_transmute_annotations)]

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::sync::OnceLock;

use libloading::Library;

use super::{DmaBuf, ImportError, err};

type EGLDisplay = *mut c_void;
type EGLDeviceEXT = *mut c_void;
type EGLContext = *mut c_void;
type EGLImage = *mut c_void;
type EGLint = i32;
type EGLBoolean = u32;
type EGLenum = u32;
type EGLAttrib = isize;

const EGL_NONE: EGLint = 0x3038;
const EGL_EXTENSIONS: EGLint = 0x3055;
const EGL_OPENGL_API: EGLenum = 0x30A2;
const EGL_PLATFORM_DEVICE_EXT: EGLenum = 0x313F;
const EGL_CUDA_DEVICE_NV: EGLint = 0x323A;
const EGL_DRM_RENDER_NODE_FILE_EXT: EGLint = 0x3377;
const EGL_LINUX_DMA_BUF_EXT: EGLenum = 0x3270;
const EGL_WIDTH: EGLAttrib = 0x3057;
const EGL_HEIGHT: EGLAttrib = 0x3056;
const EGL_LINUX_DRM_FOURCC_EXT: EGLAttrib = 0x3271;
const EGL_CONTEXT_PRIORITY_LEVEL_IMG: EGLint = 0x3100;
const EGL_CONTEXT_PRIORITY_LOW_IMG: EGLint = 0x3103;
const EGL_IMAGE_PRESERVED_KHR: EGLAttrib = 0x30D2;
/// FD, OFFSET, PITCH, MODIFIER_LO, MODIFIER_HI for planes 0 to 3.
const PLANE_ATTRIBS: [[EGLAttrib; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];

const GL_TEXTURE_2D: u32 = 0x0DE1;
const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
const GL_NEAREST: i32 = 0x2600;
const GL_TEXTURE_WRAP_S: u32 = 0x2802;
const GL_TEXTURE_WRAP_T: u32 = 0x2803;
const GL_CLAMP_TO_EDGE: i32 = 0x812F;
const GL_LINEAR: i32 = 0x2601;
const GL_RGBA8: i32 = 0x8058;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
const GL_FRAMEBUFFER: u32 = 0x8D40;
const GL_R8: i32 = 0x8229;
const GL_RED: u32 = 0x1903;
const GL_TEXTURE0: u32 = 0x84C0;
const GL_TRIANGLES: u32 = 0x0004;
const GL_VERTEX_SHADER: u32 = 0x8B31;
const GL_FRAGMENT_SHADER: u32 = 0x8B30;
const GL_COMPILE_STATUS: u32 = 0x8B81;
const GL_LINK_STATUS: u32 = 0x8B82;

/// Copies a function pointer out of `lib`, or out of `eglGetProcAddress`.
macro_rules! load {
    ($lib:expr, $name:literal) => {
        // SAFETY: the symbol has the C type of the field that receives it
        // (from the EGL headers). The library stays loaded in `Egl`.
        *unsafe { $lib.get(concat!($name, "\0").as_bytes()) }
            .map_err(|e| ImportError::new(format!("{}: {e}", $name)))?
    };
    (proc $gpa:expr, $name:literal) => {{
        // SAFETY: `eglGetProcAddress` takes a NUL-terminated name.
        let p = unsafe { $gpa(concat!($name, "\0").as_ptr().cast()) };
        if p.is_null() {
            return err(concat!("no ", $name));
        }
        // SAFETY: a non-null result is the function with the C type of the
        // field that receives it.
        unsafe { std::mem::transmute::<*mut c_void, _>(p) }
    }};
}

/// EGL functions.
struct Egl {
    _lib: Library,
    get_error: unsafe extern "C" fn() -> EGLint,
    initialize: unsafe extern "C" fn(EGLDisplay, *mut EGLint, *mut EGLint) -> EGLBoolean,
    query_string: unsafe extern "C" fn(EGLDisplay, EGLint) -> *const c_char,
    bind_api: unsafe extern "C" fn(EGLenum) -> EGLBoolean,
    create_context:
        unsafe extern "C" fn(EGLDisplay, *mut c_void, EGLContext, *const EGLint) -> EGLContext,
    destroy_context: unsafe extern "C" fn(EGLDisplay, EGLContext) -> EGLBoolean,
    query_context: unsafe extern "C" fn(EGLDisplay, EGLContext, EGLint, *mut EGLint) -> EGLBoolean,
    make_current:
        unsafe extern "C" fn(EGLDisplay, *mut c_void, *mut c_void, EGLContext) -> EGLBoolean,
    create_image: unsafe extern "C" fn(
        EGLDisplay,
        EGLContext,
        EGLenum,
        *mut c_void,
        *const EGLAttrib,
    ) -> EGLImage,
    destroy_image: unsafe extern "C" fn(EGLDisplay, EGLImage) -> EGLBoolean,
    get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    query_devices: unsafe extern "C" fn(EGLint, *mut EGLDeviceEXT, *mut EGLint) -> EGLBoolean,
    query_device_string: unsafe extern "C" fn(EGLDeviceEXT, EGLint) -> *const c_char,
    query_device_attrib: unsafe extern "C" fn(EGLDeviceEXT, EGLint, *mut EGLAttrib) -> EGLBoolean,
    get_platform_display: unsafe extern "C" fn(EGLenum, *mut c_void, *const EGLint) -> EGLDisplay,
    query_modifiers: unsafe extern "C" fn(
        EGLDisplay,
        EGLint,
        EGLint,
        *mut u64,
        *mut EGLBoolean,
        *mut EGLint,
    ) -> EGLBoolean,
}

/// The process-wide libEGL. It stays loaded: glvnd can unload the vendor
/// driver with libEGL, and the driver may keep per-thread state.
fn egl() -> Result<&'static Egl, ImportError> {
    static EGL: OnceLock<Result<Egl, String>> = OnceLock::new();
    EGL.get_or_init(|| Egl::load().map_err(|e| e.msg))
        .as_ref()
        .map_err(|e| ImportError::new(e.clone()))
}

impl Egl {
    fn load() -> Result<Self, ImportError> {
        // SAFETY: libEGL runs no unsafe init code that depends on us.
        let lib = unsafe { Library::new("libEGL.so.1") }
            .map_err(|e| ImportError::new(format!("libEGL.so.1: {e}")))?;
        let gpa: unsafe extern "C" fn(*const c_char) -> *mut c_void =
            load!(lib, "eglGetProcAddress");
        Ok(Self {
            get_error: load!(lib, "eglGetError"),
            initialize: load!(lib, "eglInitialize"),
            query_string: load!(lib, "eglQueryString"),
            bind_api: load!(lib, "eglBindAPI"),
            create_context: load!(lib, "eglCreateContext"),
            destroy_context: load!(lib, "eglDestroyContext"),
            query_context: load!(lib, "eglQueryContext"),
            make_current: load!(lib, "eglMakeCurrent"),
            create_image: load!(lib, "eglCreateImage"),
            destroy_image: load!(lib, "eglDestroyImage"),
            get_proc_address: gpa,
            query_devices: load!(proc gpa, "eglQueryDevicesEXT"),
            query_device_string: load!(proc gpa, "eglQueryDeviceStringEXT"),
            query_device_attrib: load!(proc gpa, "eglQueryDeviceAttribEXT"),
            get_platform_display: load!(proc gpa, "eglGetPlatformDisplayEXT"),
            query_modifiers: load!(proc gpa, "eglQueryDmaBufModifiersEXT"),
            _lib: lib,
        })
    }

    fn error(&self, what: &str) -> ImportError {
        // SAFETY: eglGetError has no preconditions.
        ImportError::new(format!("{what}: EGL error {:#x}", unsafe {
            (self.get_error)()
        }))
    }
}

/// Reads a C string that EGL owns. Null gives "".
fn egl_str(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: EGL returns NUL-terminated static strings.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Which EGL device to open.
pub(super) enum DeviceMatch<'a> {
    /// The first NVIDIA device (`EGL_NV_device_cuda`).
    Cuda,
    /// The device of this render node.
    RenderNode(&'a Path),
}

/// An initialized EGL display on one GPU device.
pub(super) struct Display {
    egl: &'static Egl,
    dpy: EGLDisplay,
    /// CUDA device ordinal of the display (NVIDIA only).
    pub(super) cuda_device: Option<i32>,
}

// SAFETY: an EGL display handle has no thread affinity. The owner uses it
// from one thread at a time.
unsafe impl Send for Display {}

impl Display {
    pub(super) fn open(which: DeviceMatch<'_>) -> Result<Self, ImportError> {
        let egl = egl()?;
        let mut devices = [std::ptr::null_mut(); 16];
        let mut n = 0;
        // SAFETY: the array has room for 16 devices; `n` is a valid out
        // pointer.
        if unsafe { (egl.query_devices)(16, devices.as_mut_ptr(), &mut n) } == 0 {
            return Err(egl.error("eglQueryDevicesEXT"));
        }
        let mut found = None;
        for &dev in &devices[..n.clamp(0, 16) as usize] {
            // SAFETY: `dev` comes from eglQueryDevicesEXT.
            let exts = egl_str(unsafe { (egl.query_device_string)(dev, EGL_EXTENSIONS) });
            let ok = match &which {
                DeviceMatch::Cuda => exts.contains("EGL_NV_device_cuda"),
                DeviceMatch::RenderNode(node) => {
                    exts.contains("EGL_EXT_device_drm_render_node")
                        && egl_str(unsafe {
                            // SAFETY: as above.
                            (egl.query_device_string)(dev, EGL_DRM_RENDER_NODE_FILE_EXT)
                        }) == node.to_string_lossy()
                }
            };
            if ok {
                found = Some(dev);
                break;
            }
        }
        let dev = found.ok_or_else(|| ImportError::new("no matching EGL device"))?;
        let cuda_device = match which {
            DeviceMatch::Cuda => {
                let mut v: EGLAttrib = 0;
                // SAFETY: `dev` is a valid device; `v` is a valid out pointer.
                (unsafe { (egl.query_device_attrib)(dev, EGL_CUDA_DEVICE_NV, &mut v) } != 0)
                    .then_some(v as i32)
            }
            DeviceMatch::RenderNode(_) => None,
        };
        // SAFETY: `dev` is a valid device for EGL_PLATFORM_DEVICE_EXT. The
        // attribute list is empty (null).
        let dpy =
            unsafe { (egl.get_platform_display)(EGL_PLATFORM_DEVICE_EXT, dev, std::ptr::null()) };
        if dpy.is_null() {
            return Err(egl.error("eglGetPlatformDisplayEXT"));
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: `dpy` is a valid display; the version pointers are valid.
        if unsafe { (egl.initialize)(dpy, &mut major, &mut minor) } == 0 {
            return Err(egl.error("eglInitialize"));
        }
        nyxov_core::debug::vram_step("egl-display");
        let d = Self {
            egl,
            dpy,
            cuda_device,
        };
        for need in [
            "EGL_EXT_image_dma_buf_import",
            "EGL_EXT_image_dma_buf_import_modifiers",
        ] {
            if !d.has_extension(need) {
                return err(format!("EGL display has no {need}"));
            }
        }
        Ok(d)
    }

    fn has_extension(&self, name: &str) -> bool {
        // SAFETY: `dpy` is initialized.
        let exts = egl_str(unsafe { (self.egl.query_string)(self.dpy, EGL_EXTENSIONS) });
        exts.split(' ').any(|e| e == name)
    }

    /// The modifiers for `fourcc` that import into a plain 2D texture
    /// (`external_only` is false), in driver order.
    pub(super) fn modifiers(&self, fourcc: u32) -> Vec<u64> {
        let q = self.egl.query_modifiers;
        let mut n = 0;
        // SAFETY: a null list with max 0 asks for the count only.
        let ok = unsafe {
            q(
                self.dpy,
                fourcc as EGLint,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut n,
            )
        };
        if ok == 0 || n <= 0 {
            return Vec::new();
        }
        let mut mods = vec![0u64; n as usize];
        let mut external = vec![0 as EGLBoolean; n as usize];
        // SAFETY: both arrays have room for `n` values.
        let ok = unsafe {
            q(
                self.dpy,
                fourcc as EGLint,
                n,
                mods.as_mut_ptr(),
                external.as_mut_ptr(),
                &mut n,
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        mods.truncate(n.max(0) as usize);
        mods.into_iter()
            .zip(external)
            .filter(|(_, ext)| *ext == 0)
            .map(|(m, _)| m)
            .collect()
    }
}

// No `eglTerminate` on drop: the same GPU gives the same display to every
// importer, so a terminate would pull it from under another one. The
// display stays initialized for the life of the process.

/// The attribute list for `eglCreateImage` of a DMA-BUF.
pub(super) fn image_attribs(buf: &DmaBuf<'_>) -> Vec<EGLAttrib> {
    use std::os::fd::AsRawFd;
    let mut a = vec![
        EGL_WIDTH,
        buf.width as EGLAttrib,
        EGL_HEIGHT,
        buf.height as EGLAttrib,
        EGL_LINUX_DRM_FOURCC_EXT,
        buf.fourcc as EGLAttrib,
        EGL_IMAGE_PRESERVED_KHR,
        1,
    ];
    for (p, keys) in buf.planes.iter().zip(PLANE_ATTRIBS) {
        a.extend_from_slice(&[
            keys[0],
            p.fd.as_raw_fd() as EGLAttrib,
            keys[1],
            p.offset as EGLAttrib,
            keys[2],
            p.pitch as EGLAttrib,
            keys[3],
            (buf.modifier & 0xffff_ffff) as EGLAttrib,
            keys[4],
            (buf.modifier >> 32) as EGLAttrib,
        ]);
    }
    a.push(EGL_NONE as EGLAttrib);
    a
}

/// GL functions.
struct GlFns {
    gen_textures: unsafe extern "C" fn(i32, *mut u32),
    delete_textures: unsafe extern "C" fn(i32, *const u32),
    bind_texture: unsafe extern "C" fn(u32, u32),
    tex_parameteri: unsafe extern "C" fn(u32, u32, i32),
    tex_image_2d: unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
    gen_framebuffers: unsafe extern "C" fn(i32, *mut u32),
    delete_framebuffers: unsafe extern "C" fn(i32, *const u32),
    bind_framebuffer: unsafe extern "C" fn(u32, u32),
    framebuffer_texture_2d: unsafe extern "C" fn(u32, u32, u32, u32, i32),
    check_framebuffer_status: unsafe extern "C" fn(u32) -> u32,
    blit_framebuffer: unsafe extern "C" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32),
    get_error: unsafe extern "C" fn() -> u32,
    finish: unsafe extern "C" fn(),
    image_target_texture: unsafe extern "C" fn(u32, *mut c_void),
}

/// Most DMA-BUF images that `Gl` keeps. A PipeWire stream cycles through
/// a small set of buffers (often 2 to 8).
const IMAGE_CACHE: usize = 8;
/// An image that no blit used in this many blits leaves the cache: its
/// buffer is likely gone (the stream negotiated new buffers).
const IMAGE_MAX_IDLE: u64 = 300;

/// The identity of a DMA-BUF frame: the device and inode of each plane
/// buffer, the plane layout and the format. The fds of a frame are
/// duplicates, so the fd numbers change from frame to frame, but the inode
/// of a buffer stays. An inode is not used again while a cached image
/// holds its buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ImageKey {
    /// (device, inode, offset, pitch) of each plane.
    planes: Vec<(u64, u64, u32, u32)>,
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
}

impl ImageKey {
    /// The key of `buf`, or `None` when `fstat` of a plane fd fails.
    pub(super) fn of(buf: &DmaBuf<'_>) -> Option<Self> {
        use std::os::fd::AsRawFd;
        let planes = buf
            .planes
            .iter()
            .map(|p| {
                // SAFETY: `st` is a valid out buffer; fstat of a live fd
                // writes it and touches no other memory.
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                (unsafe { libc::fstat(p.fd.as_raw_fd(), &mut st) } == 0)
                    .then_some((st.st_dev, st.st_ino, p.offset, p.pitch))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            planes,
            width: buf.width,
            height: buf.height,
            fourcc: buf.fourcc,
            modifier: buf.modifier,
        })
    }
}

/// A DMA-BUF imported as an EGLImage, with a texture and a read
/// framebuffer bound to it. The blit of a later frame in the same buffer
/// reuses it: the import (an `eglCreateImage` and its driver calls) runs
/// once per buffer, not once per frame.
struct Image {
    key: Option<ImageKey>,
    image: EGLImage,
    texture: u32,
    fbo: u32,
    /// The blit count at the last use.
    used: u64,
}

/// A surfaceless desktop GL context with a target texture for the blit.
pub(super) struct Gl {
    display: Display,
    ctx: EGLContext,
    fns: GlFns,
    /// The target texture and its draw framebuffer.
    target: u32,
    draw_fbo: u32,
    size: (u32, u32),
    /// Imported DMA-BUF buffers, at most `IMAGE_CACHE`.
    images: Vec<Image>,
    blits: u64,
    /// The RGB to NV12 pass (`NYXOV_NV12=1`), when it is on.
    nv12: Option<Nv12>,
}

// SAFETY: the context is only current while a `GlCurrent` guard lives on
// the calling thread and is released on drop. The owner uses it from one
// thread at a time.
unsafe impl Send for Gl {}

/// Holds the EGL context current on this thread and releases it on drop.
pub(super) struct GlCurrent<'a>(&'a mut Gl);

impl Drop for GlCurrent<'_> {
    fn drop(&mut self) {
        self.0.release_current();
    }
}

impl Gl {
    pub(super) fn new(display: Display) -> Result<Self, ImportError> {
        let egl = &display.egl;
        // `NYXOV_GL_PRIO=low`: the GPU scheduler prefers other programs.
        let low = std::env::var("NYXOV_GL_PRIO").is_ok_and(|v| v == "low");
        let attribs = if low && display.has_extension("EGL_IMG_context_priority") {
            vec![
                EGL_CONTEXT_PRIORITY_LEVEL_IMG,
                EGL_CONTEXT_PRIORITY_LOW_IMG,
                EGL_NONE,
            ]
        } else {
            vec![EGL_NONE]
        };
        // SAFETY: plain EGL calls on an initialized display. The context
        // has no config (EGL_KHR_no_config_context), and `attribs` ends in
        // EGL_NONE.
        let ctx = unsafe {
            if (egl.bind_api)(EGL_OPENGL_API) == 0 {
                return Err(egl.error("eglBindAPI"));
            }
            (egl.create_context)(
                display.dpy,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                attribs.as_ptr(),
            )
        };
        if ctx.is_null() {
            return Err(egl.error("eglCreateContext"));
        }
        if low && attribs.len() == 1 {
            log::warn!("NYXOV_GL_PRIO: the driver has no EGL_IMG_context_priority");
        } else if low {
            let mut got = 0;
            // SAFETY: `ctx` is a context of `dpy`; `got` is a valid out pointer.
            let ok = unsafe {
                (egl.query_context)(display.dpy, ctx, EGL_CONTEXT_PRIORITY_LEVEL_IMG, &mut got)
            };
            let name = match (ok, got) {
                (0, _) => "unknown",
                (_, 0x3101) => "high",
                (_, 0x3102) => "medium",
                (_, EGL_CONTEXT_PRIORITY_LOW_IMG) => "low",
                _ => "other",
            };
            log::info!("NYXOV_GL_PRIO: GL context priority {name} ({got:#x})");
        }
        let gpa = egl.get_proc_address;
        let load = || -> Result<GlFns, ImportError> {
            Ok(GlFns {
                gen_textures: load!(proc gpa, "glGenTextures"),
                delete_textures: load!(proc gpa, "glDeleteTextures"),
                bind_texture: load!(proc gpa, "glBindTexture"),
                tex_parameteri: load!(proc gpa, "glTexParameteri"),
                tex_image_2d: load!(proc gpa, "glTexImage2D"),
                gen_framebuffers: load!(proc gpa, "glGenFramebuffers"),
                delete_framebuffers: load!(proc gpa, "glDeleteFramebuffers"),
                bind_framebuffer: load!(proc gpa, "glBindFramebuffer"),
                framebuffer_texture_2d: load!(proc gpa, "glFramebufferTexture2D"),
                check_framebuffer_status: load!(proc gpa, "glCheckFramebufferStatus"),
                blit_framebuffer: load!(proc gpa, "glBlitFramebuffer"),
                get_error: load!(proc gpa, "glGetError"),
                finish: load!(proc gpa, "glFinish"),
                image_target_texture: load!(proc gpa, "glEGLImageTargetTexture2DOES"),
            })
        };
        let fns = match load() {
            Ok(f) => f,
            Err(e) => {
                // SAFETY: `ctx` is a context of `dpy` that is not current.
                unsafe { (egl.destroy_context)(display.dpy, ctx) };
                return Err(e);
            }
        };
        let mut gl = Self {
            display,
            ctx,
            fns,
            target: 0,
            draw_fbo: 0,
            size: (0, 0),
            images: Vec::new(),
            blits: 0,
            nv12: None,
        };
        {
            let cur = gl.current()?;
            // SAFETY: the context is current; each out pointer has room for 1 name.
            unsafe {
                (cur.0.fns.gen_textures)(1, &mut cur.0.target);
                (cur.0.fns.gen_framebuffers)(1, &mut cur.0.draw_fbo);
            }
        }
        Ok(gl)
    }

    pub(super) fn display(&self) -> &Display {
        &self.display
    }

    /// Binds the desktop GL API. The binding is per thread, and
    /// `eglMakeCurrent` acts on the context of the bound API.
    fn bind_api(&self) -> Result<(), ImportError> {
        let egl = &self.display.egl;
        // SAFETY: eglBindAPI has no pointer arguments.
        if unsafe { (egl.bind_api)(EGL_OPENGL_API) } == 0 {
            return Err(egl.error("eglBindAPI"));
        }
        Ok(())
    }

    /// The size of the target texture.
    pub(super) fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Makes the context current on this thread until the guard drops.
    pub(super) fn current(&mut self) -> Result<GlCurrent<'_>, ImportError> {
        self.make_current()?;
        Ok(GlCurrent(self))
    }

    fn make_current(&self) -> Result<(), ImportError> {
        self.bind_api()?;
        let egl = &self.display.egl;
        // SAFETY: surfaceless make current (EGL_KHR_surfaceless_context) of
        // a valid context.
        if unsafe {
            (egl.make_current)(
                self.display.dpy,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                self.ctx,
            )
        } == 0
        {
            return Err(egl.error("eglMakeCurrent"));
        }
        Ok(())
    }

    /// Makes no context current on this thread.
    fn release_current(&self) {
        let _ = self.bind_api();
        let egl = &self.display.egl;
        // SAFETY: releasing the current context needs no valid context.
        unsafe {
            (egl.make_current)(
                self.display.dpy,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
    }

    fn drain_gl_errors(&self) -> u32 {
        let mut first = 0;
        for _ in 0..64 {
            // SAFETY: the context is current.
            let e = unsafe { (self.fns.get_error)() };
            if e == 0 {
                break;
            }
            if first == 0 {
                first = e;
            }
        }
        first
    }

    fn gl_error(&self, what: &str) -> Result<(), ImportError> {
        match self.drain_gl_errors() {
            0 => Ok(()),
            e => err(format!("{what}: GL error {e:#x}")),
        }
    }

    /// Blits `buf` into the target texture, scaling to the target texture size
    /// when it differs from `buf`. Call `target` first. GL queues the blit; a
    /// CUDA map of the target waits for it. The context is current.
    fn blit_current(&mut self, buf: &DmaBuf<'_>) -> Result<(), ImportError> {
        let (dw, dh) = (self.size.0 as i32, self.size.1 as i32);
        self.with_image(buf, |gl, image| {
            let f = &gl.fns;
            let (sw, sh) = (buf.width as i32, buf.height as i32);
            let filter = if (sw, sh) == (dw, dh) {
                GL_NEAREST as u32
            } else {
                GL_LINEAR as u32
            };
            // SAFETY: the context is current; both framebuffers are complete
            // framebuffers of this context.
            unsafe {
                (f.bind_framebuffer)(GL_READ_FRAMEBUFFER, image.fbo);
                (f.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, gl.draw_fbo);
                (f.blit_framebuffer)(0, 0, sw, sh, 0, 0, dw, dh, GL_COLOR_BUFFER_BIT, filter);
                (f.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, 0);
                (f.bind_framebuffer)(GL_READ_FRAMEBUFFER, 0);
            }
            gl.gl_error("DMA-BUF blit")
        })
    }

    /// Runs `draw` with the image of `buf`. The first frame of a buffer
    /// imports the buffer (an EGLImage); later frames of the same buffer
    /// reuse the import. The context is current.
    fn with_image(
        &mut self,
        buf: &DmaBuf<'_>,
        draw: impl FnOnce(&Self, &Image) -> Result<(), ImportError>,
    ) -> Result<(), ImportError> {
        self.blits += 1;
        self.drop_idle_images();
        let key = ImageKey::of(buf);
        let index = match key
            .as_ref()
            .and_then(|k| self.images.iter().position(|i| i.key.as_ref() == Some(k)))
        {
            Some(i) => i,
            None => {
                let image = self.import(buf, key)?;
                if self.images.len() >= IMAGE_CACHE
                    && let Some(lru) = (0..self.images.len()).min_by_key(|&i| self.images[i].used)
                {
                    let old = self.images.swap_remove(lru);
                    self.destroy_image(old);
                }
                self.images.push(image);
                self.images.len() - 1
            }
        };
        self.images[index].used = self.blits;
        let r = draw(self, &self.images[index]);
        // An image with no key (fstat failed) cannot be found again.
        if self.images[index].key.is_none() {
            let image = self.images.swap_remove(index);
            self.destroy_image(image);
        }
        r
    }

    /// Imports `buf` as an EGLImage with a texture and a complete read
    /// framebuffer. The context is current.
    fn import(&mut self, buf: &DmaBuf<'_>, key: Option<ImageKey>) -> Result<Image, ImportError> {
        let egl = &self.display.egl;
        let attribs = image_attribs(buf);
        // SAFETY: `attribs` is an EGL_NONE-terminated list whose fds live
        // during the call. EGL_LINUX_DMA_BUF_EXT takes no context and no
        // client buffer.
        let image = unsafe {
            (egl.create_image)(
                self.display.dpy,
                std::ptr::null_mut(),
                EGL_LINUX_DMA_BUF_EXT,
                std::ptr::null_mut(),
                attribs.as_ptr(),
            )
        };
        if image.is_null() {
            let e = egl.error("eglCreateImage");
            return Err(ImportError::rejected(e.msg));
        }
        let mut out = Image {
            key,
            image,
            texture: 0,
            fbo: 0,
            used: self.blits,
        };
        let f = &self.fns;
        // SAFETY: the context is current and `image` is valid. The new
        // names belong to this context.
        let status = unsafe {
            (f.gen_textures)(1, &mut out.texture);
            (f.bind_texture)(GL_TEXTURE_2D, out.texture);
            (f.image_target_texture)(GL_TEXTURE_2D, image);
            // A scaled frame must not blend its edge with the opposite one.
            (f.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            (f.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            (f.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (f.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            (f.bind_texture)(GL_TEXTURE_2D, 0);
            (f.gen_framebuffers)(1, &mut out.fbo);
            (f.bind_framebuffer)(GL_READ_FRAMEBUFFER, out.fbo);
            (f.framebuffer_texture_2d)(
                GL_READ_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                out.texture,
                0,
            );
            let status = (f.check_framebuffer_status)(GL_READ_FRAMEBUFFER);
            (f.bind_framebuffer)(GL_READ_FRAMEBUFFER, 0);
            status
        };
        let gl_err = self.drain_gl_errors();
        if status != GL_FRAMEBUFFER_COMPLETE || gl_err != 0 {
            self.destroy_image(out);
            let msg = if status != GL_FRAMEBUFFER_COMPLETE {
                format!("DMA-BUF framebuffer status {status:#x}")
            } else {
                format!("DMA-BUF import GL error {gl_err:#x}")
            };
            return Err(ImportError::rejected(msg));
        }
        Ok(out)
    }

    /// Frees an image. The context is current.
    fn destroy_image(&self, image: Image) {
        let f = &self.fns;
        // SAFETY: the context is current; the names and the image belong
        // to it and no framebuffer binding refers to them.
        unsafe {
            (f.delete_framebuffers)(1, &image.fbo);
            (f.delete_textures)(1, &image.texture);
            (self.display.egl.destroy_image)(self.display.dpy, image.image);
        }
    }

    /// Replaces `*tex` with a new `width` x `height` texture of
    /// `internal` format and attaches it to `fbo` (color 0). The context
    /// is current.
    fn attach_new_texture(
        &self,
        tex: &mut u32,
        fbo: u32,
        internal: i32,
        format: u32,
        width: u32,
        height: u32,
    ) -> Result<(), ImportError> {
        let f = &self.fns;
        // SAFETY: the context is current. A new texture name drops the
        // old storage. No mipmaps: the texture is complete with NEAREST,
        // which CUDA needs to register it.
        unsafe {
            (f.delete_textures)(1, tex);
            (f.gen_textures)(1, tex);
            (f.bind_texture)(GL_TEXTURE_2D, *tex);
            (f.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (f.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            (f.tex_image_2d)(
                GL_TEXTURE_2D,
                0,
                internal,
                width as i32,
                height as i32,
                0,
                format,
                GL_UNSIGNED_BYTE,
                std::ptr::null(),
            );
            (f.bind_texture)(GL_TEXTURE_2D, 0);
            (f.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, fbo);
            (f.framebuffer_texture_2d)(
                GL_DRAW_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                *tex,
                0,
            );
            let status = (f.check_framebuffer_status)(GL_DRAW_FRAMEBUFFER);
            (f.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, 0);
            if status != GL_FRAMEBUFFER_COMPLETE {
                self.drain_gl_errors();
                return err(format!("target framebuffer status {status:#x}"));
            }
        }
        self.gl_error("target texture")
    }

    /// Frees the images that no blit used for `IMAGE_MAX_IDLE` blits. The
    /// context is current.
    fn drop_idle_images(&mut self) {
        let now = self.blits;
        while let Some(i) = self
            .images
            .iter()
            .position(|i| now - i.used > IMAGE_MAX_IDLE)
        {
            let image = self.images.swap_remove(i);
            self.destroy_image(image);
        }
    }
}

impl GlCurrent<'_> {
    /// Makes the target texture `width` x `height` (R8 with the NV12 pass,
    /// else RGBA8) if its size is different. Returns its GL name.
    pub(super) fn target(&mut self, width: u32, height: u32) -> Result<u32, ImportError> {
        let gl = &mut *self.0;
        if gl.size == (width, height) {
            return Ok(gl.target);
        }
        // Clear size before replacing the texture so a failed resize does not
        // leave a stale size pointing at an incomplete texture.
        gl.size = (0, 0);
        let (internal, format) = match gl.nv12 {
            Some(_) => (GL_R8, GL_RED),
            None => (GL_RGBA8, GL_RGBA),
        };
        let mut target = gl.target;
        let r = gl.attach_new_texture(&mut target, gl.draw_fbo, internal, format, width, height);
        gl.target = target;
        r?;
        gl.size = (width, height);
        Ok(gl.target)
    }

    /// Blits `buf` into the target texture.
    pub(super) fn blit(&mut self, buf: &DmaBuf<'_>) -> Result<(), ImportError> {
        self.0.blit_current(buf)
    }

    /// Waits until the GPU has done all GL work of the context.
    pub(super) fn finish(&mut self) {
        // SAFETY: the context is current; glFinish has no arguments.
        unsafe { (self.0.fns.finish)() };
    }
}

/// Shader GL functions. Only the NV12 pass loads them, so a driver
/// without them still runs the blit path.
struct ShaderFns {
    create_shader: unsafe extern "C" fn(u32) -> u32,
    shader_source: unsafe extern "C" fn(u32, i32, *const *const c_char, *const i32),
    compile_shader: unsafe extern "C" fn(u32),
    get_shaderiv: unsafe extern "C" fn(u32, u32, *mut i32),
    get_shader_info_log: unsafe extern "C" fn(u32, i32, *mut i32, *mut c_char),
    delete_shader: unsafe extern "C" fn(u32),
    create_program: unsafe extern "C" fn() -> u32,
    attach_shader: unsafe extern "C" fn(u32, u32),
    link_program: unsafe extern "C" fn(u32),
    get_programiv: unsafe extern "C" fn(u32, u32, *mut i32),
    delete_program: unsafe extern "C" fn(u32),
    use_program: unsafe extern "C" fn(u32),
    get_uniform_location: unsafe extern "C" fn(u32, *const c_char) -> i32,
    uniform1i: unsafe extern "C" fn(i32, i32),
    uniform2f: unsafe extern "C" fn(i32, f32, f32),
    gen_vertex_arrays: unsafe extern "C" fn(i32, *mut u32),
    bind_vertex_array: unsafe extern "C" fn(u32),
    delete_vertex_arrays: unsafe extern "C" fn(i32, *const u32),
    draw_arrays: unsafe extern "C" fn(u32, i32, i32),
    viewport: unsafe extern "C" fn(i32, i32, i32, i32),
    active_texture: unsafe extern "C" fn(u32),
}

/// A full-screen triangle with no vertex buffer.
const NV12_VS: &str = "#version 330
void main() {
    vec2 p = vec2(float((gl_VertexID & 1) << 2), float((gl_VertexID & 2) << 1)) - 1.0;
    gl_Position = vec4(p, 0.0, 1.0);
}
\0";

/// RGB to BT.709 limited range NV12 in one R8 target: `rows` rows of Y, then
/// `rows` / 2 rows of interleaved Cb Cr (one pair per 2x2 pixels: the
/// bilinear sample at the centre of the block averages them). `inv` is 1 /
/// the output size before the even rounding, so an odd size crops its last
/// row or column.
const NV12_FS: &str = "#version 330
uniform sampler2D src;
uniform vec2 inv;
uniform int rows;
layout(location = 0) out vec4 o;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    float v;
    if (p.y < rows) {
        vec3 c = texture(src, gl_FragCoord.xy * inv).rgb;
        v = dot(c, vec3(0.2126, 0.7152, 0.0722)) * (219.0 / 255.0) + 16.0 / 255.0;
    } else {
        vec3 c = texture(src, vec2((p.x | 1), (p.y - rows) * 2 + 1) * inv).rgb;
        vec3 k = (p.x & 1) == 0 ? vec3(-0.114572, -0.385428, 0.5)
                                : vec3(0.5, -0.454153, -0.045847);
        v = dot(c, k) * (224.0 / 255.0) + 128.0 / 255.0;
    }
    o = vec4(v, 0.0, 0.0, 1.0);
}
\0";

/// The RGB to NV12 pass. It draws into the target texture of `Gl`.
struct Nv12 {
    f: ShaderFns,
    program: u32,
    vao: u32,
    loc_inv: i32,
    loc_rows: i32,
}

/// The NV12 size for an output of `w` x `h`: even, at least 2 x 2.
pub(super) fn nv12_size(w: u32, h: u32) -> (u32, u32) {
    ((w & !1).max(2), (h & !1).max(2))
}

impl Gl {
    /// Turns on the RGB to NV12 pass: loads the shader functions and
    /// builds the program.
    pub(super) fn enable_nv12(&mut self) -> Result<(), ImportError> {
        let gpa = self.display.egl.get_proc_address;
        let load = || -> Result<ShaderFns, ImportError> {
            Ok(ShaderFns {
                create_shader: load!(proc gpa, "glCreateShader"),
                shader_source: load!(proc gpa, "glShaderSource"),
                compile_shader: load!(proc gpa, "glCompileShader"),
                get_shaderiv: load!(proc gpa, "glGetShaderiv"),
                get_shader_info_log: load!(proc gpa, "glGetShaderInfoLog"),
                delete_shader: load!(proc gpa, "glDeleteShader"),
                create_program: load!(proc gpa, "glCreateProgram"),
                attach_shader: load!(proc gpa, "glAttachShader"),
                link_program: load!(proc gpa, "glLinkProgram"),
                get_programiv: load!(proc gpa, "glGetProgramiv"),
                delete_program: load!(proc gpa, "glDeleteProgram"),
                use_program: load!(proc gpa, "glUseProgram"),
                get_uniform_location: load!(proc gpa, "glGetUniformLocation"),
                uniform1i: load!(proc gpa, "glUniform1i"),
                uniform2f: load!(proc gpa, "glUniform2f"),
                gen_vertex_arrays: load!(proc gpa, "glGenVertexArrays"),
                bind_vertex_array: load!(proc gpa, "glBindVertexArray"),
                delete_vertex_arrays: load!(proc gpa, "glDeleteVertexArrays"),
                draw_arrays: load!(proc gpa, "glDrawArrays"),
                viewport: load!(proc gpa, "glViewport"),
                active_texture: load!(proc gpa, "glActiveTexture"),
            })
        };
        let f = load()?;
        let cur = self.current()?;
        let gl = &mut *cur.0;
        let compile = |kind: u32, src: &str| -> Result<u32, ImportError> {
            let p = src.as_ptr().cast::<c_char>();
            let mut ok = 0;
            // SAFETY: the context is current; `src` ends in NUL, so a null
            // length list reads it as a C string.
            unsafe {
                let sh = (f.create_shader)(kind);
                (f.shader_source)(sh, 1, &p, std::ptr::null());
                (f.compile_shader)(sh);
                (f.get_shaderiv)(sh, GL_COMPILE_STATUS, &mut ok);
                if ok == 0 {
                    let mut log = [0 as c_char; 512];
                    (f.get_shader_info_log)(sh, 512, std::ptr::null_mut(), log.as_mut_ptr());
                    (f.delete_shader)(sh);
                    let msg = CStr::from_ptr(log.as_ptr()).to_string_lossy();
                    return err(format!("NV12 shader: {msg}"));
                }
                Ok(sh)
            }
        };
        let vs = compile(GL_VERTEX_SHADER, NV12_VS)?;
        let fs = match compile(GL_FRAGMENT_SHADER, NV12_FS) {
            Ok(s) => s,
            Err(e) => {
                // SAFETY: the context is current; `vs` is its shader.
                unsafe { (f.delete_shader)(vs) };
                return Err(e);
            }
        };
        let mut n = Nv12 {
            program: 0,
            vao: 0,
            loc_inv: -1,
            loc_rows: -1,
            f,
        };
        let f = &n.f;
        let mut ok = 0;
        // SAFETY: the context is current; the names belong to it. A
        // shader that is attached stays alive until its program goes.
        unsafe {
            n.program = (f.create_program)();
            (f.attach_shader)(n.program, vs);
            (f.attach_shader)(n.program, fs);
            (f.link_program)(n.program);
            (f.delete_shader)(vs);
            (f.delete_shader)(fs);
            (f.get_programiv)(n.program, GL_LINK_STATUS, &mut ok);
            n.loc_inv = (f.get_uniform_location)(n.program, c"inv".as_ptr());
            n.loc_rows = (f.get_uniform_location)(n.program, c"rows".as_ptr());
            let src = (f.get_uniform_location)(n.program, c"src".as_ptr());
            (f.use_program)(n.program);
            (f.uniform1i)(src, 0);
            (f.use_program)(0);
            (f.gen_vertex_arrays)(1, &mut n.vao);
        }
        let r = if ok == 0 {
            err("NV12 program does not link")
        } else {
            gl.gl_error("NV12 program")
        };
        match r {
            Ok(()) => {
                gl.nv12 = Some(n);
                Ok(())
            }
            Err(e) => {
                gl.free_nv12(n);
                Err(e)
            }
        }
    }

    /// Turns the NV12 pass off and frees it. The next `target` makes a new
    /// RGBA8 texture.
    pub(super) fn disable_nv12(&mut self) {
        self.size = (0, 0);
        if let Ok(cur) = self.current()
            && let Some(n) = cur.0.nv12.take()
        {
            cur.0.free_nv12(n);
        }
    }

    /// Frees the NV12 pass. The context is current.
    fn free_nv12(&self, n: Nv12) {
        // SAFETY: the context is current; the names belong to it, and
        // name 0 is ignored.
        unsafe {
            (n.f.delete_vertex_arrays)(1, &n.vao);
            (n.f.delete_program)(n.program);
        }
    }
}

impl GlCurrent<'_> {
    /// Converts `buf` into the target texture as NV12, scaled to an output of
    /// `w` x `h` and cropped to the even size. Call `target` first.
    pub(super) fn convert_nv12(
        &mut self,
        buf: &DmaBuf<'_>,
        w: u32,
        h: u32,
    ) -> Result<(), ImportError> {
        self.0.with_image(buf, |gl, image| {
            let fns = &gl.fns;
            let n = gl
                .nv12
                .as_ref()
                .ok_or_else(|| ImportError::new("NV12 pass is off"))?;
            let f = &n.f;
            // SAFETY: the context is current; the program, the vertex
            // array, the framebuffers and the image texture belong to it.
            unsafe {
                (f.use_program)(n.program);
                (f.bind_vertex_array)(n.vao);
                (f.active_texture)(GL_TEXTURE0);
                (fns.bind_texture)(GL_TEXTURE_2D, image.texture);
                (fns.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                (fns.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                (f.uniform2f)(n.loc_inv, 1.0 / w as f32, 1.0 / h as f32);
                (f.uniform1i)(n.loc_rows, nv12_size(w, h).1 as i32);
                (fns.bind_framebuffer)(GL_FRAMEBUFFER, gl.draw_fbo);
                (f.viewport)(0, 0, gl.size.0 as i32, gl.size.1 as i32);
                (f.draw_arrays)(GL_TRIANGLES, 0, 3);
                (fns.bind_framebuffer)(GL_FRAMEBUFFER, 0);
                (fns.bind_texture)(GL_TEXTURE_2D, 0);
                (f.bind_vertex_array)(0);
                (f.use_program)(0);
            }
            gl.gl_error("NV12 pass")
        })
    }
}

#[cfg(test)]
impl Gl {
    /// Writes `rgba` pixels into `buf`, and waits until the GPU is done.
    pub(super) fn fill(&mut self, buf: &DmaBuf<'_>, rgba: &[u8]) -> Result<(), ImportError> {
        let (w, h) = (buf.width as i32, buf.height as i32);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let cur = self.current()?;
        let gl = &mut *cur.0;
        let (mut tex, mut fbo) = (0, 0);
        // SAFETY: the context is current; `fbo` has room for one name.
        unsafe { (gl.fns.gen_framebuffers)(1, &mut fbo) };
        gl.attach_new_texture(&mut tex, fbo, GL_RGBA8, GL_RGBA, buf.width, buf.height)?;
        gl.with_image(buf, |gl, image| {
            let f = &gl.fns;
            // SAFETY: the context is current, `rgba` has all the pixels of
            // the texture, and both framebuffers are complete.
            unsafe {
                (f.bind_texture)(GL_TEXTURE_2D, tex);
                (f.tex_image_2d)(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA8,
                    w,
                    h,
                    0,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    rgba.as_ptr().cast(),
                );
                (f.bind_texture)(GL_TEXTURE_2D, 0);
                (f.bind_framebuffer)(GL_READ_FRAMEBUFFER, fbo);
                (f.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, image.fbo);
                let near = GL_NEAREST as u32;
                (f.blit_framebuffer)(0, 0, w, h, 0, 0, w, h, GL_COLOR_BUFFER_BIT, near);
                (f.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, 0);
                (f.bind_framebuffer)(GL_READ_FRAMEBUFFER, 0);
                (f.finish)();
                (f.delete_framebuffers)(1, &fbo);
                (f.delete_textures)(1, &tex);
            }
            gl.gl_error("fill")
        })
    }
}

impl Drop for Gl {
    fn drop(&mut self) {
        if let Ok(cur) = self.current() {
            for image in std::mem::take(&mut cur.0.images) {
                cur.0.destroy_image(image);
            }
            if let Some(n) = cur.0.nv12.take() {
                cur.0.free_nv12(n);
            }
            // SAFETY: the context is current; the names belong to it.
            unsafe {
                (cur.0.fns.delete_framebuffers)(1, &cur.0.draw_fbo);
                (cur.0.fns.delete_textures)(1, &cur.0.target);
            }
        }
        let egl = &self.display.egl;
        // SAFETY: the context is a context of `dpy` and not current.
        unsafe { (egl.destroy_context)(self.display.dpy, self.ctx) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::DmaBufPlane;
    use std::os::fd::{AsFd, AsRawFd};

    /// Prints the priority that the driver gives a low priority context.
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn driver_context_priority() {
        let d = Display::open(DeviceMatch::Cuda).unwrap();
        println!("listed: {}", d.has_extension("EGL_IMG_context_priority"));
        for want in [0x3101, 0x3102, EGL_CONTEXT_PRIORITY_LOW_IMG] {
            let mut got = 0;
            // SAFETY: `d` is an initialized display, the attributes end in
            // EGL_NONE, and the context is destroyed once.
            unsafe {
                assert_ne!((d.egl.bind_api)(EGL_OPENGL_API), 0);
                let null = std::ptr::null_mut();
                let attribs = [EGL_CONTEXT_PRIORITY_LEVEL_IMG, want, EGL_NONE];
                let ctx = (d.egl.create_context)(d.dpy, null, null, attribs.as_ptr());
                assert!(!ctx.is_null());
                let ok =
                    (d.egl.query_context)(d.dpy, ctx, EGL_CONTEXT_PRIORITY_LEVEL_IMG, &mut got);
                println!("asked {want:#x}, got {got:#x} (ok {ok})");
                (d.egl.destroy_context)(d.dpy, ctx);
            }
        }
    }

    #[test]
    fn image_attribs_per_plane() {
        let file = std::fs::File::open("/dev/null").unwrap();
        let fd = file.as_fd();
        let plane = |offset| DmaBufPlane {
            fd,
            offset,
            pitch: 7680,
        };
        let buf = DmaBuf {
            width: 1920,
            height: 1080,
            fourcc: 0x3432_5258,
            modifier: 0x0300_0000_0060_6014,
            planes: vec![plane(0), plane(64)],
        };
        let a = image_attribs(&buf);
        assert_eq!(*a.last().unwrap(), EGL_NONE as EGLAttrib);
        let find = |k| a[a.iter().position(|&x| x == k).unwrap() + 1];
        assert_eq!(find(EGL_WIDTH), 1920);
        assert_eq!(find(PLANE_ATTRIBS[0][0]), fd.as_raw_fd() as EGLAttrib);
        assert_eq!(find(PLANE_ATTRIBS[1][1]), 64);
        assert_eq!(find(PLANE_ATTRIBS[1][2]), 7680);
        assert_eq!(find(PLANE_ATTRIBS[0][3]), 0x0060_6014);
        assert_eq!(find(PLANE_ATTRIBS[0][4]), 0x0300_0000);
        assert!(!a.contains(&PLANE_ATTRIBS[2][0]));
    }
}
