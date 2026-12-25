//! Windows: D3D11 textures from the capture go to the encoder with no CPU
//! copy. NVENC reads the capture texture itself and converts BGRA to YUV.
//! The texture goes back to the capture when NVENC is done with it. For AMF
//! each texture is copied on the GPU into a frame of an FFmpeg D3D11 frames
//! context on the device of the capture.
//!
//! The first texture sets the size of the frames. A texture of another size
//! (a game changes the display mode) goes through the D3D11 video processor,
//! which scales it to that size, so the open encoder goes on. Not tested on
//! hardware.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;

use ffmpeg_next::{ffi, frame};
use nyxov_core::Vendor;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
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
    /// Only while the capture textures have another size.
    scaler: Option<Scaler>,
}

/// Capture textures that the encoder may read without a copy. NVENC keeps
/// each one registered until the encoder closes (FFmpeg has room for 64).
/// The capture reuses 16, so only a capture that goes wrong gets here.
const MAX_DIRECT: usize = 32;

/// Drops the texture list of [`Frames::keep`].
unsafe extern "C" fn free_kept(ctx: *mut ffi::AVHWFramesContext) {
    // SAFETY: `Frames::open` made the list, and FFmpeg calls this once.
    drop(unsafe { Box::from_raw((*ctx).user_opaque.cast::<Vec<ID3D11Texture2D>>()) });
}

/// Gives a capture texture back when the last frame with it is gone.
unsafe extern "C" fn release_hold(opaque: *mut c_void, _data: *mut u8) {
    // SAFETY: `Frames::wrap` made the box, and FFmpeg calls this once.
    drop(unsafe { Box::from_raw(opaque.cast::<Box<dyn Send>>()) });
}

/// Input views that a [`Scaler`] keeps. The capture has 6 textures.
const MAX_INPUT_VIEWS: usize = 8;

/// Scales BGRA textures of one size on the D3D11 video processor.
struct Scaler {
    input: (u32, u32),
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// Views by texture address. A view holds a reference to its texture,
    /// so a new texture never has the address of a kept one.
    in_views: HashMap<*mut c_void, ID3D11VideoProcessorInputView>,
    out_views: HashMap<*mut c_void, ID3D11VideoProcessorOutputView>,
}

impl Scaler {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        input: (u32, u32),
        output: (u32, u32),
    ) -> windows::core::Result<Self> {
        let device: ID3D11VideoDevice = device.cast()?;
        let context: ID3D11VideoContext = context.cast()?;
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputWidth: output.0,
            OutputHeight: output.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            ..Default::default()
        };
        let rect = |(w, h): (u32, u32)| RECT {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        // Full-range RGB in and out: the pixels change only by the scaling.
        let rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
            _bitfield: (D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255.0 as u32) << 4,
        };
        // SAFETY: plain calls on a live device and context.
        unsafe {
            let enumerator = device.CreateVideoProcessorEnumerator(&content)?;
            let processor = device.CreateVideoProcessor(&enumerator, 0)?;
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&rect(input)));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&rect(output)));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&rect(output)));
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb);
            context.VideoProcessorSetOutputColorSpace(&processor, &rgb);
            // No driver "enhancements" (sharpening, super resolution).
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            Ok(Self {
                input,
                device,
                context,
                enumerator,
                processor,
                in_views: HashMap::new(),
                out_views: HashMap::new(),
            })
        }
    }

    /// Queues the scaling of `src` into `dst`, a texture that is no array.
    fn scale(&mut self, src: &ID3D11Texture2D, dst: &ID3D11Texture2D) -> windows::core::Result<()> {
        if !self.in_views.contains_key(&src.as_raw()) {
            // The capture makes new textures after it lost the desktop.
            if self.in_views.len() >= MAX_INPUT_VIEWS {
                self.in_views.clear();
            }
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            // SAFETY: `src` is a live render target texture of the device.
            unsafe {
                self.device.CreateVideoProcessorInputView(
                    src,
                    &self.enumerator,
                    &desc,
                    Some(&mut view),
                )?;
            }
            self.in_views.extend(view.map(|v| (src.as_raw(), v)));
        }
        if !self.out_views.contains_key(&dst.as_raw()) {
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            // SAFETY: `dst` is a live render target texture of the device.
            unsafe {
                self.device.CreateVideoProcessorOutputView(
                    dst,
                    &self.enumerator,
                    &desc,
                    Some(&mut view),
                )?;
            }
            // Each view keeps its texture alive. NVENC uses far fewer.
            if self.out_views.len() >= 64 {
                self.out_views.clear();
            }
            self.out_views.extend(view.map(|v| (dst.as_raw(), v)));
        }
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(self.in_views.get(&src.as_raw()).cloned()),
            ..Default::default()
        };
        // SAFETY: the views and the processor belong to the device. The
        // stream holds its own reference to the input view, dropped once.
        unsafe {
            let r = self.context.VideoProcessorBlt(
                &self.processor,
                self.out_views.get(&dst.as_raw()),
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r
        }
    }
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
            (*fc).user_opaque = Box::into_raw(Box::<Vec<ID3D11Texture2D>>::default()).cast();
            (*fc).free = Some(free_kept);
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
                scaler: None,
            })
        }
    }

    /// Keeps `texture` alive as long as the frames context, so longer than
    /// the encoder. NVENC knows a texture by its address: a new one at the
    /// address of a freed one would pass for the old one. `false`: the list
    /// is full.
    fn keep(&mut self, texture: &ID3D11Texture2D) -> bool {
        // SAFETY: `open` put the list there. Only this function uses it
        // while the frames context lives.
        let kept = unsafe {
            let fc = (*self.frames.as_ptr())
                .data
                .cast::<ffi::AVHWFramesContext>();
            &mut *(*fc).user_opaque.cast::<Vec<ID3D11Texture2D>>()
        };
        if kept.contains(texture) {
            return true;
        }
        if kept.len() >= MAX_DIRECT {
            return false;
        }
        kept.push(texture.clone());
        log::debug!("D3D11 frames: NVENC reads capture texture {}", kept.len());
        true
    }

    /// An encoder frame that is `texture` itself, no copy. `hold` drops with
    /// the last reference to the frame. [`Frames::keep`] has the texture.
    fn wrap(
        &self,
        texture: &ID3D11Texture2D,
        hold: Box<dyn Send>,
    ) -> Result<frame::Video, ImportError> {
        let frames = self.frames.new_ref()?;
        let mut out = frame::Video::empty();
        let opaque = Box::into_raw(Box::new(hold));
        // SAFETY: the fields are those of FFmpeg's own D3D11 frames. The
        // frame references the frames context, which keeps the texture.
        // `release_hold` frees `opaque` once.
        unsafe {
            let buf = ffi::av_buffer_create(
                texture.as_raw().cast(),
                0,
                Some(release_hold),
                opaque.cast(),
                ffi::AV_BUFFER_FLAG_READONLY,
            );
            if buf.is_null() {
                drop(Box::from_raw(opaque));
                return err("av_buffer_create: out of memory");
            }
            let raw = out.as_mut_ptr();
            (*raw).buf[0] = buf;
            // `data[1]` is the array slice: 0, as in the empty frame.
            (*raw).data[0] = texture.as_raw().cast();
            (*raw).width = self.size.0 as i32;
            (*raw).height = self.size.1 as i32;
            (*raw).format = ffi::AVPixelFormat::AV_PIX_FMT_D3D11 as i32;
            (*raw).hw_frames_ctx = frames.into_raw();
        }
        Ok(out)
    }
}

