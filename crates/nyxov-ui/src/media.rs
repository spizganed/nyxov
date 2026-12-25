//! FFmpeg work of the UI: clip facts, thumbnails, the timeline strip and
//! the video decoder of the player. Everything here runs off the UI thread.
//!
//! The player decodes with the GPU when it can (NVDEC through CUDA, else
//! VA-API). The GPU also scales each frame to the size on screen and
//! converts it to BGRA (`scale_cuda`, `scale_vaapi`), so only that picture
//! is copied to memory; GPUI gets one image for each frame. On Linux a CUDA
//! picture is not copied to memory at all (`video_gpu`). Without that
//! (CPU decode, D3D11VA, a filter that fails) the frame is copied to memory
//! and swscale scales and converts it. The audio of the player is in
//! `playback`.

use std::ffi::{CString, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded, select, unbounded};
use ff::format::Pixel;
use ff::software::scaling;
use ff::{codec, ffi, frame, media};
use ffmpeg_next as ff;
use nyxov_encode::{Colours, colours, set_colours};

use crate::i18n::t;

/// Initialize FFmpeg once and silence its log.
pub fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if let Err(err) = ff::init() {
            log::error!("FFmpeg init failed: {err}");
        }
        ff::util::log::set_level(ff::util::log::Level::Error);
    });
}

/// An FFmpeg error with the file it concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaError(pub String);

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<ff::Error> for MediaError {
    fn from(err: ff::Error) -> Self {
        Self(err.to_string())
    }
}

fn err(msg: &str) -> MediaError {
    MediaError(msg.to_string())
}

/// Container duration. `None` if the container does not say.
pub fn probe_duration(path: &Path) -> Option<Duration> {
    init();
    let ictx = nyxov_encode::open_local(path).ok()?;
    let us = ictx.duration();
    (us > 0).then(|| Duration::from_micros(us as u64))
}

/// The `game` tag of a clip (the app that owned it), if it has one.
/// `None` when the file does not open.
pub fn probe_game(path: &Path) -> Option<Option<String>> {
    init();
    let ictx = nyxov_encode::open_local(path).ok()?;
    Some(game_tag(&ictx))
}

fn game_tag(ictx: &ff::format::context::Input) -> Option<String> {
    let game = ictx.metadata().get("game")?.trim().to_string();
    (!game.is_empty()).then_some(game)
}

/// Fit `src` into `max`, keep the aspect ratio, round to even numbers.
pub fn fit(src: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (src.0.max(1) as f64, src.1.max(1) as f64);
    let scale = (max.0 as f64 / sw).min(max.1 as f64 / sh).min(1.0);
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    (even(sw * scale), even(sh * scale))
}

pub use nyxov_encode::hwdec::HwDecode;
use nyxov_encode::hwdec::attach_hw;

struct VideoInput {
    ictx: ff::format::context::Input,
    index: usize,
    decoder: ff::decoder::Video,
    time_base: ff::Rational,
    start: i64,
    /// The GPU API and its pixel format, if the decoder uses one.
    hw: Option<(HwDecode, Pixel)>,
    /// Frame copied from GPU memory.
    download: frame::Video,
    /// Average frame duration.
    frame: Duration,
}

impl VideoInput {
    /// Open the best video stream. `hw` lists the GPU APIs to try; the
    /// first that opens is used, else the CPU decodes with `threads`.
    fn open(path: &Path, threads: usize, hw: &[HwDecode]) -> Result<Self, MediaError> {
        let ictx = nyxov_encode::open_local(path)?;
        let stream = ictx
            .streams()
            .best(media::Type::Video)
            .ok_or_else(|| err(t("This file has no video")))?;
        let index = stream.index();
        let time_base = stream.time_base();
        let start = stream.start_time().max(0);
        let rate = stream.avg_frame_rate();
        let frame = if rate.numerator() > 0 && rate.denominator() > 0 {
            Duration::from_secs_f64(f64::from(rate.invert()))
        } else {
            Duration::from_micros(16_667)
        };
        let parameters = stream.parameters();
        for &api in hw {
            let mut ctx = codec::context::Context::from_parameters(parameters.clone())?;
            #[cfg(target_os = "windows")]
            let format = if api == HwDecode::D3d11va {
                crate::video_gpu::attach_d3d11va(&mut ctx).or_else(|| attach_hw(&mut ctx, api))
            } else {
                attach_hw(&mut ctx, api)
            };
            #[cfg(not(target_os = "windows"))]
            let format = attach_hw(&mut ctx, api);
            let Some(format) = format else {
                continue;
            };
            #[cfg(target_os = "linux")]
            if api == HwDecode::Cuda {
                crate::video_gpu::small_stack(&mut ctx);
            }
            if let Ok(decoder) = ctx.decoder().video() {
                return Ok(Self {
                    ictx,
                    index,
                    decoder,
                    time_base,
                    start,
                    hw: Some((api, format)),
                    download: frame::Video::empty(),
                    frame,
                });
            }
        }
        let mut ctx = codec::context::Context::from_parameters(parameters)?;
        ctx.set_threading(codec::threading::Config {
            kind: codec::threading::Type::Frame,
            count: threads,
        });
        let decoder = ctx.decoder().video()?;
        Ok(Self {
            ictx,
            index,
            decoder,
            time_base,
            start,
            hw: None,
            download: frame::Video::empty(),
            frame,
        })
    }

    /// The width of the picture in square pixels.
    fn shown_width(&self) -> u32 {
        let width = self.decoder.width();
        let sar = self.ictx.stream(self.index).map(|s| {
            // SAFETY: the stream belongs to the open input, and the call only
            // reads its fields; without a frame it takes a null pointer.
            unsafe {
                ffi::av_guess_sample_aspect_ratio(
                    self.ictx.as_ptr().cast_mut(),
                    s.as_ptr().cast_mut(),
                    std::ptr::null_mut(),
                )
            }
        });
        match sar {
            Some(sar) if sar.num > 0 && sar.den > 0 => {
                let shown = f64::from(width) * f64::from(sar.num) / f64::from(sar.den);
                (shown.round() as u32).max(1)
            }
            _ => width,
        }
    }

    /// Decode only keyframes (the timeline strip needs nothing else).
    fn keyframes_only(&mut self) {
        self.set_keyframes_only(true);
    }

    /// Skip the in-loop deblocking filter: a thumbnail does not need it and
    /// the first frame decodes much faster.
    fn skip_loop_filter(&mut self) {
        // SAFETY: the decoder context is valid; `skip_loop_filter` is a plain field.
        unsafe { (*self.decoder.as_mut_ptr()).skip_loop_filter = ffi::AVDiscard::AVDISCARD_ALL };
    }

    /// Toggle keyframe-only decoding (fast drag scrubbing vs exact playback).
    fn set_keyframes_only(&mut self, on: bool) {
        // SAFETY: the decoder context is valid; `skip_frame` is a plain field.
        unsafe {
            (*self.decoder.as_mut_ptr()).skip_frame = if on {
                ffi::AVDiscard::AVDISCARD_NONKEY
            } else {
                ffi::AVDiscard::AVDISCARD_DEFAULT
            };
        }
    }

    /// The frame in memory: `f` itself, or its copy from GPU memory.
    fn in_memory<'a>(&'a mut self, f: &'a frame::Video) -> Result<&'a frame::Video, MediaError> {
        match self.hw {
            Some((_, format)) if f.format() == format => {
                // SAFETY: both frames are valid; the copy allocates the
                // planes of `download`.
                let rc = unsafe {
                    ffi::av_frame_unref(self.download.as_mut_ptr());
                    ffi::av_hwframe_transfer_data(self.download.as_mut_ptr(), f.as_ptr(), 0)
                };
                if rc < 0 {
                    return Err(ff::Error::from(rc).into());
                }
                // The transfer copies the pixels only.
                self.download.set_color_space(f.color_space());
                self.download.set_color_range(f.color_range());
                Ok(&self.download)
            }
            _ => Ok(f),
        }
    }

