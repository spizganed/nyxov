//! Hardware-accelerated video decoding helpers (NVDEC/CUDA, VA-API, D3D11VA)
//! shared by the clip player (`nyxov-ui`) and Shrink/Export (`VideoPipe`).

use std::ffi::{c_int, c_void};

use ff::codec;
use ff::ffi;
use ff::format;
use ff::format::Pixel;
use ff::frame;
use ffmpeg_next as ff;

use crate::gpu::{self, BufRef};

/// The GPU decoder API that a decoder uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwDecode {
    /// NVIDIA NVDEC through CUDA.
    Cuda,
    /// VA-API (AMD, Intel, and NVIDIA with a VA-API driver).
    Vaapi,
    /// Direct3D 11 (Windows: AMD, Intel, and NVIDIA when CUDA fails).
    D3d11va,
}

impl HwDecode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cuda => "NVDEC",
            Self::Vaapi => "VA-API",
            Self::D3d11va => "D3D11VA",
        }
    }

    fn device_type(self) -> ffi::AVHWDeviceType {
        match self {
            Self::Cuda => ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
            Self::Vaapi => ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            Self::D3d11va => ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
        }
    }

    /// The APIs to try, in order. `NYXOV_HWDEC` = `cuda`, `vaapi`, `d3d11va`
    /// or `none` selects one; without it we try CUDA, then VA-API
    /// (D3D11VA on Windows). CUDA fails fast on a GPU that is not NVIDIA.
    pub fn order() -> Vec<Self> {
        Self::order_for(std::env::var("NYXOV_HWDEC").ok().as_deref())
    }

    pub fn order_for(value: Option<&str>) -> Vec<Self> {
        match value.map(str::to_ascii_lowercase).as_deref() {
            Some("none" | "off" | "software") => Vec::new(),
            Some("cuda" | "nvdec") => vec![Self::Cuda],
            Some("vaapi" | "va-api") => vec![Self::Vaapi],
            Some("d3d11va" | "d3d11") => vec![Self::D3d11va],
            _ if cfg!(windows) => vec![Self::Cuda, Self::D3d11va],
            _ => vec![Self::Cuda, Self::Vaapi],
        }
    }
}

/// `get_format` callback: take the hardware format that `opaque` holds,
/// else let FFmpeg pick a software format.
unsafe extern "C" fn pick_hw_format(
    ctx: *mut ffi::AVCodecContext,
    formats: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg gives a valid context and a list that ends with
    // AV_PIX_FMT_NONE. `opaque` holds the wanted format (set in `attach_hw`).
    unsafe {
        let want = (*ctx).opaque as isize as c_int;
        let mut p = formats;
        while *p != ffi::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p as c_int == want {
                return *p;
            }
            p = p.add(1);
        }
        ffi::avcodec_default_get_format(ctx, formats)
    }
}

/// Attach a GPU device of `api` to a decoder context that is not open yet.
/// Returns the hardware pixel format, or `None` if the codec or the system
/// cannot use `api`.
pub fn attach_hw(ctx: &mut codec::context::Context, api: HwDecode) -> Option<Pixel> {
    attach_device(ctx, api, None)
}

/// [`attach_hw`] on `device` (of the type of `api`), or on a new device.
fn attach_device(
    ctx: &mut codec::context::Context,
    api: HwDecode,
    device: Option<BufRef>,
) -> Option<Pixel> {
    // SAFETY: `ctx` is a valid, unopened codec context that we own. The
    // config list of the codec is static. The device reference is moved
    // into the context, which frees it.
    unsafe {
        let raw = ctx.as_mut_ptr();
        let codec = ffi::avcodec_find_decoder((*raw).codec_id);
        if codec.is_null() {
            return None;
        }
        let method = ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as c_int;
        let mut format = None;
        for i in 0.. {
            let config = ffi::avcodec_get_hw_config(codec, i);
            if config.is_null() {
                break;
            }
            if (*config).methods & method != 0 && (*config).device_type == api.device_type() {
                format = Some((*config).pix_fmt);
                break;
            }
        }
        let format = format?;
        let device = match device {
            Some(d) => d,
            None => gpu::hw_device(api.device_type(), None, &[]).ok()?,
        };
        (*raw).hw_device_ctx = device.into_raw();
        (*raw).opaque = format as c_int as isize as *mut c_void;
        (*raw).get_format = Some(pick_hw_format);
        Some(Pixel::from(format))
    }
}

/// The CUDA device of the open encoder `enc`, if it has one.
fn cuda_device_of(enc: &ff::encoder::Video) -> Option<BufRef> {
    // SAFETY: `enc` owns a valid codec context. A non-null `hw_device_ctx`
    // is a valid reference to an `AVHWDeviceContext`; `av_buffer_ref` makes
    // a new one.
    unsafe {
        let device = (*enc.as_ptr()).hw_device_ctx;
        if device.is_null()
            || (*(*device).data.cast::<ffi::AVHWDeviceContext>()).type_
                != ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA
        {
            return None;
        }
        BufRef::from_raw(ffi::av_buffer_ref(device))
    }
}

/// Open a video decoder for `vst`, trying each hardware API in `hw` before
/// falling back to software decoding. NVDEC shares the CUDA device of `enc`:
/// a CUDA context of its own costs VRAM.
pub fn open_video_decoder(
    vst: &format::stream::Stream<'_>,
    hw: &[HwDecode],
    enc: Option<&ff::encoder::Video>,
) -> Result<(ff::decoder::Video, Option<(HwDecode, Pixel)>), ff::Error> {
    for &api in hw {
        let Ok(mut ctx) = codec::context::Context::from_parameters(vst.parameters()) else {
            continue;
        };
        let shared = (api == HwDecode::Cuda)
            .then(|| enc.and_then(cuda_device_of))
            .flatten();
        if let Some(format) = attach_device(&mut ctx, api, shared) {
            let mut dec = ctx.decoder();
            dec.set_packet_time_base(vst.time_base());
            if let Ok(video) = dec.video() {
                return Ok((video, Some((api, format))));
            }
        }
    }
    let mut dec = codec::context::Context::from_parameters(vst.parameters())?.decoder();
    dec.set_packet_time_base(vst.time_base());
    Ok((dec.video()?, None))
}

/// If `src` is a hardware frame matching `hw`, download it into `dst` (copying
/// frame properties such as PTS and crop) and return `Ok(true)`. Otherwise
/// return `Ok(false)`.
pub fn transfer_hw(
    hw: Option<(HwDecode, Pixel)>,
    src: &frame::Video,
    dst: &mut frame::Video,
) -> Result<bool, ff::Error> {
    let Some((_, format)) = hw else {
        return Ok(false);
    };
    if src.format() != format {
        return Ok(false);
    }
    // SAFETY: both frames are valid; `av_hwframe_transfer_data` allocates the
    // CPU planes of `dst`, and `av_frame_copy_props` copies PTS/crop/color tags.
    let rc = unsafe {
        ffi::av_frame_unref(dst.as_mut_ptr());
        let r = ffi::av_hwframe_transfer_data(dst.as_mut_ptr(), src.as_ptr(), 0);
        if r < 0 {
            r
        } else {
            ffi::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr())
        }
    };
    if rc < 0 {
        return Err(ff::Error::from(rc));
    }
    Ok(true)
}
