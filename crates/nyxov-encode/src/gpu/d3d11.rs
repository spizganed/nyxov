//! Windows: D3D11 textures from the DXGI capture go to NVENC with no CPU
//! copy. Each texture is copied on the GPU into a frame of an FFmpeg D3D11
//! frames context on the device of the capture. NVENC reads those frames
//! and converts BGRA to YUV itself.

use std::ffi::c_void;

use ffmpeg_next::ffi;
use nyxov_core::Vendor;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::Interface;

use super::{BufRef, GpuFrame, ImportError, av_check, err, hw_frame};
use crate::backend::Backend;

/// `AVD3D11VADeviceContext` of `libavutil/hwcontext_d3d11va.h`.
#[repr(C)]
struct DeviceHwctx {
    device: *mut c_void,
    device_context: *mut c_void,
    video_device: *mut c_void,
    video_context: *mut c_void,
    lock: Option<unsafe extern "C" fn(*mut c_void)>,
    unlock: Option<unsafe extern "C" fn(*mut c_void)>,
    lock_ctx: *mut c_void,
}

/// The start of `AVD3D11VAFramesContext`.
#[repr(C)]
struct FramesHwctx {
    texture: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
}

/// A frames context on the device of one capture.
struct Frames {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// The FFmpeg device context. Its lock guards the immediate context.
    hwctx: *mut DeviceHwctx,
    frames: BufRef,
    size: (u32, u32),
}

impl Frames {
    fn open(device: ID3D11Device, (w, h): (u32, u32)) -> Result<Self, ImportError> {
        // SAFETY: the device context gets a reference to `device` that
        // FFmpeg releases with the context. `frames` keeps the device
        // context alive, so `hwctx` stays valid as long as `frames`.
        unsafe {
            let dev = BufRef::from_raw(ffi::av_hwdevice_ctx_alloc(
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
            ))
            .ok_or_else(|| ImportError::new("av_hwdevice_ctx_alloc failed"))?;
            let hwctx = (*(*dev.as_ptr()).data.cast::<ffi::AVHWDeviceContext>())
                .hwctx
                .cast::<DeviceHwctx>();
            (*hwctx).device = device.clone().into_raw();
            av_check(
                ffi::av_hwdevice_ctx_init(dev.as_ptr()),
                "av_hwdevice_ctx_init d3d11va",
            )?;
            let context = ID3D11DeviceContext::from_raw_borrowed(&(*hwctx).device_context)
                .cloned()
                .ok_or_else(|| ImportError::new("D3D11 device without a context"))?;

            let frames = BufRef::from_raw(ffi::av_hwframe_ctx_alloc(dev.as_ptr()))
                .ok_or_else(|| ImportError::new("av_hwframe_ctx_alloc failed"))?;
            let fc = (*frames.as_ptr()).data.cast::<ffi::AVHWFramesContext>();
            (*fc).format = ffi::AVPixelFormat::AV_PIX_FMT_D3D11;
            (*fc).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_BGRA;
            (*fc).width = w as i32;
            (*fc).height = h as i32;
            // Render target textures come one by one from a growing pool,
            // as FFmpeg's `ddagrab` makes them for NVENC.
            (*(*fc).hwctx.cast::<FramesHwctx>()).bind_flags =
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
            av_check(
                ffi::av_hwframe_ctx_init(frames.as_ptr()),
                "av_hwframe_ctx_init d3d11",
            )?;
            Ok(Self {
                device,
                context,
                hwctx,
                frames,
                size: (w, h),
            })
        }
    }
}

// SAFETY: `hwctx` points into the device context that `frames` keeps
// alive. The importer uses it from one thread at a time.
unsafe impl Send for Frames {}

/// Whether the DXGI adapter `(vendor, device)` is the PCI GPU `render`.
fn same_gpu(render: (u16, u16), vendor: u32, device: u32) -> bool {
    (u32::from(render.0), u32::from(render.1)) == (vendor, device)
}

/// Whether `device` runs on the GPU that encodes. True without a render GPU
/// (see [`super::set_render_gpu`]) or when the adapter cannot be read.
fn on_render_gpu(device: &ID3D11Device) -> bool {
    let Some(render) = super::render_gpu() else {
        return true;
    };
    // SAFETY: plain queries on a live device.
    let desc = unsafe {
        device
            .cast::<IDXGIDevice>()
            .and_then(|d| d.GetAdapter())
            .and_then(|a| a.GetDesc())
    };
    let Ok(desc) = desc else {
        return true;
    };
    let same = same_gpu(render, desc.VendorId, desc.DeviceId);
    if !same {
        log::info!(
            "capture texture is on GPU {:04x}:{:04x}, encoder on {:04x}:{:04x}; using CPU frames",
            desc.VendorId,
            desc.DeviceId,
            render.0,
            render.1
        );
    }
    same
}