    fn duration(&self) -> Duration {
        let us = self.ictx.duration();
        Duration::from_micros(us.max(0) as u64)
    }

    /// Seek to the keyframe at or before `to` and drop decoder state.
    fn seek(&mut self, to: Duration) -> Result<(), MediaError> {
        let start_us = if self.time_base.denominator() > 0 {
            ff::Rescale::rescale(&self.start, self.time_base, ff::Rational(1, 1_000_000)).max(0)
        } else {
            0
        };
        let off = i64::try_from(to.as_micros()).unwrap_or(i64::MAX);
        let ts = start_us.saturating_add(off);
        self.ictx.seek(ts, ..ts)?;
        self.decoder.flush();
        Ok(())
    }

    fn pts(&self, f: &frame::Video) -> Duration {
        let ts = f.timestamp().or(f.pts()).unwrap_or(self.start);
        ts_to_duration(ts, self.start, self.time_base)
    }

    /// Read packets until the decoder gives a frame. `Ok(None)` at the end.
    fn next_frame(
        &mut self,
        f: &mut frame::Video,
        eof_sent: &mut bool,
    ) -> Result<bool, MediaError> {
        loop {
            match self.decoder.receive_frame(f) {
                Ok(()) => return Ok(true),
                Err(ff::Error::Eof) => return Ok(false),
                Err(ff::Error::Other { errno }) if errno == libc::EAGAIN => {}
                Err(e) => return Err(e.into()),
            }
            if *eof_sent {
                return Ok(false);
            }
            let mut packet = ff::Packet::empty();
            match packet.read(&mut self.ictx) {
                Ok(()) => {
                    if packet.stream() == self.index {
                        // A broken packet is skipped: the next keyframe
                        // recovers the picture.
                        let _ = self.decoder.send_packet(&packet);
                    }
                }
                Err(ff::Error::Eof) => {
                    self.decoder.send_eof()?;
                    *eof_sent = true;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// Load `scale_cuda` once, on a GPU context of its own: the compiler locks
/// its context, and the decoder must go on.
fn compile_cuda_scaler() -> Result<(), MediaError> {
    let mut like = frame::Video::empty();
    // SAFETY: plain setup of a device and a frames context. `like` is a valid
    // frame and owns the reference to the frames context, which owns the one
    // to the device; the local references are freed on every path.
    unsafe {
        let mut device = std::ptr::null_mut();
        av_ok(
            ffi::av_hwdevice_ctx_create(
                &mut device,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            ),
            "av_hwdevice_ctx_create",
        )?;
        let frames = ffi::av_hwframe_ctx_alloc(device);
        ffi::av_buffer_unref(&mut device);
        if frames.is_null() {
            return Err(err("av_hwframe_ctx_alloc failed"));
        }
        let dst = like.as_mut_ptr();
        (*dst).hw_frames_ctx = frames;
        (*dst).format = ffi::AVPixelFormat::AV_PIX_FMT_CUDA as c_int;
        (*dst).width = 256;
        (*dst).height = 256;
        let ctx = (*frames).data.cast::<ffi::AVHWFramesContext>();
        (*ctx).format = ffi::AVPixelFormat::AV_PIX_FMT_CUDA;
        (*ctx).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_NV12;
        (*ctx).width = 256;
        (*ctx).height = 256;
        av_ok(ffi::av_hwframe_ctx_init(frames), "av_hwframe_ctx_init")?;
    }
    HwGraph::new(&like, "scale_cuda=format=bgra").map(drop)
}

/// True when the GPU can scale at once. The NVIDIA driver compiles
/// `scale_cuda` at its first use on a PC (6 s on one core) and keeps it on
/// disk. A thread does that, and the CPU scales the frames until it is done.
fn cuda_scaler_ready() -> bool {
    static START: Once = Once::new();
    static READY: AtomicBool = AtomicBool::new(false);
    START.call_once(|| {
        let compile = || {
            let start = std::time::Instant::now();
            // An error shows again, and is handled, at the first real use.
            let _ = compile_cuda_scaler();
            log::info!("GPU scaler ready after {} ms", start.elapsed().as_millis());
            READY.store(true, Ordering::Release);
        };
        let thread = std::thread::Builder::new().name("nyxov-ui-scaler".into());
        if thread.spawn(compile).is_err() {
            READY.store(true, Ordering::Release);
        }
    });
    READY.load(Ordering::Acquire)
}

/// Scales GPU frames to the size on screen and converts them to BGRA on
/// the GPU. On Linux a CUDA frame stays on the GPU (`video_gpu`); else only
/// that picture is copied to memory, straight into the buffer of the image.
struct GpuScale {
    api: HwDecode,
    /// Source size and the largest output size of `graph`.
    key: (u32, u32, (u32, u32)),
    graph: Option<HwGraph>,
    hw_out: frame::Video,
}

impl GpuScale {
    /// `None` for an API without a GPU scaler that gives BGRA.
    fn new(api: Option<HwDecode>) -> Option<Self> {
        match api? {
            HwDecode::Cuda | HwDecode::Vaapi => Some(Self {
                api: api?,
                key: (0, 0, (0, 0)),
                graph: None,
                hw_out: frame::Video::empty(),
            }),
            HwDecode::D3d11va => None,
        }
    }

    /// The picture of `f` on screen: width, height and its pixels.
    fn run(
        &mut self,
        f: &frame::Video,
        max: (u32, u32),
    ) -> Result<(u32, u32, PictureData), MediaError> {
        let key = (f.width(), f.height(), max);
        if self.graph.is_none() || self.key != key {
            let (w, h) = fit((key.0, key.1), max);
            let chain = match self.api {
                HwDecode::Cuda => format!("scale_cuda=w={w}:h={h}:format=bgra"),
                // Without the range the driver keeps limited-range RGB.
                _ => format!("scale_vaapi=w={w}:h={h}:format=bgra:out_range=full"),
            };
            self.graph = None;
            self.graph = Some(HwGraph::new(f, &chain)?);
            self.key = key;
        }
        let graph = self.graph.as_ref().expect("graph set above");
        // SAFETY: `f` is a valid GPU frame of the frames context the graph
        // was made for (the key covers its size). KEEP_REF leaves `f` to the
        // caller. The frames are unreffed before reuse.
        unsafe {
            av_ok(
                ffi::av_buffersrc_add_frame_flags(
                    graph.src,
                    f.as_ptr().cast_mut(),
                    ffi::AV_BUFFERSRC_FLAG_KEEP_REF as c_int,
                ),
                "av_buffersrc_add_frame_flags",
            )?;
            ffi::av_frame_unref(self.hw_out.as_mut_ptr());
            av_ok(
                ffi::av_buffersink_get_frame(graph.sink, self.hw_out.as_mut_ptr()),
                "av_buffersink_get_frame",
            )?;
        }
        #[cfg(target_os = "linux")]
        if crate::video_gpu::enabled() {
            use crate::video_gpu::{CudaFrame, GpuFrame, drm};
            let frame = match self.api {
                HwDecode::Cuda => Some(CudaFrame::take(&mut self.hw_out).map(GpuFrame::Cuda)),
                HwDecode::Vaapi if drm::wanted() => {
                    Some(drm::DrmFrame::take(&mut self.hw_out).map(GpuFrame::Drm))
                }
                _ => None,
            };
            match frame {
                Some(Ok(f)) => return Ok((f.width(), f.height(), PictureData::Gpu(f))),
                Some(Err(e)) => crate::video_gpu::disable(&e),
                None => {}
            }
        }
        // SAFETY: `hw_out` is a valid frame.
        let pixels = download_bgra(unsafe { self.hw_out.as_ptr() });
        // SAFETY: `hw_out` is a valid frame.
        unsafe { ffi::av_frame_unref(self.hw_out.as_mut_ptr()) };
        pixels.map(|(w, h, bgra)| (w, h, PictureData::Bgra(bgra)))
    }
}

/// Convert a CPU video frame into tightly packed BGRA bytes of exactly `size`
/// (fallback path when Windows D3D11 GPU blitting is disabled or fails).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn to_bgra_bytes(src: &frame::Video, size: (u32, u32)) -> Result<Vec<u8>, MediaError> {
    let mut conv = None;
    let bgra = Converter::run_exact(&mut conv, src, Pixel::BGRA, size)?;
    Ok(packed(bgra, 4))
}

/// Copy the BGRA GPU frame `hw` (from a GPU scaler) into a new tight buffer.
pub(crate) fn download_bgra(hw: *const ffi::AVFrame) -> Result<(u32, u32, Vec<u8>), MediaError> {
    // No-op free: the Vec owns the memory, the frame only borrows it.
    unsafe extern "C" fn keep(_: *mut c_void, _: *mut u8) {}
    let mut out = frame::Video::empty();
    // SAFETY: `hw` is a GPU frame from the sink, so it has a frames
    // context. `out` gets the Vec's memory as its only plane, with rows
    // of exactly `row` bytes; the copy writes all `row * h` bytes before
    // `set_len`, and the unref drops the frame's hold before the Vec
    // leaves.
    unsafe {
        if hw.is_null() || (*hw).hw_frames_ctx.is_null() {
            return Err(err("the GPU frame has no frames context"));
        }
        let frames = (*(*hw).hw_frames_ctx).data.cast::<ffi::AVHWFramesContext>();
        if (*frames).sw_format != ffi::AVPixelFormat::AV_PIX_FMT_BGRA {
            return Err(err("the GPU scaler gave no BGRA"));
        }
        let (Ok(w), Ok(h)) = (usize::try_from((*hw).width), usize::try_from((*hw).height)) else {
            return Err(err("the GPU frame has a negative size"));
        };
        let Some(size) = w.checked_mul(4).and_then(|row| row.checked_mul(h)) else {
            return Err(err("the GPU frame is too large"));
        };
        let row = w * 4;
        let mut pixels = Vec::<u8>::with_capacity(size);
        let dst = out.as_mut_ptr();
        (*dst).format = ffi::AVPixelFormat::AV_PIX_FMT_BGRA as c_int;
        (*dst).width = w as c_int;
        (*dst).height = h as c_int;
        (*dst).data[0] = pixels.as_mut_ptr();
        (*dst).linesize[0] = row as c_int;
        (*dst).buf[0] = ffi::av_buffer_create(
            pixels.as_mut_ptr(),
            row * h,
            Some(keep),
            std::ptr::null_mut(),
            0,
        );
        if (*dst).buf[0].is_null() {
            return Err(err("av_buffer_create failed"));
        }
        let rc = ffi::av_hwframe_transfer_data(dst, hw, 0);
        ffi::av_frame_unref(dst);
        av_ok(rc, "av_hwframe_transfer_data")?;
        pixels.set_len(row * h);
        Ok((w as u32, h as u32, pixels))
    }
}

fn av_ok(rc: c_int, what: &str) -> Result<(), MediaError> {
    if rc < 0 {
        return Err(err(&format!("{what}: {}", ff::Error::from(rc))));
    }
    Ok(())
}

/// A filter graph from the GPU frames of `f` through `chain`.
struct HwGraph {
    graph: *mut ffi::AVFilterGraph,
    src: *mut ffi::AVFilterContext,
    sink: *mut ffi::AVFilterContext,
}

impl HwGraph {
    fn new(f: &frame::Video, chain: &str) -> Result<Self, MediaError> {
        // SAFETY: plain libavfilter setup. The graph owns the filters, and
        // `Drop` frees it, also on an early error return. `f` is a valid
        // GPU frame; the buffer source takes its own reference to the
        // frames context.
        unsafe {
            let graph = ffi::avfilter_graph_alloc();
            if graph.is_null() {
                return Err(err("avfilter_graph_alloc failed"));
            }
            let mut g = Self {
                graph,
                src: std::ptr::null_mut(),
                sink: std::ptr::null_mut(),
            };
            g.src = ffi::avfilter_graph_alloc_filter(
                graph,
                ffi::avfilter_get_by_name(c"buffer".as_ptr()),
                c"in".as_ptr(),
            );
            if g.src.is_null() {
                return Err(err("no buffer filter"));
            }
            let par = ffi::av_buffersrc_parameters_alloc();
            if par.is_null() {
                return Err(err("av_buffersrc_parameters_alloc failed"));
            }
            let raw = f.as_ptr();
            (*par).format = (*raw).format;
            (*par).width = (*raw).width;
            (*par).height = (*raw).height;
            (*par).time_base = ffi::AVRational {
                num: 1,
                den: 1_000_000,
            };
            (*par).sample_aspect_ratio = ffi::AVRational { num: 1, den: 1 };
            (*par).color_space = (*raw).colorspace;
            (*par).color_range = (*raw).color_range;
            (*par).hw_frames_ctx = (*raw).hw_frames_ctx;
            let rc = ffi::av_buffersrc_parameters_set(g.src, par);
            ffi::av_free(par.cast());
            av_ok(rc, "av_buffersrc_parameters_set")?;
            av_ok(
                ffi::avfilter_init_str(g.src, std::ptr::null()),
                "buffer init",
            )?;
            av_ok(
                ffi::avfilter_graph_create_filter(
                    &mut g.sink,
                    ffi::avfilter_get_by_name(c"buffersink".as_ptr()),
                    c"out".as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    graph,
                ),
                "buffersink",
            )?;
            let mut outputs = ffi::avfilter_inout_alloc();
            let mut inputs = ffi::avfilter_inout_alloc();
            if outputs.is_null() || inputs.is_null() {
                ffi::avfilter_inout_free(&mut outputs);
                ffi::avfilter_inout_free(&mut inputs);
                return Err(err("avfilter_inout_alloc failed"));
            }
            (*outputs).name = ffi::av_strdup(c"in".as_ptr());
            (*outputs).filter_ctx = g.src;
            (*inputs).name = ffi::av_strdup(c"out".as_ptr());
            (*inputs).filter_ctx = g.sink;
            let chain = CString::new(chain).map_err(|_| err("bad filter chain"))?;
            let rc = ffi::avfilter_graph_parse_ptr(
                graph,
                chain.as_ptr(),
                &mut inputs,
                &mut outputs,
                std::ptr::null_mut(),
            );
            ffi::avfilter_inout_free(&mut outputs);
            ffi::avfilter_inout_free(&mut inputs);
            av_ok(rc, "avfilter_graph_parse_ptr")?;
            av_ok(
                ffi::avfilter_graph_config(graph, std::ptr::null_mut()),
                "avfilter_graph_config",
            )?;
            Ok(g)
        }
    }
}

impl Drop for HwGraph {
    fn drop(&mut self) {
        // SAFETY: the graph and its filters belong to this value.
        unsafe { ffi::avfilter_graph_free(&mut self.graph) };
    }
}

/// Converts decoded frames to packed pixels of one size.
struct Converter {
    /// Source format, size and colours, and the output size.
    key: (Pixel, u32, u32, Colours, (u32, u32)),
    ctx: scaling::Context,
    /// Output frame, reused for every run.
    dst: frame::Video,
}

impl Converter {
    /// `f` scaled down to fit `max`.
    fn run<'a>(
        slot: &'a mut Option<Converter>,
        f: &frame::Video,
        format: Pixel,
        max: (u32, u32),
    ) -> Result<&'a frame::Video, MediaError> {
        Self::run_exact(slot, f, format, fit((f.width(), f.height()), max))
    }

    /// `f` in the size `out`. A size from `fit` must not go through `fit`
    /// again: the rounding can make it smaller.
    fn run_exact<'a>(
        slot: &'a mut Option<Converter>,
        f: &frame::Video,
        format: Pixel,
        out: (u32, u32),
    ) -> Result<&'a frame::Video, MediaError> {
        let key = (f.format(), f.width(), f.height(), colours(f), out);
        if slot.as_ref().is_none_or(|c| c.key != key) {
            let mut ctx = scaling::Context::get(
                key.0,
                key.1,
                key.2,
                format,
                out.0,
                out.1,
                // Area: cheaper than bilinear for a smaller picture, and sharper.
                scaling::Flags::AREA,
            )?;
            set_colours(&mut ctx, key.3);
            let dst = frame::Video::new(format, out.0, out.1);
            *slot = Some(Converter { key, ctx, dst });
        }
        let conv = slot.as_mut().expect("converter set above");
        conv.ctx.run(f, &mut conv.dst)?;
        Ok(&conv.dst)
    }
}

