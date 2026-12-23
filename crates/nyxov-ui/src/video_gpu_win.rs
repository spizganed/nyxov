//! The player's GPU path on Windows: a D3D11VA hardware-decoded frame
//! (NV12/P010 `ID3D11Texture2D` texture array on GPUI's own `ID3D11Device`)
//! is scaled and converted to BGRA in hardware via `ID3D11VideoContext::VideoProcessorBlt`
//! straight into a `D3D11DynamicTexture`, with zero copies through CPU memory.
//! Works across NVIDIA, AMD, and Intel GPUs.
//!
//! If any step fails (no `ID3D11VideoDevice`, lost device, unsupported format),
//! `disable` turns the path off for the process, logs once, and the player
//! falls back to CPU download + `swscale`.

use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::io;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};

use ff::codec;
use ff::ffi;
use ff::format::Pixel;
use ff::frame;
use ffmpeg_next as ff;
use gpui_kit::{Bounds, DevicePixels, Pixels, Size, Window};
use gpui_renderer_d3d11::{D3D11DynamicTexture, create_dynamic_texture, d3d11_device};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255, D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11Resource,
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::core::Interface;

use crate::media::{self, MediaError};

pub type GpuFrame = D3d11Frame;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Whether the decoder should use GPUI's shared D3D11 device for zero-copy playback.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Turn the path off for the rest of the process. Logs the first time.
pub fn disable(why: &str) {
    if ENABLED.swap(false, Ordering::Relaxed) {
        log::warn!("GPU video path off ({why}); copying frames through memory");
    }
}

/// Prefix of `AVD3D11VADeviceContext` (libavutil/hwcontext_d3d11va.h).
/// Only `device` is mandatory; FFmpeg fills the rest on `av_hwdevice_ctx_init`.
#[repr(C)]
struct AvD3d11vaDeviceContext {
    device: *mut c_void,
}

unsafe extern "C" fn pick_d3d11_format(
    ctx: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes a valid context and a list ending in AV_PIX_FMT_NONE.
    unsafe {
        let mut p = formats;
        while *p != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == ffi::AVPixelFormat::AV_PIX_FMT_D3D11 {
                return *p;
            }
            p = p.add(1);
        }
        ffi::avcodec_default_get_format(ctx, formats)
    }
}

/// GPUI's device, made safe to share with FFmpeg's decode thread. Call it on
/// the UI thread before a decoder opens: a GPUI context call that already
/// runs takes no lock.
pub fn protect_device() -> Option<ID3D11Device> {
    let (dev, _) = d3d11_device()?;
    if let Ok(mt) = dev.cast::<ID3D10Multithread>() {
        // SAFETY: valid ID3D10Multithread interface on GPUI's D3D11 device.
        let _ = unsafe { mt.SetMultithreadProtected(true) };
    }
    Some(dev)
}

/// Whether the D3D11VA frame `raw` is on GPUI's device. FFmpeg makes its own
/// one when `attach_d3d11va` fails, and GPUI has a new one after a reset.
pub fn on_our_device(raw: &ffi::AVFrame) -> bool {
    // SAFETY: the callers pass a valid D3D11VA frame: `data[0]` is its
    // `ID3D11Texture2D`, borrowed here without a `Release`.
    unsafe {
        let texture = raw.data[0] as *mut c_void;
        if texture.is_null() {
            return false;
        }
        let texture = ManuallyDrop::new(ID3D11Texture2D::from_raw(texture));
        let ours = d3d11_device();
        ours.is_some_and(|(ours, _)| texture.GetDevice().is_ok_and(|d| d == ours))
    }
}