/// Copies D3D11 capture textures into BGRA encoder frames on the GPU.
pub struct Importer {
    frames: Option<Frames>,
    /// The last device checked by [`on_render_gpu`] and its answer.
    adapter: Option<(ID3D11Device, bool)>,
    max_resolution: Option<(u32, u32)>,
    backend: Backend,
}

impl Importer {
    /// NVENC and AMF take the BGRA frames and convert them on the GPU
    /// (AMF on VCN, "EFC"). QSV needs NV12.
    pub fn open(vendor: Vendor) -> Result<Self, ImportError> {
        crate::init().map_err(|e| ImportError::new(e.to_string()))?;
        let backend = match vendor {
            Vendor::Nvidia => Backend::Nvenc,
            Vendor::Amd => Backend::Amf,
            _ => return err(format!("D3D11 frames need NVENC or AMF ({vendor:?} GPU)")),
        };
        Ok(Self {
            frames: None,
            adapter: None,
            max_resolution: None,
            backend,
        })
    }

    /// A texture above this size is rejected: only the CPU path scales.
    pub fn set_max_resolution(&mut self, max: Option<(u32, u32)>) {
        self.max_resolution = max;
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// A new frame with a copy of `texture` (BGRA8) and the time `pts_ns`.
    /// The copy is queued on the device of the texture when this returns,
    /// so the capture may write the texture again.
    pub fn import_d3d11(
        &mut self,
        texture: &ID3D11Texture2D,
        pts_ns: i64,
    ) -> Result<GpuFrame, ImportError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: plain queries on a live texture.
        let device = unsafe {
            texture.GetDesc(&mut desc);
            texture.GetDevice()
        }
        .map_err(|e| ImportError::new(format!("GetDevice: {e}")))?;
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(ImportError::rejected(format!(
                "texture format {} is not BGRA8",
                desc.Format.0
            )));
        }
        let size = (desc.Width, desc.Height);
        if let Some((mw, mh)) = self.max_resolution
            && nyxov_core::cap_resolution(size.0, size.1, mw, mh) != size
        {
            return Err(ImportError::rejected(format!(
                "{}x{} is above the resolution cap {mw}x{mh}",
                size.0, size.1
            )));
        }
        if self.adapter.as_ref().is_none_or(|(d, _)| *d != device) {
            let same = on_render_gpu(&device);
            self.adapter = Some((device.clone(), same));
        }
        if self.adapter.as_ref().is_some_and(|(_, same)| !same) {
            return Err(ImportError::rejected(
                "capture texture is on another GPU than the encoder",
            ));
        }
        if self
            .frames
            .as_ref()
            .is_none_or(|f| f.device != device || f.size != size)
        {
            self.frames = None;
            self.frames = Some(Frames::open(device, size)?);
        }
        let f = self.frames.as_ref().expect("opened above");
        let mut frame = hw_frame(&f.frames)?;
        // SAFETY: a D3D11 frame holds its texture in `data[0]` and the
        // array slice in `data[1]`. Both textures are BGRA8 of `size` on
        // `f.device`. The FFmpeg lock guards the immediate context.
        unsafe {
            let raw = frame.as_mut_ptr();
            let dst_raw = (*raw).data[0].cast::<c_void>();
            let dst = ID3D11Texture2D::from_raw_borrowed(&dst_raw)
                .ok_or_else(|| ImportError::new("D3D11 frame without a texture"))?;
            let slice = (*raw).data[1] as usize as u32;
            let hw = &*f.hwctx;
            if let Some(lock) = hw.lock {
                lock(hw.lock_ctx);
            }
            f.context
                .CopySubresourceRegion(dst, slice, 0, 0, 0, texture, 0, None);
            if let Some(unlock) = hw.unlock {
                unlock(hw.lock_ctx);
            }
        }
        Ok(GpuFrame {
            frame,
            backend: self.backend,
            pts_ns,
        })
    }
}

impl std::fmt::Debug for Importer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Importer(D3D11 -> {:?})", self.backend)
    }
}

#[cfg(test)]
mod tests {
    use super::same_gpu;

    #[test]
    fn same_gpu_compares_vendor_and_device() {
        assert!(same_gpu((0x10de, 0x1f08), 0x10de, 0x1f08));
        assert!(!same_gpu((0x10de, 0x1f08), 0x8086, 0x3e9b));
        assert!(!same_gpu((0x10de, 0x1f08), 0x10de, 0x2504));
    }
}