/// Copy plane 0 of a packed frame into a tight buffer.
fn packed(f: &frame::Video, bytes_per_pixel: usize) -> Vec<u8> {
    let (w, h) = (f.width() as usize, f.height() as usize);
    let row = w * bytes_per_pixel;
    let stride = f.stride(0);
    let data = f.data(0);
    if stride == row {
        return data[..row * h].to_vec();
    }
    let mut out = Vec::with_capacity(row * h);
    for y in 0..h {
        out.extend_from_slice(&data[y * stride..y * stride + row]);
    }
    out
}

/// Write a PNG thumbnail of the frame at 10 % of the clip (at most 2 s in).
/// The same open of the file gives the container duration and `game` tag.
pub fn thumbnail(path: &Path, out: &Path, max: (u32, u32)) -> Thumbnail {
    init();
    let mut input = match VideoInput::open(path, 1, &[]) {
        Ok(input) => input,
        Err(e) => {
            // No video stream: the container may still know its length.
            return Thumbnail {
                duration: probe_duration(path),
                game: probe_game(path),
                made: Err(e),
            };
        }
    };
    input.skip_loop_filter();
    let game = Some(game_tag(&input.ictx));
    let length = input.duration();
    let duration = (!length.is_zero()).then_some(length);
    let at = (length / 10).min(Duration::from_secs(2));
    if !at.is_zero() {
        // A failed seek still gives the first frame.
        let _ = input.seek(at);
    }
    let mut f = frame::Video::empty();
    let mut eof = false;
    let saved = (|| {
        if !input.next_frame(&mut f, &mut eof)? {
            return Err(err(t("This file has no video frames")));
        }
        let mut conv = None;
        save_png(Converter::run(&mut conv, &f, Pixel::RGB24, max)?, out)
    })();
    Thumbnail {
        duration,
        game,
        made: saved,
    }
}