/// Attach GPUI's own `ID3D11Device` to `ctx` for D3D11VA hardware decoding, so
/// decoded frames live on the renderer's device and can be blitted directly.
pub fn attach_d3d11va(ctx: &mut codec::context::Context) -> Option<Pixel> {
    if !enabled() {
        return None;
    }
    // Again: GPUI may have a new device since the decoder thread started.
    let dev = protect_device()?;
    // SAFETY: `ctx` is an unopened codec context we own; `dev.into_raw()` hands
    // an owned COM reference to FFmpeg's `AVD3D11VADeviceContext`, which releases
    // it when `hw_device_ctx` is freed.
    unsafe {
        let raw = ctx.as_mut_ptr();
        let codec = ffi::avcodec_find_decoder((*raw).codec_id);
        if codec.is_null() {
            return None;
        }
        let method = ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as c_int;
        let mut supported = false;
        for i in 0.. {
            let config = ffi::avcodec_get_hw_config(codec, i);
            if config.is_null() {
                break;
            }
            if (*config).methods & method != 0
                && (*config).device_type == ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA
                && (*config).pix_fmt == ffi::AVPixelFormat::AV_PIX_FMT_D3D11
            {
                supported = true;
                break;
            }
        }
        if !supported {
            return None;
        }
        let mut buf = ffi::av_hwdevice_ctx_alloc(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
        if buf.is_null() {
            return None;
        }
        let hwdev = (*buf).data as *mut ffi::AVHWDeviceContext;
        let d3d_hwctx = (*hwdev).hwctx as *mut AvD3d11vaDeviceContext;
        (*d3d_hwctx).device = dev.into_raw();
        let rc = ffi::av_hwdevice_ctx_init(buf);
        if rc < 0 {
            ffi::av_buffer_unref(&mut buf);
            return None;
        }
        (*raw).hw_device_ctx = buf;
        (*raw).get_format = Some(pick_d3d11_format);
        // The surface pool is fixed. For AV1 and VP9 FFmpeg makes 12, of which
        // the codec holds up to 9; the player holds about 7 (queue, next, shown).
        if matches!(
            (*raw).codec_id,
            ffi::AVCodecID::AV_CODEC_ID_AV1 | ffi::AVCodecID::AV_CODEC_ID_VP9
        ) {
            (*raw).extra_hw_frames = 7;
        }
        Some(Pixel::D3D11)
    }
}

/// One D3D11VA hardware-decoded video frame held on GPUI's `ID3D11Device`.
pub struct D3d11Frame {
    raw: *mut ffi::AVFrame,
    in_w: u32,
    in_h: u32,
    out_w: u32,
    out_h: u32,
}

// SAFETY: `raw` is a refcounted `AVFrame` holding a D3D11 texture array slice
// on a multithread-protected D3D11 device; it is only read during paint and
// freed on drop.
unsafe impl Send for D3d11Frame {}
unsafe impl Sync for D3d11Frame {}

impl Drop for D3d11Frame {
    fn drop(&mut self) {
        // SAFETY: `self.raw` came from `av_frame_clone`.
        unsafe { ffi::av_frame_free(&mut self.raw) };
    }
}

impl D3d11Frame {
    /// Clone a D3D11VA `AVFrame` (refcount bump only, zero pixel copy) with
    /// the target display size `(out_w, out_h)`.
    pub fn take(src: &frame::Video, out_w: u32, out_h: u32) -> Result<Self, MediaError> {
        // SAFETY: `src` is a valid decoded D3D11VA frame.
        let raw = unsafe { ffi::av_frame_clone(src.as_ptr()) };
        if raw.is_null() {
            return Err(MediaError("av_frame_clone failed".into()));
        }
        Ok(Self {
            raw,
            in_w: src.width(),
            in_h: src.height(),
            out_w: out_w.max(2),
            out_h: out_h.max(2),
        })
    }

    pub fn on_our_device(&self) -> bool {
        // SAFETY: `self.raw` is a valid D3D11VA frame.
        on_our_device(unsafe { &*self.raw })
    }

    /// Fallback: download the D3D11 frame to CPU memory and convert to BGRA.
    pub fn download(&self) -> Result<Vec<u8>, MediaError> {
        let mut cpu = frame::Video::empty();
        // SAFETY: `self.raw` is a valid D3D11VA frame.
        let rc = unsafe { ffi::av_hwframe_transfer_data(cpu.as_mut_ptr(), self.raw, 0) };
        if rc < 0 {
            return Err(ff::Error::from(rc).into());
        }
        // The transfer copies the pixels only. SAFETY: both frames are valid.
        unsafe {
            let (to, from) = (cpu.as_mut_ptr(), self.raw);
            (*to).colorspace = (*from).colorspace;
            (*to).color_range = (*from).color_range;
        }
        media::to_bgra_bytes(&cpu, (self.out_w, self.out_h))
    }
}

/// Full-range RGB as `D3D11_VIDEO_PROCESSOR_COLOR_SPACE` bits (see
/// [`stream_color`]).
const OUTPUT_COLOR: u32 = (D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255.0 as u32) << 4;

/// The `D3D11_VIDEO_PROCESSOR_COLOR_SPACE` bits of a YUV frame: bit 2 is the
/// matrix (0: BT.601, 1: BT.709), bits 4 and 5 are the nominal range. The
/// struct has no BT.2020, which goes with BT.709. A frame without a matrix
/// tag counts as BT.709 from 720 lines on, as players do.
fn stream_color(space: ffi::AVColorSpace, range: ffi::AVColorRange, height: u32) -> u32 {
    use ffi::AVColorSpace::*;
    let bt709 = match space {
        AVCOL_SPC_BT470BG | AVCOL_SPC_SMPTE170M | AVCOL_SPC_FCC => false,
        AVCOL_SPC_UNSPECIFIED => height >= 720,
        _ => true,
    };
    let nominal = if range == ffi::AVColorRange::AVCOL_RANGE_JPEG {
        D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255
    } else {
        D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235
    };
    u32::from(bt709) << 2 | (nominal.0 as u32) << 4
}

/// The D3D11 dynamic texture and video processor for frames of one size.
pub struct Target {
    texture: D3D11DynamicTexture,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    out_view: Option<ID3D11VideoProcessorOutputView>,
    /// Cached input views of the slices of `in_texture`, so we don't
    /// allocate/destroy a COM view 60 times/sec.
    in_views: HashMap<u32, ID3D11VideoProcessorInputView>,
    /// The decoder's texture array. A new decoder has a new one; the views
    /// of the old one would keep its memory alive.
    in_texture: *mut c_void,
    in_size: (u32, u32),
    out_size: (u32, u32),
}

impl Target {
    pub fn new(frame: &D3d11Frame) -> Result<Self, String> {
        let size = Size {
            width: DevicePixels(frame.out_w as i32),
            height: DevicePixels(frame.out_h as i32),
        };
        let texture = create_dynamic_texture(size).map_err(|e| e.to_string())?;
        let (dev, ctx) = d3d11_device().ok_or("no D3D11 device")?;
        let video_device: ID3D11VideoDevice = dev
            .cast()
            .map_err(|e| format!("ID3D11VideoDevice cast: {e}"))?;
        let video_context: ID3D11VideoContext = ctx
            .cast()
            .map_err(|e| format!("ID3D11VideoContext cast: {e}"))?;
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputWidth: frame.in_w,
            InputHeight: frame.in_h,
            OutputWidth: frame.out_w,
            OutputHeight: frame.out_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            ..Default::default()
        };
        // SAFETY: valid D3D11 video device and content description.
        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content) }
            .map_err(|e| format!("CreateVideoProcessorEnumerator: {e}"))?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| format!("CreateVideoProcessor: {e}"))?;
        let src_rect = RECT {
            left: 0,
            top: 0,
            right: frame.in_w as i32,
            bottom: frame.in_h as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: frame.out_w as i32,
            bottom: frame.out_h as i32,
        };
        // SAFETY: valid video context, processor, and rects set once per size.
        unsafe {
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
            video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));
            // Without it the driver picks the range and matrix.
            video_context.VideoProcessorSetOutputColorSpace(
                &processor,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: OUTPUT_COLOR,
                },
            );
        }
        Ok(Self {
            texture,
            video_device,
            video_context,
            enumerator,
            processor,
            out_view: None,
            in_views: HashMap::new(),
            in_texture: std::ptr::null_mut(),
            in_size: (frame.in_w, frame.in_h),
            out_size: (frame.out_w, frame.out_h),
        })
    }

    pub fn fits(&self, frame: &D3d11Frame) -> bool {
        !self.lost()
            && self.in_size == (frame.in_w, frame.in_h)
            && self.out_size == (frame.out_w, frame.out_h)
    }

    pub fn lost(&self) -> bool {
        !self.texture.is_alive()
    }

    pub fn size(&self) -> Size<DevicePixels> {
        self.texture.size()
    }

    pub fn show(&mut self, frame: &D3d11Frame, window: &mut Window) -> Result<(), String> {
        let video_device = &self.video_device;
        let video_context = &self.video_context;
        let enumerator = &self.enumerator;
        let processor = &self.processor;
        let out_view_slot = &mut self.out_view;
        let in_views = &mut self.in_views;
        let in_texture = &mut self.in_texture;

        self.texture
            .render(window, |_dev, _ctx, dst_tex| {
                // Lazily create the output view on the first frame.
                let out_view = match out_view_slot {
                    Some(v) => v,
                    slot => {
                        let dst_res: ID3D11Resource = dst_tex.cast()?;
                        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                            },
                        };
                        let mut ov: Option<ID3D11VideoProcessorOutputView> = None;
                        // SAFETY: `dst_res` is a live BGRA8 render-target texture.
                        unsafe {
                            video_device.CreateVideoProcessorOutputView(
                                &dst_res,
                                enumerator,
                                &desc,
                                Some(&mut ov),
                            )?;
                        }
                        slot.insert(ov.ok_or_else(|| io::Error::other("null output view"))?)
                    }
                };

                // SAFETY: FFmpeg D3D11VA stores `ID3D11Texture2D*` in `data[0]`
                // and the texture array slice index in `data[1]`. Wrap in
                // `ManuallyDrop` so we borrow without calling `Release`.
                let (src_ptr, slice, color) = unsafe {
                    let raw = &*frame.raw;
                    (
                        raw.data[0] as *mut c_void,
                        raw.data[1] as usize as u32,
                        stream_color(raw.colorspace, raw.color_range, frame.in_h),
                    )
                };
                if src_ptr.is_null() {
                    return Err(io::Error::other("D3D11VA frame has null texture").into());
                }
                // The cached views hold a reference to their texture, so a new
                // texture never has the same address.
                if *in_texture != src_ptr {
                    in_views.clear();
                    *in_texture = src_ptr;
                }
                let in_view = match in_views.get(&slice) {
                    Some(v) => v.clone(),
                    None => {
                        let src_tex: ManuallyDrop<ID3D11Texture2D> =
                            ManuallyDrop::new(unsafe { ID3D11Texture2D::from_raw(src_ptr) });
                        let src_res: ID3D11Resource = src_tex.cast()?;
                        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                            FourCC: 0,
                            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                                Texture2D: D3D11_TEX2D_VPIV {
                                    MipSlice: 0,
                                    ArraySlice: slice,
                                },
                            },
                        };
                        let mut iv: Option<ID3D11VideoProcessorInputView> = None;
                        // SAFETY: `src_res` is alive for the duration of `frame`.
                        unsafe {
                            video_device.CreateVideoProcessorInputView(
                                &src_res,
                                enumerator,
                                &in_desc,
                                Some(&mut iv),
                            )?;
                        }
                        let iv = iv.ok_or_else(|| io::Error::other("null input view"))?;
                        in_views.insert(slice, iv.clone());
                        iv
                    }
                };
                let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: ManuallyDrop::new(Some(in_view)),
                    ..Default::default()
                }];
                // SAFETY: all COM interfaces are valid on the active device.
                let res = unsafe {
                    video_context.VideoProcessorSetStreamColorSpace(
                        processor,
                        0,
                        &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: color },
                    );
                    video_context.VideoProcessorBlt(processor, &*out_view, 0, &streams)
                };
                let [stream] = streams;
                drop(ManuallyDrop::into_inner(stream.pInputSurface));
                res?;
                Ok(())
            })
            .map_err(|e| e.to_string())
    }

    pub fn paint(&self, window: &mut Window, bounds: Bounds<Pixels>) -> Result<(), String> {
        self.texture
            .paint(window, bounds)
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffi::AVColorRange::*;
    use ffi::AVColorSpace::*;

    #[test]
    fn stream_color_follows_the_frame_tags() {
        let limited = 1 << 4;
        let full = 2 << 4;
        let bt709 = 1 << 2;
        assert_eq!(
            stream_color(AVCOL_SPC_BT709, AVCOL_RANGE_MPEG, 1080),
            bt709 | limited
        );
        // NVENC makes BT.601 clips from RGB input.
        assert_eq!(
            stream_color(AVCOL_SPC_BT470BG, AVCOL_RANGE_MPEG, 1080),
            limited
        );
        assert_eq!(
            stream_color(AVCOL_SPC_BT709, AVCOL_RANGE_JPEG, 1080),
            bt709 | full
        );
        // No tags: limited range, and the matrix from the height.
        assert_eq!(
            stream_color(AVCOL_SPC_UNSPECIFIED, AVCOL_RANGE_UNSPECIFIED, 1080),
            bt709 | limited
        );
        assert_eq!(
            stream_color(AVCOL_SPC_UNSPECIFIED, AVCOL_RANGE_UNSPECIFIED, 480),
            limited
        );
        assert_eq!(OUTPUT_COLOR, full);
    }
}
