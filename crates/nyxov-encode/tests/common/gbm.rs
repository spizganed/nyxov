//! Empty GPU buffers from GBM, as a compositor gives them.

use std::ffi::c_void;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use libloading::Library;

use super::{DmaBuf, DmaBufPlane};

pub const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

/// An XR24 GPU buffer: its fd, pitch and modifier.
pub fn gpu_buffer(w: u32, h: u32, modifiers: &[u64]) -> (OwnedFd, u32, u64) {
    gpu_buffer_of(XRGB8888, w, h, modifiers)
}

/// A GPU buffer of a DRM format.
pub fn gpu_buffer_of(fourcc: u32, w: u32, h: u32, modifiers: &[u64]) -> (OwnedFd, u32, u64) {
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
        let destroy_device: unsafe extern "C" fn(Ptr) = *lib.get(b"gbm_device_destroy\0").unwrap();
        let dev = create_device(node.as_raw_fd());
        assert!(!dev.is_null());
        let n = modifiers.len() as u32;
        let bo = create(dev, w, h, fourcc, modifiers.as_ptr(), n);
        assert!(!bo.is_null(), "GBM makes no {w}x{h} buffer");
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

/// The import buffer of `gpu_buffer`.
pub fn dmabuf(b: &(OwnedFd, u32, u64), width: u32, height: u32) -> DmaBuf<'_> {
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
        cursor: None,
    }
}