/// Save the frame of `clip` shown at `at` as `<stem>.png` next to the clip
/// (`<stem>_2.png`, ... when taken), in the size and colours of the clip.
pub fn save_frame(clip: &Path, at: Duration) -> Result<PathBuf, MediaError> {
    use ff::color::TransferCharacteristic as Trc;
    init();
    let mut input = VideoInput::open(clip, 0, &[])?;
    if !at.is_zero() {
        input.seek(at)?;
    }
    let (mut f, mut next) = (frame::Video::empty(), frame::Video::empty());
    let mut found = false;
    let mut eof = false;
    loop {
        if !input.next_frame(&mut next, &mut eof)? {
            // `at` can be the end of the clip, after the last frame.
            if found {
                break;
            }
            return Err(err(t("This file has no video frames")));
        }
        std::mem::swap(&mut f, &mut next);
        found = true;
        if input.pts(&f) + Duration::from_millis(1) >= at {
            break;
        }
    }
    if matches!(
        f.color_transfer_characteristic(),
        Trc::SMPTE2084 | Trc::ARIB_STD_B67
    ) {
        return Err(err(t(
            "Saving a frame from an HDR clip would have wrong colors.",
        )));
    }
    let rgb = to_rgb(&f)?;
    // Reserve the name, so two saves at once never write one file.
    let stem = clip.file_stem().unwrap_or_default().to_string_lossy();
    let mut n = 1;
    let out = loop {
        let out = clip.with_file_name(match n {
            1 => format!("{stem}.png"),
            n => format!("{stem}_{n}.png"),
        });
        match std::fs::File::create_new(&out) {
            Ok(_) => break out,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(MediaError(e.to_string())),
        }
    };
    if let Err(e) = save_png(&rgb, &out) {
        let _ = std::fs::remove_file(&out);
        return Err(e);
    }
    Ok(out)
}

/// `f` as RGB in its own size, with the matrix and range of the frame.
fn to_rgb(f: &frame::Video) -> Result<frame::Video, MediaError> {
    use scaling::Flags;
    let (w, h) = (f.width(), f.height());
    let mut ctx = scaling::Context::get(
        f.format(),
        w,
        h,
        Pixel::RGB24,
        w,
        h,
        Flags::BICUBIC | Flags::ACCURATE_RND | Flags::FULL_CHR_H_INT,
    )?;
    set_colours(&mut ctx, colours(f));
    let mut rgb = frame::Video::new(Pixel::RGB24, w, h);
    ctx.run(f, &mut rgb)?;
    Ok(rgb)
}

/// What one open of a clip gave.
pub struct Thumbnail {
    pub duration: Option<Duration>,
    /// `None` when the file did not open, `Some(None)` without a game tag.
    pub game: Option<Option<String>>,
    pub made: Result<(), MediaError>,
}

/// Facts about an opened video.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoInfo {
    /// The size it shows at: the width counts pixels that are not square. No
    /// rotation: the player does not turn a picture.
    pub width: u32,
    pub height: u32,
    pub duration: Duration,
    /// Average frame duration (one frame step).
    pub frame: Duration,
    /// The GPU decoder, or `None` for the CPU.
    pub hw: Option<HwDecode>,
}

/// A decoded frame, ready for GPUI.
#[derive(Clone)]
pub struct VideoFrame {
    /// The seek generation that made this frame.
    pub generation: u64,
    pub pts: Duration,
    pub picture: Arc<Picture>,
}

/// One video frame at the size on screen.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub data: PictureData,
}

pub enum PictureData {
    /// Tight BGRA rows in memory.
    Bgra(Vec<u8>),
    /// GPU frame (CUDA on Linux, D3D11VA on Windows), for `video_gpu`.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Gpu(crate::video_gpu::GpuFrame),
}

pub enum DecoderEvent {
    Opened(VideoInfo),
    Frame(VideoFrame),
    /// The last frame of `generation` was sent.
    End(u64),
    Failed(String),
}

enum Command {
    Seek {
        to: Duration,
        generation: u64,
        /// Keyframes-only fast seek during active drag scrubbing.
        scrub: bool,
    },
    /// New largest picture size in pixels. Later frames use it.
    Resize((u32, u32)),
    Stop,
}

/// Frames that the decoder can be ahead of the clock.
const QUEUE: usize = 3;