// SAFETY: `hwctx` points into the device context that `frames` keeps
// alive, and the texture addresses in `scaler` are only map keys. The importer uses it from one thread at a time.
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

/// Makes BGRA encoder frames of D3D11 capture textures.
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

    /// The video processor scales larger textures down to this size.
    pub fn set_max_resolution(&mut self, max: Option<(u32, u32)>) {
        self.max_resolution = max;
    }

    /// The next texture sets the size of the frames again. Without this call
    /// a texture of another size is scaled to the size of the first frame.
    pub fn follow_size(&mut self) {
        self.frames = None;
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// A new frame with the picture of `texture` (BGRA8) and the time
    /// `pts_ns`. The capture may write the texture again when `hold` drops:
    /// with the frame when NVENC reads the texture itself, else here, after
    /// the copy is queued on the device of the texture.
    pub fn import_d3d11(
        &mut self,
        texture: &ID3D11Texture2D,
        hold: Box<dyn Send>,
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
        if self.frames.as_ref().is_some_and(|f| f.device != device) {
            self.frames = None;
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
        let f = match &mut self.frames {
            Some(f) => f,
            slot => {
                let out = self.max_resolution.map_or(size, |(w, h)| {
                    nyxov_core::cap_resolution(size.0, size.1, w, h)
                });
                slot.insert(Frames::open(device, out)?)
            }
        };
        // Without a scaler the CPU path takes over, which can scale.
        let no_scaler = |e| ImportError::rejected(format!("D3D11 video processor: {e}"));
        if f.size == size {
            f.scaler = None;
        } else if f.scaler.as_ref().is_none_or(|s| s.input != size) {
            let s = Scaler::new(&f.device, &f.context, size, f.size).map_err(no_scaler)?;
            log::info!(
                "D3D11 frames: scaling {}x{} to {}x{}",
                size.0,
                size.1,
                f.size.0,
                f.size.1
            );
            f.scaler = Some(s);
        }
        // AMF and a scaled picture need the copy.
        if self.backend == Backend::Nvenc && f.scaler.is_none() && f.keep(texture) {
            return Ok(GpuFrame {
                frame: f.wrap(texture, hold)?,
                backend: self.backend,
                pts_ns,
            });
        }
        let mut frame = hw_frame(&f.frames)?;
        // SAFETY: a D3D11 frame holds its texture in `data[0]` and the
        // array slice in `data[1]` (always 0 in a growing pool). Both
        // textures are BGRA8 on `f.device`, of one size without a scaler.
        // The FFmpeg lock guards the immediate context.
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
            let scaled = match &mut f.scaler {
                Some(s) => s.scale(texture, dst),
                None => {
                    f.context
                        .CopySubresourceRegion(dst, slice, 0, 0, 0, texture, 0, None);
                    Ok(())
                }
            };
            if let Some(unlock) = hw.unlock {
                unlock(hw.lock_ctx);
            }
            scaled.map_err(no_scaler)?;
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