/// A decoder thread for one clip. It decodes ahead into a small queue and
/// waits when the queue is full. Drop stops the thread.
pub struct Decoder {
    commands: Sender<Command>,
    events: Option<Receiver<DecoderEvent>>,
    done: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Decoder {
    /// Start decoding `path` from 0. Frames are scaled down to fit `max`
    /// and carry `generation` until the first seek.
    pub fn open(path: PathBuf, max: (u32, u32), generation: u64) -> Self {
        let (commands, command_rx) = unbounded();
        let (event_tx, events) = bounded(QUEUE);
        let done = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let done_bg = std::sync::Arc::clone(&done);
        #[cfg(target_os = "windows")]
        if crate::video_gpu::enabled() {
            crate::video_gpu::protect_device();
        }
        let thread = std::thread::Builder::new()
            .name("nyxov-ui-decode".into())
            .spawn(move || {
                if let Err(e) = decode_loop(&path, max, generation, &command_rx, &event_tx) {
                    let _ = event_tx.send(DecoderEvent::Failed(e.0));
                }
                let (lock, cvar) = &*done_bg;
                *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                cvar.notify_all();
            })
            .ok();
        Self {
            commands,
            events: Some(events),
            done,
            thread,
        }
    }

    /// Exact seek. Frames of older generations that are still queued must be
    /// ignored by the caller.
    pub fn seek(&self, to: Duration, generation: u64) {
        let _ = self.commands.send(Command::Seek {
            to,
            generation,
            scrub: false,
        });
    }

    /// Fast keyframe-only seek for live scrubbing while dragging. Follow up
    /// with [`Self::seek`] on release for the exact frame.
    pub fn seek_scrub(&self, to: Duration, generation: u64) {
        let _ = self.commands.send(Command::Seek {
            to,
            generation,
            scrub: true,
        });
    }

    /// Scale later frames to fit `max` (the picture size on screen).
    pub fn resize(&self, max: (u32, u32)) {
        let _ = self.commands.send(Command::Resize(max));
    }

    pub fn try_next(&self) -> Option<DecoderEvent> {
        self.events.as_ref()?.try_recv().ok()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        // Disconnect the event receiver first so any blocked send in the
        // decode thread returns immediately, then wait briefly so FFmpeg/GPU
        // teardown completes before process exit without stalling on a stuck thread.
        drop(self.events.take());
        if let Some(handle) = self.thread.take() {
            let (lock, cvar) = &*self.done;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = cvar
                .wait_timeout_while(guard, Duration::from_millis(80), |finished| !*finished)
                .unwrap_or_else(|e| e.into_inner());
            if *guard {
                let _ = handle.join();
            }
        }
    }
}

/// What the loop does after a command.
enum Next {
    Continue,
    Stop,
}

/// Decoder loop state that commands change.
struct LoopState {
    generation: u64,
    skip_before: Duration,
    scrub: bool,
    eof: bool,
    max: (u32, u32),
}

fn apply(
    cmd: Command,
    input: &mut VideoInput,
    st: &mut LoopState,
    events: &Sender<DecoderEvent>,
) -> Next {
    match cmd {
        Command::Stop => Next::Stop,
        Command::Resize(max) => {
            st.max = max;
            Next::Continue
        }
        Command::Seek {
            to,
            generation,
            scrub,
        } => {
            input.set_keyframes_only(scrub);
            // A failed seek is reported; the loop stays so a later seek works.
            if let Err(e) = input.seek(to) {
                return match events.send(DecoderEvent::Failed(e.0)) {
                    Ok(()) => Next::Continue,
                    Err(_) => Next::Stop,
                };
            }
            st.generation = generation;
            st.scrub = scrub;
            st.skip_before = if scrub { Duration::ZERO } else { to };
            st.eof = false;
            Next::Continue
        }
    }
}

/// Drain all queued commands, coalescing consecutive `Command::Seek`s so
/// scrubbing jumps straight to the latest target instead of seeking through
/// every intermediate slider position.
fn drain_commands(
    commands: &Receiver<Command>,
    first: Option<Command>,
    input: &mut VideoInput,
    st: &mut LoopState,
    events: &Sender<DecoderEvent>,
) -> Next {
    let mut latest_seek = None;
    for cmd in first.into_iter().chain(commands.try_iter()) {
        match cmd {
            Command::Seek {
                to,
                generation,
                scrub,
            } => latest_seek = Some((to, generation, scrub)),
            other => {
                if let Next::Stop = apply(other, input, st, events) {
                    return Next::Stop;
                }
            }
        }
    }
    if let Some((to, generation, scrub)) = latest_seek {
        return apply(
            Command::Seek {
                to,
                generation,
                scrub,
            },
            input,
            st,
            events,
        );
    }
    Next::Continue
}

fn decode_loop(
    path: &Path,
    max: (u32, u32),
    generation: u64,
    commands: &Receiver<Command>,
    events: &Sender<DecoderEvent>,
) -> Result<(), MediaError> {
    init();
    #[cfg(target_os = "windows")]
    let hw_order = if std::env::var_os("NYXOV_HWDEC").is_none()
        && crate::video_gpu::enabled()
        && gpui_renderer_d3d11::d3d11_device().is_some()
    {
        vec![HwDecode::D3d11va, HwDecode::Cuda]
    } else {
        HwDecode::order()
    };
    #[cfg(not(target_os = "windows"))]
    let hw_order = HwDecode::order();
    let mut input = VideoInput::open(path, 0, &hw_order)?;
    let mut info = VideoInfo {
        width: input.shown_width(),
        height: input.decoder.height(),
        duration: input.duration(),
        frame: input.frame,
        hw: input.hw.map(|(api, _)| api),
    };
    let mut st = LoopState {
        generation,
        skip_before: Duration::ZERO,
        scrub: false,
        eof: false,
        max,
    };
    let mut conv = None;
    let mut gpu = GpuScale::new(info.hw);
    let mut f = frame::Video::empty();
    let mut opened = false;

    loop {
        if let Next::Stop = drain_commands(commands, None, &mut input, &mut st, events) {
            return Ok(());
        }
        let got = match input.next_frame(&mut f, &mut st.eof) {
            Ok(got) => got,
            // A GPU decoder that fails before its first frame (an
            // unsupported profile, a busy device) falls back to the CPU.
            Err(e) if input.hw.is_some() && !opened => {
                log::warn!("GPU decode failed ({e}); using the CPU");
                input = VideoInput::open(path, 0, &[])?;
                input.set_keyframes_only(st.scrub);
                info.hw = None;
                gpu = None;
                st.eof = false;
                // Keep a seek that came before the fallback. If it fails, the
                // frames before `skip_before` are still skipped.
                if !st.skip_before.is_zero()
                    && let Err(e) = input.seek(st.skip_before)
                {
                    log::warn!("seek after the CPU fallback: {}", e.0);
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        if !opened {
            // Send the facts with the first frame, so they name the decoder
            // that really works.
            opened = true;
            if events.send(DecoderEvent::Opened(info)).is_err() {
                return Ok(());
            }
        }
        if !got {
            if events.send(DecoderEvent::End(st.generation)).is_err() {
                return Ok(());
            }
            // Wait at the end for a seek or a stop, coalescing any queued seeks.
            let Ok(cmd) = commands.recv() else {
                return Ok(());
            };
            if let Next::Stop = drain_commands(commands, Some(cmd), &mut input, &mut st, events) {
                return Ok(());
            }
            continue;
        }
        let pts = input.pts(&f);
        // After a seek, frames before the target are decoded but not shown.
        // Half a frame of slack keeps the frame that is on screen at `to`.
        if pts + input.frame / 2 < st.skip_before {
            continue;
        }
        let max = st.max;
        let on_gpu = input.hw.is_some_and(|(_, format)| f.format() == format);
        #[cfg(target_os = "windows")]
        let win_gpu = if on_gpu
            && input.hw == Some((HwDecode::D3d11va, Pixel::D3D11))
            && crate::video_gpu::enabled()
            // SAFETY: `f` holds a decoded D3D11VA frame.
            && crate::video_gpu::on_our_device(unsafe { &*f.as_ptr() })
        {
            let (out_w, out_h) = fit((f.width(), f.height()), max);
            match crate::video_gpu::D3d11Frame::take(&f, out_w, out_h) {
                Ok(frame) => Some((out_w, out_h, PictureData::Gpu(frame))),
                Err(e) => {
                    crate::video_gpu::disable(&e.0);
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let win_gpu: Option<(u32, u32, PictureData)> = None;
        let scaled = win_gpu.or_else(|| {
            match gpu
                .as_mut()
                .filter(|g| on_gpu && (g.api != HwDecode::Cuda || cuda_scaler_ready()))
                .map(|g| g.run(&f, max))
            {
                Some(Ok(picture)) => Some(picture),
                Some(Err(e)) => {
                    log::warn!("GPU scaling failed ({}); using swscale", e.0);
                    gpu = None;
                    None
                }
                None => None,
            }
        });
        let (w, h, data) = match scaled {
            Some(picture) => picture,
            None => {
                let src = input.in_memory(&f)?;
                let bgra = Converter::run(&mut conv, src, Pixel::BGRA, max)?;
                (
                    bgra.width(),
                    bgra.height(),
                    PictureData::Bgra(packed(bgra, 4)),
                )
            }
        };
        let event = DecoderEvent::Frame(VideoFrame {
            generation: st.generation,
            pts,
            picture: Arc::new(Picture {
                width: w,
                height: h,
                data,
            }),
        });
        loop {
            select! {
                send(events, event) -> res => match res {
                    Ok(()) => break,
                    Err(_) => return Ok(()),
                },
                recv(commands) -> cmd => match cmd {
                    // For later frames: this one still goes out.
                    Ok(Command::Resize(max)) => st.max = max,
                    Ok(cmd) => match apply(cmd, &mut input, &mut st, events) {
                        Next::Stop => return Ok(()),
                        Next::Continue => break,
                    },
                    Err(_) => return Ok(()),
                }
            }
        }
    }
}

/// One audio track of a clip.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioTrack {
    /// Stream index in the file.
    pub stream: usize,
    /// The track title that the daemon writes ("Game", "Mic"), else
    /// "Track N".
    pub title: String,
    /// Bitrate in bit/s, if the file says.
    pub bitrate: Option<u64>,
}

/// Facts about a clip for the editor.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClipFacts {
    pub duration: Duration,
    pub audio: Vec<AudioTrack>,
    /// The chapter starts, in order: the marker key of a full recording.
    pub markers: Vec<Duration>,
}

/// Whether chats, browsers and phones play the file as it is: MP4 with H.264
/// and at most one sound track, in AAC. `false` when it does not open.
pub fn plays_everywhere(path: &Path) -> bool {
    init();
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        return false;
    }
    let Ok(ictx) = nyxov_encode::open_local(path) else {
        return false;
    };
    let ids = |kind| {
        ictx.streams()
            .map(|s| s.parameters())
            .filter(move |p| p.medium() == kind)
            .map(|p| p.id())
            .collect::<Vec<_>>()
    };
    ids(media::Type::Video) == [codec::Id::H264]
        && matches!(ids(media::Type::Audio)[..], [] | [codec::Id::AAC])
}

/// Read the audio tracks, markers and duration of a clip.
pub fn clip_facts(path: &Path) -> Result<ClipFacts, MediaError> {
    init();
    let ictx = nyxov_encode::open_local(path)?;
    let duration = Duration::from_micros(ictx.duration().max(0) as u64);
    let mut markers: Vec<Duration> = ictx
        .chapters()
        .map(|c| ts_to_duration(c.start(), 0, c.time_base()))
        .collect();
    markers.sort_unstable();
    let audio = ictx
        .streams()
        .filter(|s| s.parameters().medium() == media::Type::Audio)
        .enumerate()
        .map(|(n, s)| {
            let title = nyxov_encode::stream_title(&s.metadata())
                // Not translated: the title is also the key of the saved
                // volume and mute, and the daemon titles are English too.
                .unwrap_or_else(|| format!("Track {}", n + 1));
            // SAFETY: `codecpar` is valid while the input is open.
            let rate = unsafe { (*s.parameters().as_ptr()).bit_rate };
            AudioTrack {
                stream: s.index(),
                title,
                bitrate: u64::try_from(rate).ok().filter(|r| *r > 0),
            }
        })
        .collect();
    Ok(ClipFacts {
        duration,
        audio,
        markers,
    })
}

/// Plain-text facts about a clip for the bug report: container, size and
/// each stream with codec, colour and timing. Uses the linked FFmpeg, so
/// it works where no `ffprobe` is installed.
pub fn clip_report(path: &Path) -> String {
    init();
    // The folder and the name can tell the game or a title of the user.
    let ext = path.extension().unwrap_or("clip".as_ref());
    let mut out = format!("<save_dir>/<clip>.{}", ext.display());
    let ictx = match nyxov_encode::open_local(path) {
        Ok(i) => i,
        Err(e) => return format!("{out}\ncannot open: {e}"),
    };
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    out += &format!(
        "\ncontainer={} duration={} size={} bytes",
        ictx.format().name(),
        fmt_secs(ictx.duration() as f64 / f64::from(ffi::AV_TIME_BASE)),
        size
    );
    for s in ictx.streams() {
        let tb = f64::from(s.time_base());
        let secs =
            |ts: i64| (ts != ffi::AV_NOPTS_VALUE && tb > 0.0).then(|| fmt_secs(ts as f64 * tb));
        let p = s.parameters();
        // SAFETY: `codecpar` is valid while the input is open.
        let cp = unsafe { &*p.as_ptr() };
        let name = |ptr: *const std::ffi::c_char| {
            if ptr.is_null() {
                "unknown".to_string()
            } else {
                // SAFETY: FFmpeg returns static NUL-terminated names.
                unsafe { std::ffi::CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned()
            }
        };
        let mut line = format!(
            "stream {} {:?} codec={}",
            s.index(),
            p.medium(),
            // SAFETY: `avcodec_get_name` accepts any id.
            name(unsafe { ffi::avcodec_get_name(cp.codec_id) })
        );
        match p.medium() {
            media::Type::Video => {
                // SAFETY: the name getters accept any value.
                let (pix, prim, trc, space, range) = unsafe {
                    (
                        // The value comes from the file: only a known one
                        // becomes the enum (any other is UB as a Rust enum).
                        if (-1..ffi::AVPixelFormat::AV_PIX_FMT_NB as i32).contains(&cp.format) {
                            name(ffi::av_get_pix_fmt_name(std::mem::transmute::<
                                i32,
                                ffi::AVPixelFormat,
                            >(
                                cp.format
                            )))
                        } else {
                            format!("unknown ({})", cp.format)
                        },
                        name(ffi::av_color_primaries_name(cp.color_primaries)),
                        name(ffi::av_color_transfer_name(cp.color_trc)),
                        name(ffi::av_color_space_name(cp.color_space)),
                        name(ffi::av_color_range_name(cp.color_range)),
                    )
                };
                line += &format!(
                    " {}x{} fps={} r_fps={} pix_fmt={pix} color_primaries={prim} color_trc={trc} color_space={space} color_range={range}",
                    cp.width,
                    cp.height,
                    fmt_rate(s.avg_frame_rate()),
                    fmt_rate(s.rate()),
                );
            }
            media::Type::Audio => {
                let title = nyxov_encode::stream_title(&s.metadata()).unwrap_or_default();
                line += &format!(
                    " channels={} rate={} title={title:?}",
                    cp.ch_layout.nb_channels, cp.sample_rate
                );
            }
            _ => {}
        }
        line += &format!(
            " start={} duration={}",
            secs(s.start_time()).unwrap_or_else(|| "n/a".into()),
            secs(s.duration()).unwrap_or_else(|| "n/a".into())
        );
        out += "\n";
        out += &line;
    }
    out
}

fn fmt_secs(s: f64) -> String {
    format!("{s:.3}s")
}

/// A frame rate as a number, "0" when the file gives none.
fn fmt_rate(r: ff::Rational) -> String {
    if r.denominator() <= 0 || r.numerator() <= 0 {
        return "0".into();
    }
    let v = f64::from(r);
    if (v - v.round()).abs() < 0.005 {
        format!("{}", v.round())
    } else {
        format!("{v:.3}")
    }
}

fn ts_to_duration(ts: i64, start: i64, tb: ff::Rational) -> Duration {
    if tb.denominator() <= 0 || tb.numerator() <= 0 {
        return Duration::ZERO;
    }
    let secs = ts.saturating_sub(start).max(0) as f64 * f64::from(tb);
    Duration::try_from_secs_f64(secs).unwrap_or(Duration::ZERO)
}

/// Keyframe times of the video stream, sorted. The container index is used
/// when it has entries (Matroska cues, MP4 sample table); else the packets
/// are read. `cancel` stops a long read and gives what is known.
pub fn keyframes(path: &Path, cancel: &AtomicBool) -> Result<Vec<Duration>, MediaError> {
    init();
    let mut ictx = nyxov_encode::open_local(path)?;
    let (index, tb, start) = {
        let s = ictx
            .streams()
            .best(media::Type::Video)
            .ok_or_else(|| err(t("This file has no video")))?;
        (s.index(), s.time_base(), s.start_time().max(0))
    };
    let to_time = |ts: i64| ts_to_duration(ts, start, tb);
    let mut out = Vec::new();
    // SAFETY: the stream pointer is valid while `ictx` lives. The index
    // entries belong to the stream and stay valid until the next read.
    unsafe {
        let st = *(*ictx.as_ptr()).streams.add(index);
        let n = ffi::avformat_index_get_entries_count(st);
        for i in 0..n {
            let e = ffi::avformat_index_get_entry(st, i);
            if !e.is_null() && (*e).flags() & ffi::AVINDEX_KEYFRAME != 0 {
                out.push(to_time((*e).timestamp));
            }
        }
    }
    if out.len() < 2 {
        out.clear();
        for (s, packet) in ictx.packets() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if s.index() == index && packet.is_key() {
                out.push(to_time(packet.pts().or(packet.dts()).unwrap_or(start)));
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Write `count` PNG frames for the timeline strip, evenly over the clip
/// (the keyframe at or before the middle of each slot). `done(n, result)`
/// gets each frame as it is ready. Existing files are reused. `cancel`
/// stops the work.
pub fn strip(
    path: &Path,
    outs: &[PathBuf],
    max: (u32, u32),
    cancel: &AtomicBool,
    done: &mut dyn FnMut(usize, Result<PathBuf, MediaError>),
) -> Result<(), MediaError> {
    init();
    let mut input = VideoInput::open(path, 1, &[])?;
    input.keyframes_only();
    let duration = input.duration();
    let count = outs.len().max(1) as u32;
    let mut conv = None;
    let mut f = frame::Video::empty();
    for (n, out) in outs.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if out.exists() {
            done(n, Ok(out.clone()));
            continue;
        }
        let at = duration.mul_f64((n as f64 + 0.5) / f64::from(count));
        let result = (|| {
            input.seek(at)?;
            let mut eof = false;
            if !input.next_frame(&mut f, &mut eof)? {
                return Err(err("no frame"));
            }
            let rgb = Converter::run(&mut conv, &f, Pixel::RGB24, max)?;
            save_png(rgb, out)?;
            Ok(out.clone())
        })();
        done(n, result);
    }
    Ok(())
}

fn save_png(rgb: &frame::Video, out: &Path) -> Result<(), MediaError> {
    let image = image::RgbImage::from_raw(rgb.width(), rgb.height(), packed(rgb, 3))
        .ok_or_else(|| err("bad image buffer"))?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| MediaError(e.to_string()))?;
    }
    // A unique temp name: two jobs on the same `out` never write one file,
    // and the rename puts only a complete PNG in place.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut tmp = out.as_os_str().to_owned();
    tmp.push(format!(".{}.{n}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    // Fast deflate: a thumbnail is small either way.
    let res = std::fs::File::create(&tmp)
        .map(std::io::BufWriter::new)
        .map_err(|e| e.to_string())
        .and_then(|w| {
            let enc = image::codecs::png::PngEncoder::new_with_quality(
                w,
                image::codecs::png::CompressionType::Fast,
                image::codecs::png::FilterType::Adaptive,
            );
            image.write_with_encoder(enc).map_err(|e| e.to_string())
        })
        .map_err(MediaError)
        .map_err(|e| MediaError(e.to_string()))
        .and_then(|()| std::fs::rename(&tmp, out).map_err(|e| MediaError(e.to_string())));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The player labels the bytes with the size it asked for.
    #[test]
    fn bgra_bytes_have_the_size_that_was_asked_for() {
        init();
        let src = frame::Video::new(Pixel::YUV420P, 320, 180);
        let mut refit = 0;
        for w in 20..=320 {
            let size = fit((320, 180), (w, 180));
            refit += usize::from(fit((320, 180), size) != size);
            let bytes = to_bgra_bytes(&src, size).unwrap();
            assert_eq!(bytes.len(), (size.0 * size.1 * 4) as usize, "{size:?}");
        }
        assert!(refit > 0, "no size that a second `fit` changes");
    }

    /// A 10 fps clip of flat colours, one YUV value per frame.
    fn flat_clip(
        path: &Path,
        frames: &[[u8; 3]],
        range: ff::color::Range,
        trc: ffi::AVColorTransferCharacteristic,
    ) {
        init();
        let mut octx = ff::format::output(path).unwrap();
        let codec = ff::encoder::find_by_name("libx264").expect("libx264 encoder");
        let mut enc = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .unwrap();
        enc.set_width(1280);
        // Under 720: a lost matrix tag does not fall back to BT.709.
        enc.set_height(718);
        enc.set_format(Pixel::YUV420P);
        enc.set_time_base(ff::Rational(1, 10));
        enc.set_frame_rate(Some(ff::Rational(10, 1)));
        enc.set_colorspace(ff::color::Space::BT709);
        enc.set_color_range(range);
        enc.set_flags(codec::Flags::GLOBAL_HEADER);
        // SAFETY: a plain field of a context that is not open yet.
        unsafe { (*enc.as_mut_ptr()).color_trc = trc };
        let mut opts = ff::Dictionary::new();
        opts.set("preset", "ultrafast");
        // Not 0: NVDEC decodes no lossless H.264.
        opts.set("qp", "1");
        let mut enc = enc.open_as_with(codec, opts).unwrap();
        octx.add_stream(codec).unwrap().set_parameters(&enc);
        octx.write_header().unwrap();
        let tb = octx.stream(0).unwrap().time_base();
        let mut write = |enc: &mut ff::encoder::Video| {
            let mut packet = ff::Packet::empty();
            while enc.receive_packet(&mut packet).is_ok() {
                packet.set_stream(0);
                packet.rescale_ts(ff::Rational(1, 10), tb);
                packet.write_interleaved(&mut octx).unwrap();
            }
        };
        let mut f = frame::Video::new(Pixel::YUV420P, 1280, 718);
        for (n, yuv) in frames.iter().enumerate() {
            for (plane, value) in yuv.iter().enumerate() {
                f.data_mut(plane).fill(*value);
            }
            f.set_pts(Some(n as i64));
            enc.send_frame(&f).unwrap();
            write(&mut enc);
        }
        enc.send_eof().unwrap();
        write(&mut enc);
        octx.write_trailer().unwrap();
    }

    #[test]
    fn only_h264_in_mp4_plays_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        for (name, plays) in [("a.mp4", true), ("a.mkv", false)] {
            let path = dir.path().join(name);
            let trc = ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            flat_clip(&path, &[[80, 112, 198]], ff::color::Range::MPEG, trc);
            assert_eq!(plays_everywhere(&path), plays, "{name}");
        }
        assert!(!plays_everywhere(&dir.path().join("none.mp4")));
    }

    /// RGB 200, 40, 40 as BT.709 in both ranges. No channel clips, so a wrong
    /// range shows too.
    const RED: [(ff::color::Range, [u8; 3]); 2] = [
        (ff::color::Range::MPEG, [80, 112, 198]),
        (ff::color::Range::JPEG, [74, 110, 208]),
    ];

    fn red_clip(path: &Path, (range, yuv): (ff::color::Range, [u8; 3])) {
        let trc = ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        flat_clip(path, &[yuv; 5], range, trc);
    }

    fn assert_near(got: &[u8], want: [u8; 3], what: &str) {
        assert!(
            got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3),
            "{what}: {got:?}, want {want:?}"
        );
    }

    #[test]
    fn a_new_window_size_loses_no_frame() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("a.mkv");
        let (bt709, tv) = (
            ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709,
            ff::color::Range::MPEG,
        );
        flat_clip(&clip, &[[90, 128, 128]; 20], tv, bt709);
        let d = Decoder::open(clip, (640, 360), 0);
        // The queue is full, so the decoder waits with a frame in its hand.
        std::thread::sleep(Duration::from_millis(500));
        for w in 0..5 {
            d.resize((400 + w * 20, 360));
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut pts = Vec::new();
        for _ in 0..300 {
            match d.try_next() {
                Some(DecoderEvent::Frame(f)) => pts.push(f.pts.as_millis()),
                Some(DecoderEvent::End(_)) => break,
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        assert_eq!(pts, (0..20).map(|n| n * 100).collect::<Vec<_>>());
    }

    #[test]
    fn a_thumbnail_keeps_the_colours() {
        let dir = tempfile::tempdir().unwrap();
        for red in RED {
            let (clip, out) = (dir.path().join("a.mkv"), dir.path().join("a.png"));
            red_clip(&clip, red);
            thumbnail(&clip, &out, (384, 216)).made.unwrap();
            let png = image::open(&out).unwrap().to_rgb8();
            assert_near(
                &png.get_pixel(100, 100).0,
                [200, 40, 40],
                &format!("{red:?}"),
            );
        }
    }

    /// The first frame of `clip` through `hw` or the CPU, as the player
    /// converts it without a GPU scaler. `None` when `hw` cannot decode it.
    fn cpu_picture(
        clip: &Path,
        hw: &[HwDecode],
        conv: &mut Option<Converter>,
        max: (u32, u32),
    ) -> Option<Vec<u8>> {
        let mut input = VideoInput::open(clip, 1, hw).unwrap();
        let mut f = frame::Video::empty();
        let got = input.next_frame(&mut f, &mut false);
        let on_gpu = input.hw.is_some_and(|(_, format)| f.format() == format);
        if !hw.is_empty() && !on_gpu {
            return None;
        }
        assert!(got.unwrap());
        let src = input.in_memory(&f).unwrap();
        Some(packed(
            Converter::run(conv, src, Pixel::BGRA, max).unwrap(),
            4,
        ))
    }

    #[test]
    fn cpu_playback_keeps_the_colours() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("a.mkv");
        // One converter for every clip: it follows a change of the range.
        for max in [(1280, 718), (640, 360)] {
            let mut conv = None;
            for red in RED {
                red_clip(&clip, red);
                let bgra = cpu_picture(&clip, &[], &mut conv, max).unwrap();
                assert_near(&bgra[..3], [40, 40, 200], &format!("{red:?} {max:?}"));
            }
        }
    }

    #[test]
    fn a_frame_from_gpu_memory_keeps_the_colours() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("a.mkv");
        for api in HwDecode::order() {
            for red in RED {
                red_clip(&clip, red);
                let what = format!("{api:?} {red:?}");
                // No such GPU here: nothing to check.
                let Some(bgra) = cpu_picture(&clip, &[api], &mut None, (640, 360)) else {
                    eprintln!("{what}: skipped");
                    continue;
                };
                eprintln!("{what}: decoded on the GPU");
                assert_near(&bgra[..3], [40, 40, 200], &what);
            }
        }
    }

    #[test]
    fn save_frame_keeps_the_size_and_the_colours() {
        use ff::color::Range;
        use ffi::AVColorTransferCharacteristic::{AVCOL_TRC_BT709, AVCOL_TRC_SMPTE2084};
        let dir = tempfile::tempdir().unwrap();
        // BT.709 blue, then red, in both ranges.
        for (name, range, yuv) in [
            ("tv", Range::MPEG, [[32, 240, 118], RED[0].1]),
            ("pc", Range::JPEG, [[18, 255, 116], RED[1].1]),
        ] {
            let clip = dir.path().join(format!("{name}.mkv"));
            let frames = [yuv[0], yuv[0], yuv[0], yuv[1], yuv[1]];
            flat_clip(&clip, &frames, range, AVCOL_TRC_BT709);
            for (ms, file, want) in [
                (200, format!("{name}.png"), [0, 0, 255]),
                // The name is taken now.
                (300, format!("{name}_2.png"), [200, 40, 40]),
                // The end of the clip is after the last frame.
                (60_000, format!("{name}_3.png"), [200, 40, 40]),
            ] {
                let out = save_frame(&clip, Duration::from_millis(ms)).unwrap();
                assert_eq!(out, dir.path().join(file));
                let png = image::open(&out).unwrap().to_rgb8();
                assert_eq!(png.dimensions(), (1280, 718));
                for (x, y) in [(0, 0), (640, 359), (1279, 717)] {
                    let what = format!("{name} at {ms} ms, {x},{y}");
                    assert_near(&png.get_pixel(x, y).0, want, &what);
                }
            }
        }
        // An HDR clip gives an error and no file.
        let clip = dir.path().join("hdr.mkv");
        flat_clip(&clip, &[[63, 102, 240]], Range::MPEG, AVCOL_TRC_SMPTE2084);
        assert!(save_frame(&clip, Duration::ZERO).is_err());
        assert!(!dir.path().join("hdr.png").exists());
    }

    #[test]
    fn formats_frame_rates() {
        assert_eq!(fmt_rate(ff::Rational::new(60, 1)), "60");
        assert_eq!(fmt_rate(ff::Rational::new(60000, 1001)), "59.940");
        assert_eq!(fmt_rate(ff::Rational::new(0, 0)), "0");
        assert_eq!(fmt_secs(1.5), "1.500s");
    }

    #[test]
    fn fit_keeps_aspect_and_even_sizes() {
        assert_eq!(fit((1920, 1080), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((3840, 2160), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((1920, 1080), (160, 90)), (160, 90));
        assert_eq!(fit((1080, 1920), (160, 90)), (50, 90));
        assert_eq!(fit((1280, 720), (1920, 1080)), (1280, 720));
    }

    #[test]
    fn hw_order_follows_the_environment_value() {
        let os = if cfg!(windows) {
            HwDecode::D3d11va
        } else {
            HwDecode::Vaapi
        };
        assert_eq!(HwDecode::order_for(None), vec![HwDecode::Cuda, os]);
        assert_eq!(
            HwDecode::order_for(Some("D3D11VA")),
            vec![HwDecode::D3d11va]
        );
        assert_eq!(HwDecode::order_for(Some("none")), Vec::new());
        assert_eq!(HwDecode::order_for(Some("VAAPI")), vec![HwDecode::Vaapi]);
        assert_eq!(HwDecode::order_for(Some("cuda")), vec![HwDecode::Cuda]);
    }

    #[test]
    fn ts_to_duration_handles_malformed_time_base() {
        assert_eq!(
            ts_to_duration(100, 0, ff::Rational::new(1, 0)),
            Duration::ZERO
        );
        assert_eq!(
            ts_to_duration(100, 0, ff::Rational::new(-1, 30)),
            Duration::ZERO
        );
        assert_eq!(
            ts_to_duration(100, 0, ff::Rational::new(0, 1)),
            Duration::ZERO
        );
        assert_eq!(
            ts_to_duration(90_000, 0, ff::Rational::new(1, 90_000)),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn decoder_drop_does_not_block_on_stuck_thread() {
        let (commands, _command_rx) = unbounded();
        let (_event_tx, events) = bounded(QUEUE);
        let thread = std::thread::spawn(|| std::thread::sleep(Duration::from_secs(5)));
        let decoder = Decoder {
            commands,
            events: Some(events),
            done: std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            thread: Some(thread),
        };
        let t0 = std::time::Instant::now();
        drop(decoder);
        assert!(t0.elapsed() < Duration::from_millis(200));
    }
}
