//! Video encoder on FFmpeg `libavcodec`.

use std::sync::Arc;

use ff::format::Pixel;
use ff::software::scaling;
use ff::util::color;
use ff::{Dictionary, Rational, codec, encoder, frame};
use ffmpeg_next as ff;

use crate::backend::{Backend, Candidate, Codec, EncoderOptions, level_option, scale_rates};
use crate::frame::{EncodedPacket, PixelFormat, TIME_BASE_DEN, VideoFrame};
use crate::gpu::{self, BufRef, GpuFrame};
use crate::mux::stream_parameters;
use crate::{EncodeError, StreamParams, init};

/// The swscale context holds a raw pointer, so FFmpeg-next does not mark it `Send`.
struct Scaler {
    src: Pixel,
    src_w: u32,
    src_h: u32,
    ctx: scaling::Context,
}

// SAFETY: a `SwsContext` has no thread affinity. `Encoder` owns the scaler
// and uses it from one thread at a time (`&mut self`).
unsafe impl Send for Scaler {}

/// An open video encoder.
pub struct Encoder {
    enc: encoder::Video,
    candidate: Candidate,
    options: EncoderOptions,
    /// Encoded output dimensions.
    width: u32,
    height: u32,
    input: Pixel,
    frame_duration: i64,
    scaler: Option<Scaler>,
    params: StreamParams,
    /// AV1 without a sequence header in the extradata. The first packet
    /// sets the crop, so `stream_params` is final after the first packet.
    crop_pending: bool,
    /// `params` changed after `stream_params` was last taken.
    params_changed: bool,
    /// VA-API frames context: CPU frames go up to the GPU before encode.
    upload: Option<BufRef>,
    /// The encoder takes GPU frames (`encode_gpu`), not CPU frames.
    gpu: bool,
    /// The context of the GPU frames when the encoder opened with another one
    /// (`gpu::nvenc_open_frames`). It keeps the memory that NVENC registered,
    /// so it is dropped after `enc`.
    frames: Option<BufRef>,
}

/// Pixel format of the CPU frames for the encoder. VA-API gets them
/// uploaded into NV12 surfaces. NVENC and AMF take BGRA and convert it on
/// the GPU, so a BGRA source needs no CPU conversion. QSV takes NV12.
fn encoder_input(backend: Backend, source: PixelFormat) -> Pixel {
    match (backend, source) {
        // libx265 has no NV12 input. YUV420P works for both software encoders.
        (Backend::Software, _) => Pixel::YUV420P,
        (Backend::Nvenc | Backend::Amf, PixelFormat::Bgra) => Pixel::BGRA,
        (Backend::Nvenc | Backend::Vaapi | Backend::Amf | Backend::Qsv, _) => Pixel::NV12,
    }
}

/// `true` for packed or planar RGB formats.
fn is_rgb(p: Pixel) -> bool {
    // SAFETY: `av_pix_fmt_desc_get` returns null or a static descriptor.
    let d = unsafe { ff::ffi::av_pix_fmt_desc_get(p.into()) };
    // SAFETY: a non-null `d` is a valid static descriptor.
    !d.is_null() && unsafe { (*d).flags } & ff::ffi::AV_PIX_FMT_FLAG_RGB as u64 != 0
}

/// Colour description of a video stream: matrix, range, primaries and
/// transfer. The encoder writes it in the bitstream (VUI) and the muxer
/// copies it into the container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColorTags {
    pub(crate) space: color::Space,
    pub(crate) range: color::Range,
    pub(crate) primaries: color::Primaries,
    pub(crate) trc: color::TransferCharacteristic,
}

impl ColorTags {
    /// Tags of captured screen frames that `backend` gets as `input` (the
    /// software format of GPU frames). swscale and `scale_vaapi` convert
    /// RGB to BT.709 limited range. NVENC converts RGB input itself with the
    /// BT.601 matrix in limited range, and FFmpeg's nvenc wrapper writes
    /// matrix BT.470BG, limited range for RGB input whatever the context
    /// says, so the tags say the same.
    pub(crate) fn screen(backend: Backend, input: Pixel) -> Self {
        let space = if backend == Backend::Nvenc && is_rgb(input) {
            color::Space::BT470BG
        } else {
            color::Space::BT709
        };
        Self {
            space,
            range: color::Range::MPEG,
            primaries: color::Primaries::BT709,
            trc: color::TransferCharacteristic::BT709,
        }
    }

    /// Tags of the stream with `par`, for a re-encode that keeps the
    /// pixels' matrix. swscale turns a full-range `yuvj*` input into
    /// limited range (it knows the range from the format), so that gives
    /// limited range.
    pub(crate) fn of(par: &codec::Parameters) -> Self {
        // SAFETY: `par` holds a valid `AVCodecParameters`.
        let p = unsafe { &*par.as_ptr() };
        let yuvj = [
            ff::ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32,
            ff::ffi::AVPixelFormat::AV_PIX_FMT_YUVJ422P as i32,
            ff::ffi::AVPixelFormat::AV_PIX_FMT_YUVJ444P as i32,
        ]
        .contains(&p.format);
        Self {
            space: p.color_space.into(),
            range: if yuvj {
                color::Range::MPEG
            } else {
                p.color_range.into()
            },
            primaries: p.color_primaries.into(),
            trc: p.color_trc.into(),
        }
    }

    /// Sets the tags on an encoder that is not open yet.
    pub(crate) fn apply(self, enc: &mut encoder::video::Video) {
        enc.set_colorspace(self.space);
        enc.set_color_range(self.range);
        enc.set_color_primaries(self.primaries);
        enc.set_color_transfer_characteristic(self.trc);
    }
}

/// A swscale context from `src` to `dst`. RGB to YUV uses the BT.709
/// matrix in limited range (swscale's default is BT.601); YUV to YUV keeps
/// the matrix. Matches `ColorTags::screen`.
fn bt709_scaler(
    src: Pixel,
    (sw, sh): (u32, u32),
    dst: Pixel,
    (dw, dh): (u32, u32),
) -> Result<scaling::Context, ff::Error> {
    let mut ctx = scaling::Context::get(src, sw, sh, dst, dw, dh, scaling::Flags::BILINEAR)?;
    if !is_rgb(dst) {
        // SAFETY: `ctx` is a valid context; the coefficient table is static.
        // Ranges 0 (limited) are swscale's defaults for these formats.
        unsafe {
            let t = ff::ffi::sws_getCoefficients(ff::ffi::SWS_CS_ITU709);
            ff::ffi::sws_setColorspaceDetails(ctx.as_mut_ptr(), t, 0, t, 0, 0, 1 << 16, 1 << 16);
        }
    }
    Ok(ctx)
}

fn to_pixel(f: PixelFormat) -> Pixel {
    match f {
        PixelFormat::Nv12 => Pixel::NV12,
        PixelFormat::Bgra => Pixel::BGRA,
    }
}

/// True when `e` means the encoder is permanently absent or unsupported, as
/// opposed to a transient failure like NVENC session limit (`EINVAL`),
/// encoder busy (`EAGAIN`), or out-of-memory (`ENOMEM`).
fn is_permanent_open_error(e: &ff::Error) -> bool {
    matches!(e, ff::Error::EncoderNotFound)
        || matches!(
            e,
            ff::Error::Other { errno }
                if *errno == ff::ffi::ENOSYS || *errno == ff::ffi::ENOENT
        )
}

/// Opens one encoder. With `hw`, the encoder takes hardware frames of
/// that frames context and pixel format.
#[allow(clippy::too_many_arguments)]
fn open_one(
    c: &Candidate,
    options: &EncoderOptions,
    width: u32,
    height: u32,
    fps: u32,
    input: Pixel,
    hw: Option<(&BufRef, Pixel)>,
    tags: ColorTags,
) -> Result<encoder::Video, ff::Error> {
    let codec = encoder::find_by_name(c.encoder).ok_or(ff::Error::EncoderNotFound)?;
    let mut enc = codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()?;
    enc.set_width(width);
    enc.set_height(height);
    match hw {
        Some((frames, pixel)) => {
            enc.set_format(pixel);
            let r = frames
                .new_ref()
                .map_err(|_| ff::Error::from(ff::ffi::AVERROR(ff::ffi::ENOMEM)))?;
            // SAFETY: the context is valid and not open. It takes
            // ownership of the new reference and frees it on close.
            unsafe { (*enc.as_mut_ptr()).hw_frames_ctx = r.into_raw() };
        }
        None => {
            enc.set_format(input);
            if let Some(d) = gpu::adapter_device(c.backend) {
                // SAFETY: the context is valid and not open. It takes
                // ownership of the reference and frees it on close.
                unsafe { (*enc.as_mut_ptr()).hw_device_ctx = d.into_raw() };
            }
        }
    }
    tags.apply(&mut enc);
    enc.set_time_base(Rational(1, TIME_BASE_DEN));
    enc.set_frame_rate(Some(Rational(fps as i32, 1)));
    // SPS/PPS go to extradata. Matroska and MP4 need them there.
    // Closed GOPs: no frame refers back past a keyframe, so a clip that
    // starts at any keyframe decodes from its first frame.
    // LOOP_FILTER: AMF turns the deblocking filter off without it.
    enc.set_flags(
        codec::Flags::GLOBAL_HEADER | codec::Flags::CLOSED_GOP | codec::Flags::LOOP_FILTER,
    );
    let mut dict = Dictionary::new();
    let options = &scale_rates(options, width, height, fps);
    let level = level_option(c.encoder, options, width, height, f64::from(fps));
    for (k, v) in open_options(c.encoder, options).iter().chain(&level) {
        dict.set(k, v);
    }
    enc.open_with(dict)
}

/// The options to open `encoder` with.
///
/// libx265 ignores `AV_CODEC_FLAG_CLOSED_GOP`. For libx265, this function
/// adds `open-gop=0` to `x265-params`, and keeps the other x265 parameters.
fn open_options(encoder: &str, options: &EncoderOptions) -> Vec<(&'static str, String)> {
    let mut out = options.clone();
    if encoder == "libx265" {
        match out.iter_mut().find(|(k, _)| *k == "x265-params") {
            Some((_, v)) if !v.is_empty() => v.push_str(":open-gop=0"),
            Some((_, v)) => v.push_str("open-gop=0"),
            None => out.push(("x265-params", "open-gop=0".into())),
        }
    }
    out
}

/// Read the extradata of codec parameters. Empty when there is none.
fn extradata(par: &codec::Parameters) -> &[u8] {
    // SAFETY: `as_ptr` gives the valid `AVCodecParameters` of `par`. When
    // `extradata` is not null, it points to `extradata_size` valid bytes
    // that live as long as `par`.
    unsafe {
        let p = par.as_ptr();
        if (*p).extradata.is_null() || (*p).extradata_size <= 0 {
            &[]
        } else {
            std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize)
        }
    }
}

/// Padding `(right, bottom)` of an AV1 stream: the coded size from the
/// sequence header in `data` minus the requested size. The AV1 bitstream
/// has no crop field, so the muxer must write the crop. `None` when `data`
/// has no sequence header. A coded size below the request gives no padding.
fn av1_padding(data: &[u8], width: u32, height: u32) -> Option<(u32, u32)> {
    let (cw, ch) = crate::av1::coded_size(data)?;
    Some((cw.saturating_sub(width), ch.saturating_sub(height)))
}

/// Stream parameters of `enc` for a file whose header is written before the
/// first packet. The live [`Encoder`] can wait for the padding of AV1; here
/// a second encoder codes one frame when the extradata does not tell it.
pub(crate) fn export_parameters(
    enc: &encoder::video::Encoder,
) -> Result<codec::Parameters, EncodeError> {
    let mut params = StreamParams {
        parameters: stream_parameters(enc),
        time_base: Rational(1, TIME_BASE_DEN),
        title: None,
        encoder: None,
    };
    if params.parameters.id() == codec::Id::AV1 {
        // For VA-API FFmpeg writes the extradata, but the driver codes the
        // size.
        let known = (enc.format() != Pixel::VAAPI)
            .then(|| av1_padding(extradata(&params.parameters), enc.width(), enc.height()))
            .flatten();
        let padding = known.or_else(|| {
            first_packet_padding(enc).unwrap_or_else(|e| {
                log::warn!("the coded size of the AV1 encoder is not known: {e}");
                None
            })
        });
        if let Some((right, bottom)) = padding {
            params.set_crop(right, bottom)?;
        }
    }
    Ok(params.parameters)
}

/// The padding in the first packet of a new encoder like `enc`, from one
/// black frame.
fn first_packet_padding(enc: &encoder::video::Encoder) -> Result<Option<(u32, u32)>, EncodeError> {
    let (w, h) = (enc.width(), enc.height());
    let codec = enc.codec().ok_or(ff::Error::EncoderNotFound)?;
    let mut probe = codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()?;
    probe.set_width(w);
    probe.set_height(h);
    probe.set_format(enc.format());
    probe.set_time_base(enc.time_base());
    probe.set_frame_rate(Some(enc.frame_rate()));
    // SAFETY: `enc` is a valid context; `av_buffer_ref` takes null and
    // gives a new reference or null.
    let frames = unsafe {
        let frames = (*enc.as_ptr()).hw_frames_ctx;
        (!frames.is_null())
            .then(|| BufRef::from_raw(ff::ffi::av_buffer_ref(frames)))
            .flatten()
    };
    let mut f = frame::Video::new(
        frames.as_ref().map_or(enc.format(), gpu::sw_format_of),
        w,
        h,
    );
    for i in 0..f.planes() {
        f.data_mut(i).fill(0);
    }
    if let Some(frames) = frames {
        let hw = |e: gpu::ImportError| EncodeError::Hw(e.msg);
        f = gpu::upload(&frames, &f).map_err(hw)?;
        // SAFETY: `probe` is valid and not open. It takes ownership of the
        // new reference and frees it on close.
        unsafe { (*probe.as_mut_ptr()).hw_frames_ctx = frames.new_ref().map_err(hw)?.into_raw() };
    }
    f.set_pts(Some(0));
    let mut probe = probe.open()?;
    probe.send_frame(&f)?;
    probe.send_eof()?;
    let mut pkt = ff::Packet::empty();
    probe.receive_packet(&mut pkt)?;
    Ok(av1_padding(pkt.data().unwrap_or_default(), w, h))
}

impl Encoder {
    /// Open the first candidate that works.
    ///
    /// For each candidate, the option sets are tried in order. VA-API thus
    /// retries with its minimal set when the full set fails.
    pub fn open(
        candidates: &[Candidate],
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self, EncodeError> {
        Self::open_scaled(
            candidates,
            PixelFormat::Nv12,
            width,
            height,
            width,
            height,
            fps,
        )
    }

    /// Open the first candidate that works, scaling CPU frames from
    /// `src_width x src_height` to `out_width x out_height`. `source` is the
    /// format of the frames that `encode` will get: NVENC takes BGRA without
    /// a CPU conversion.
    pub fn open_scaled(
        candidates: &[Candidate],
        source: PixelFormat,
        src_width: u32,
        src_height: u32,
        out_width: u32,
        out_height: u32,
        fps: u32,
    ) -> Result<Self, EncodeError> {
        Self::open_inner(
            candidates, source, src_width, src_height, out_width, out_height, fps, None,
        )
    }

    /// Opens the first candidate of the backend of `first` that works. The
    /// encoder takes GPU frames of the same hardware frames context
    /// (`encode_gpu`).
    pub fn open_gpu(
        candidates: &[Candidate],
        first: &GpuFrame,
        fps: u32,
    ) -> Result<Self, EncodeError> {
        let frames = gpu::frames_of(&first.frame)
            .ok_or_else(|| EncodeError::BadFrame("GPU frame without frames context".into()))?;
        let own: Vec<Candidate> = candidates
            .iter()
            .filter(|c| c.backend == first.backend)
            .cloned()
            .collect();
        let pixel = first.frame.format();
        Self::open_inner(
            &own,
            PixelFormat::Nv12,
            first.width(),
            first.height(),
            first.width(),
            first.height(),
            fps,
            Some((&frames, pixel)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_inner(
        candidates: &[Candidate],
        source: PixelFormat,
        src_width: u32,
        src_height: u32,
        width: u32,
        height: u32,
        fps: u32,
        gpu_input: Option<(&BufRef, Pixel)>,
    ) -> Result<Self, EncodeError> {
        init()?;
        let frames = gpu_input.map(|(f, _)| f);
        let twin = frames.and_then(gpu::nvenc_open_frames);
        let gpu_input = gpu_input.map(|(f, p)| (twin.as_ref().unwrap_or(f), p));
        if src_width == 0 || src_height == 0 || width == 0 || height == 0 || fps == 0 {
            return Err(EncodeError::BadFrame("zero width, height or fps".into()));
        }
        let mut attempts = Vec::new();
        let mut all_permanent = true;
        for c in candidates {
            // CPU frames for VA-API go through an upload frames context.
            let upload = match (gpu_input, c.backend) {
                (None, Backend::Vaapi) => match gpu::vaapi_upload_frames(c.vendor, width, height) {
                    Ok(f) => Some(f),
                    Err(e) => {
                        all_permanent = false;
                        attempts.push(format!("{}: {e}", c.encoder));
                        continue;
                    }
                },
                _ => None,
            };
            let hw = gpu_input.or(upload.as_ref().map(|f| (f, Pixel::VAAPI)));
            let input = encoder_input(c.backend, source);
            // GPU frames: what the encoder sees is their software format.
            let sw = match hw {
                Some((f, _)) => gpu::sw_format_of(f),
                None => input,
            };
            let tags = ColorTags::screen(c.backend, sw);
            for options in &c.option_sets {
                match open_one(c, options, width, height, fps, input, hw, tags) {
                    Ok(enc) => {
                        let mut params = StreamParams {
                            parameters: stream_parameters(&enc),
                            time_base: Rational(1, TIME_BASE_DEN),
                            title: None,
                            encoder: Some(c.encoder.to_string()),
                        };
                        // An AV1 encoder may code more than the requested
                        // size. The extradata tells how much. Without it,
                        // the first packet does. For VA-API FFmpeg writes
                        // the extradata, but the driver codes the size.
                        let av1 = c.codec == Codec::Av1;
                        let mut crop_pending = av1;
                        if av1
                            && c.backend != Backend::Vaapi
                            && let Some((r, b)) =
                                av1_padding(extradata(&params.parameters), width, height)
                        {
                            params.set_crop(r, b)?;
                            crop_pending = false;
                        }
                        return Ok(Self {
                            enc,
                            candidate: c.clone(),
                            options: options.clone(),
                            width,
                            height,
                            input,
                            frame_duration: i64::from(TIME_BASE_DEN) / i64::from(fps),
                            scaler: None,
                            params,
                            crop_pending,
                            params_changed: false,
                            upload,
                            gpu: gpu_input.is_some(),
                            frames: match (&twin, frames) {
                                (Some(_), Some(f)) => {
                                    Some(f.new_ref().map_err(|e| EncodeError::Hw(e.msg))?)
                                }
                                _ => None,
                            },
                        });
                    }
                    Err(e) => {
                        if !is_permanent_open_error(&e) {
                            all_permanent = false;
                        }
                        attempts.push(format!("{} {:?}: {e}", c.encoder, options));
                    }
                }
            }
        }
        if !attempts.is_empty() && all_permanent {
            Err(EncodeError::EncoderUnsupported(attempts))
        } else {
            Err(EncodeError::NoEncoder(attempts))
        }
    }

    /// `true` if the encoder takes GPU frames (`encode_gpu`).
    pub fn is_gpu(&self) -> bool {
        self.gpu
    }

    /// The candidate that opened.
    pub fn candidate(&self) -> &Candidate {
        &self.candidate
    }

    /// The option set that opened.
    pub fn options(&self) -> &EncoderOptions {
        &self.options
    }

    /// Stream parameters for the muxer.
    pub fn stream_params(&self) -> &StreamParams {
        &self.params
    }

    /// The stream parameters, if they changed after the open. An AV1
    /// encoder without a sequence header in the extradata learns the crop
    /// from its first packet. Call this after each encode and give the
    /// result to the muxer in place of the first parameters. Returns `Some`
    /// once for each change.
    pub fn take_changed_params(&mut self) -> Option<StreamParams> {
        std::mem::take(&mut self.params_changed).then(|| self.params.clone())
    }

    /// Encode one GPU frame. Returns the packets the encoder has ready.
    pub fn encode_gpu(&mut self, mut f: GpuFrame) -> Result<Vec<EncodedPacket>, EncodeError> {
        if !self.gpu {
            return Err(EncodeError::BadFrame("the encoder takes CPU frames".into()));
        }
        if f.width() != self.width || f.height() != self.height {
            return Err(EncodeError::BadFrame(format!(
                "frame {}x{} does not match encoder {}x{}",
                f.width(),
                f.height(),
                self.width,
                self.height
            )));
        }
        // The encoder is bound to the frames context that it opened with.
        // An importer with a new device or format needs a new encoder.
        // SAFETY: both references belong to valid contexts.
        let same_frames = unsafe {
            gpu::same_frames(
                self.frames
                    .as_ref()
                    .map_or((*self.enc.as_ptr()).hw_frames_ctx, |f| f.as_ptr()),
                (*f.frame.as_ptr()).hw_frames_ctx,
            )
        };
        if !same_frames {
            return Err(EncodeError::BadFrame(
                "the frames context of the GPU frame changed".into(),
            ));
        }
        f.frame.set_pts(Some(f.pts_ns / 1000));
        let ten_bit =
            gpu::frames_of(&f.frame).is_some_and(|c| gpu::is_ten_bit(gpu::sw_format_of(&c).into()));
        // AV1 must know the depth of its input when it opens (not tested).
        let sent = match ten_bit && self.candidate.encoder == "av1_nvenc" {
            true => Err(ff::Error::InvalidData),
            false => self.enc.send_frame(&f.frame),
        };
        if let (Err(e), true) = (&sent, ten_bit) {
            gpu::NO_TEN_BIT.store(true, std::sync::atomic::Ordering::Relaxed);
            return Err(EncodeError::TenBit(e.to_string()));
        }
        sent?;
        self.drain()
    }

    /// Encode one frame. Returns the packets the encoder has ready.
    pub fn encode(&mut self, f: &VideoFrame<'_>) -> Result<Vec<EncodedPacket>, EncodeError> {
        self.encode_shared(f, None)
    }

    /// Like `encode`. `owner` is the buffer that holds the pixels of `f`.
    /// A BGRA frame whose plane lies inside `owner` goes to the encoder with
    /// no copy: the encoder frame holds a reference to `owner`.
    pub fn encode_shared(
        &mut self,
        f: &VideoFrame<'_>,
        owner: Option<&Arc<Vec<u8>>>,
    ) -> Result<Vec<EncodedPacket>, EncodeError> {
        if self.gpu {
            return Err(EncodeError::BadFrame("the encoder takes GPU frames".into()));
        }
        if f.width == 0 || f.height == 0 {
            return Err(EncodeError::BadFrame("zero frame dimensions".into()));
        }
        let src = match owner.and_then(|o| share_frame(f, o)) {
            Some(s) => s,
            None => fill_frame(f)?,
        };
        let mut out = if src.format() == self.input
            && f.width == self.width
            && f.height == self.height
        {
            src
        } else {
            let scaler = match &mut self.scaler {
                Some(s) if s.src == src.format() && s.src_w == f.width && s.src_h == f.height => s,
                slot => slot.insert(Scaler {
                    src: src.format(),
                    src_w: f.width,
                    src_h: f.height,
                    ctx: bt709_scaler(
                        src.format(),
                        (f.width, f.height),
                        self.input,
                        (self.width, self.height),
                    )?,
                }),
            };
            let mut dst = frame::Video::empty();
            scaler.ctx.run(&src, &mut dst)?;
            dst
        };
        if let Some(frames) = &self.upload {
            out = gpu::upload(frames, &out).map_err(|e| EncodeError::Hw(e.msg))?;
        }
        out.set_pts(Some(f.pts_ns / 1000));
        self.enc.send_frame(&out)?;
        self.drain()
    }

    /// Flush the encoder at end of stream.
    pub fn finish(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
        self.enc.send_eof()?;
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
        let mut out = Vec::new();
        let mut pkt = ff::Packet::empty();
        loop {
            match self.enc.receive_packet(&mut pkt) {
                Ok(()) => {
                    if self.crop_pending
                        && let Some((r, b)) =
                            av1_padding(pkt.data().unwrap_or_default(), self.width, self.height)
                    {
                        self.params.set_crop(r, b)?;
                        self.params_changed = true;
                        self.crop_pending = false;
                    }
                    let pts = pkt.pts().unwrap_or(0);
                    let duration = match pkt.duration() {
                        0 => self.frame_duration,
                        d => d,
                    };
                    out.push(EncodedPacket {
                        stream_index: 0,
                        data: Arc::from(pkt.data().unwrap_or_default()),
                        pts,
                        dts: pkt.dts().unwrap_or(pts),
                        duration,
                        keyframe: pkt.is_key(),
                    });
                }
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => break,
                Err(ff::Error::Eof) => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(out)
    }
}

/// Frees the reference to the pixel buffer when FFmpeg drops the frame.
unsafe extern "C" fn release_shared(opaque: *mut std::ffi::c_void, _data: *mut u8) {
    // SAFETY: `opaque` is the `Box<Arc<Vec<u8>>>` that `share_frame` made.
    drop(unsafe { Box::from_raw(opaque.cast::<Arc<Vec<u8>>>()) });
}

/// Wrap a BGRA plane of `owner` in an FFmpeg frame with no copy. Returns
/// `None` when the frame is not BGRA or the plane is not inside `owner`:
/// the caller then copies the pixels with `fill_frame`.
fn share_frame(f: &VideoFrame<'_>, owner: &Arc<Vec<u8>>) -> Option<frame::Video> {
    let [plane] = f.planes.as_slice() else {
        return None;
    };
    let (w, h) = (f.width as usize, f.height as usize);
    if f.format != PixelFormat::Bgra || h == 0 || plane.stride < w * 4 {
        return None;
    }
    let len = plane.stride.checked_mul(h - 1)?.checked_add(w * 4)?;
    let stride = i32::try_from(plane.stride).ok()?;
    let start = plane.data.as_ptr() as usize;
    let base = owner.as_ptr() as usize;
    if plane.data.len() < len || start < base || start.checked_add(len)? > base + owner.len() {
        return None;
    }
    let mut out = frame::Video::empty();
    let opaque = Box::into_raw(Box::new(Arc::clone(owner)));
    // SAFETY: the buffer covers `len` bytes inside `owner`. The new frame
    // owns a reference to `owner`, so the bytes live until the last frame
    // reference drops. The buffer is read-only, so FFmpeg never writes it.
    // `release_shared` frees `opaque` once.
    unsafe {
        let buf = ff::ffi::av_buffer_create(
            plane.data.as_ptr().cast_mut(),
            len,
            Some(release_shared),
            opaque.cast(),
            ff::ffi::AV_BUFFER_FLAG_READONLY,
        );
        if buf.is_null() {
            drop(Box::from_raw(opaque));
            return None;
        }
        let raw = out.as_mut_ptr();
        (*raw).buf[0] = buf;
        (*raw).data[0] = plane.data.as_ptr().cast_mut();
        (*raw).linesize[0] = stride;
        (*raw).width = f.width as i32;
        (*raw).height = f.height as i32;
        (*raw).format = ff::ffi::AVPixelFormat::AV_PIX_FMT_BGRA as i32;
    }
    Some(out)
}

/// Copy a CPU frame into an FFmpeg frame. Checks plane count and sizes.
fn fill_frame(f: &VideoFrame<'_>) -> Result<frame::Video, EncodeError> {
    let (w, h) = (f.width as usize, f.height as usize);
    // (row bytes, rows) for each plane.
    let layout: Vec<(usize, usize)> = match f.format {
        PixelFormat::Nv12 => vec![(w, h), (w.div_ceil(2) * 2, h.div_ceil(2))],
        PixelFormat::Bgra => vec![(w * 4, h)],
    };
    if f.planes.len() != layout.len() {
        return Err(EncodeError::BadFrame(format!(
            "{:?} needs {} planes, got {}",
            f.format,
            layout.len(),
            f.planes.len()
        )));
    }
    let mut out = frame::Video::new(to_pixel(f.format), f.width, f.height);
    for (i, (plane, &(row, rows))) in f.planes.iter().zip(&layout).enumerate() {
        let need = plane
            .stride
            .checked_mul(rows.saturating_sub(1))
            .and_then(|n| n.checked_add(row));
        if plane.stride < row || need.is_none_or(|n| plane.data.len() < n) {
            return Err(EncodeError::BadFrame(format!("plane {i} is too small")));
        }
        let dst_stride = out.stride(i);
        let dst = out.data_mut(i);
        for y in 0..rows {
            let s = &plane.data[y * plane.stride..y * plane.stride + row];
            dst[y * dst_stride..y * dst_stride + row].copy_from_slice(s);
        }
    }
    Ok(out)
}

/// The static name of the option `key` of `encoder` (its private
/// options or the generic codec options), or `None` when it has none.
fn option_name(encoder: &str, key: &str) -> Option<&'static str> {
    let codec = encoder::find_by_name(encoder)?;
    let key = std::ffi::CString::new(key).ok()?;
    // SAFETY: `codec` is a static `AVCodec`; its `priv_class` and the
    // generic codec class are static or null. With SEARCH_FAKE_OBJ,
    // `av_opt_find` takes a pointer to a class pointer and only reads it.
    // A found option and its name are static FFmpeg tables.
    unsafe {
        let classes = [(*codec.as_ptr()).priv_class, ff::ffi::avcodec_get_class()];
        classes.iter().filter(|c| !c.is_null()).find_map(|class| {
            let opt = ff::ffi::av_opt_find(
                (class as *const *const ff::ffi::AVClass).cast_mut().cast(),
                key.as_ptr(),
                std::ptr::null(),
                0,
                ff::ffi::AV_OPT_SEARCH_FAKE_OBJ as _,
            );
            if opt.is_null() {
                None
            } else {
                std::ffi::CStr::from_ptr((*opt).name).to_str().ok()
            }
        })
    }
}

/// `NYXOV_NVENC="key=value,..."` (a debug switch): adds or replaces
/// options of the NVENC candidates, after the profile options. A key that
/// is no option of the encoder is left out with a warning. An option value
/// that NVENC refuses fails the open of that candidate.
pub fn apply_nvenc_overrides(candidates: &mut [Candidate], spec: &str) {
    let pairs = nyxov_core::debug::parse_kv(spec);
    for c in candidates
        .iter_mut()
        .filter(|c| c.backend == Backend::Nvenc)
    {
        let mut applied = Vec::new();
        for (k, v) in &pairs {
            let Some(key) = option_name(c.encoder, k) else {
                log::warn!("NYXOV_NVENC: {} has no option '{k}'; ignored", c.encoder);
                continue;
            };
            for set in &mut c.option_sets {
                match set.iter_mut().find(|(n, _)| *n == key) {
                    Some((_, old)) => old.clone_from(v),
                    None => set.push((key, v.clone())),
                }
            }
            applied.push(format!("{key}={v}"));
        }
        log::info!("NYXOV_NVENC: {}: {}", c.encoder, applied.join(","));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_names_come_from_the_encoder_and_the_codec_class() {
        assert_eq!(option_name("libx264", "preset"), Some("preset"));
        assert_eq!(option_name("libx264", "bf"), Some("bf"));
        assert_eq!(option_name("libx264", "no-such-option"), None);
        assert_eq!(option_name("no-such-encoder", "bf"), None);
    }

    #[test]
    fn libx265_gets_closed_gop_param() {
        let o: EncoderOptions = vec![("preset", "ultrafast".into())];
        let got = open_options("libx265", &o);
        assert!(got.contains(&("x265-params", "open-gop=0".into())));
        assert!(got.contains(&("preset", "ultrafast".into())));

        let o: EncoderOptions = vec![("x265-params", "log-level=error".into())];
        assert_eq!(
            open_options("libx265", &o),
            vec![("x265-params", "log-level=error:open-gop=0".to_string())]
        );
    }

    /// Encode one frame with a software AV1 encoder. Returns the extradata
    /// and the first packet. `None` when no AV1 encoder is installed.
    fn av1_stream(w: u32, h: u32) -> Option<(Vec<u8>, Vec<u8>)> {
        use crate::backend::EncoderOptions;
        init().unwrap();
        let name = ["libsvtav1", "libaom-av1"]
            .into_iter()
            .find(|n| encoder::find_by_name(n).is_some())?;
        let c = Candidate {
            encoder: if name == "libsvtav1" {
                "libsvtav1"
            } else {
                "libaom-av1"
            },
            backend: Backend::Software,
            codec: Codec::Av1,
            vendor: nyxov_core::Vendor::Nvidia,
            option_sets: vec![],
        };
        let opts: EncoderOptions = if name == "libsvtav1" {
            vec![("preset", "12".into())]
        } else {
            vec![("cpu-used", "8".into())]
        };
        let tags = ColorTags::screen(Backend::Software, Pixel::YUV420P);
        let mut enc = open_one(&c, &opts, w, h, 30, Pixel::YUV420P, None, tags).unwrap();
        let par = codec::Parameters::from(&enc);
        let extra = extradata(&par).to_vec();
        let mut f = frame::Video::new(Pixel::YUV420P, w, h);
        for p in 0..3 {
            f.data_mut(p).fill(90);
        }
        let mut first = Vec::new();
        let mut pkt = ff::Packet::empty();
        for i in 0..4 {
            f.set_pts(Some(i * 33_333));
            enc.send_frame(&f).unwrap();
            if first.is_empty() && enc.receive_packet(&mut pkt).is_ok() {
                first = pkt.data().unwrap().to_vec();
            }
        }
        enc.send_eof().unwrap();
        while first.is_empty() && enc.receive_packet(&mut pkt).is_ok() {
            first = pkt.data().unwrap().to_vec();
        }
        Some((extra, first))
    }

    #[test]
    fn av1_padding_comes_from_the_sequence_header() {
        for (w, h) in [(1920, 1088), (1280, 720), (640, 360)] {
            let Some((extra, packet)) = av1_stream(w, h) else {
                return;
            };
            // The extradata or the first packet holds the header.
            let data = if crate::av1::coded_size(&extra).is_some() {
                extra
            } else {
                packet
            };
            assert_eq!(crate::av1::coded_size(&data), Some((w, h)), "{w}x{h}");
            // Same size as requested: no crop.
            assert_eq!(av1_padding(&data, w, h), Some((0, 0)));
        }
        // A request of 1920x1080 with a 1920x1088 coded picture.
        let Some((extra, packet)) = av1_stream(1920, 1088) else {
            return;
        };
        let data = if extra.is_empty() { packet } else { extra };
        assert_eq!(av1_padding(&data, 1920, 1080), Some((0, 8)));
        assert_eq!(av1_padding(&data, 1900, 1080), Some((20, 8)));
        assert_eq!(av1_padding(&[], 1920, 1080), None);
    }

    #[test]
    fn an_export_learns_the_av1_crop_before_the_header() {
        init().unwrap();
        let Some(codec) = encoder::find_by_name("libsvtav1") else {
            return;
        };
        let mut enc = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .unwrap();
        enc.set_width(640);
        enc.set_height(368);
        enc.set_format(Pixel::YUV420P);
        enc.set_time_base(Rational(1, 30));
        enc.set_frame_rate(Some(Rational(30, 1)));
        enc.set_flags(codec::Flags::GLOBAL_HEADER);
        let mut enc = enc.open().unwrap();
        assert_eq!(first_packet_padding(&enc).unwrap(), Some((0, 0)));
        // Stands in for an encoder that codes 368 rows for 360.
        // SAFETY: a valid context; nothing encodes with it after this.
        unsafe { (*enc.as_mut_ptr()).height = 360 };
        let par = export_parameters(&enc).unwrap();
        // SAFETY: `par` holds valid `AVCodecParameters`.
        assert_eq!(unsafe { (*par.as_ptr()).height }, 368);
        let crop = crate::shrink::Crop::from_parameters(&par);
        assert_eq!(crop.apply_to(640, 368), Some((640, 360)));
    }

    #[test]
    fn other_encoders_unchanged() {
        let o: EncoderOptions = vec![("preset", "ultrafast".into())];
        assert_eq!(open_options("libx264", &o), o);
        assert_eq!(open_options("hevc_nvenc", &o), o);
    }

    #[test]
    fn open_scaled_downscales_cpu_frames() {
        let c = Candidate {
            encoder: "libx264",
            backend: Backend::Software,
            codec: Codec::H264,
            vendor: nyxov_core::Vendor::Nvidia,
            option_sets: vec![vec![("preset", "ultrafast".into()), ("crf", "28".into())]],
        };
        let mut enc = Encoder::open_scaled(&[c], PixelFormat::Bgra, 640, 360, 320, 180, 30)
            .expect("libx264 opens");
        // SAFETY: `parameters` holds a valid `AVCodecParameters`.
        let (out_w, out_h) = unsafe {
            let par = enc.stream_params().parameters.as_ptr();
            ((*par).width as u32, (*par).height as u32)
        };
        assert_eq!((out_w, out_h), (320, 180));

        let bgra = vec![128u8; 640 * 360 * 4];
        let mut packets = Vec::new();
        for i in 0..4i64 {
            let vf = VideoFrame {
                width: 640,
                height: 360,
                format: PixelFormat::Bgra,
                planes: vec![crate::frame::Plane {
                    data: &bgra,
                    stride: 640 * 4,
                }],
                pts_ns: i * 33_333_333,
            };
            packets.extend(enc.encode(&vf).expect("encode"));
        }
        packets.extend(enc.finish().expect("finish"));
        assert!(!packets.is_empty());
    }

    #[test]
    fn screen_tags_follow_the_converter() {
        let t = ColorTags::screen(Backend::Software, Pixel::YUV420P);
        assert_eq!(t.space, color::Space::BT709);
        assert_eq!(t.range, color::Range::MPEG);
        assert_eq!(t.primaries, color::Primaries::BT709);
        assert_eq!(t.trc, color::TransferCharacteristic::BT709);
        // NVENC converts RGB itself with the BT.601 matrix.
        for p in [Pixel::BGRA, Pixel::RGBZ, Pixel::BGRZ] {
            assert_eq!(
                ColorTags::screen(Backend::Nvenc, p).space,
                color::Space::BT470BG
            );
        }
        assert_eq!(
            ColorTags::screen(Backend::Nvenc, Pixel::NV12).space,
            color::Space::BT709
        );
        assert_eq!(
            ColorTags::screen(Backend::Vaapi, Pixel::NV12).space,
            color::Space::BT709
        );
    }

    #[test]
    fn source_tags_carry_over() {
        use ff::ffi::{
            AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
        };
        let mut par = codec::Parameters::new();
        // SAFETY: `par` holds a valid `AVCodecParameters`; no other
        // reference to it is alive while the fields are set.
        unsafe {
            let p = par.as_mut_ptr();
            (*p).format = ff::ffi::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
            (*p).color_space = AVColorSpace::AVCOL_SPC_SMPTE170M;
            (*p).color_range = AVColorRange::AVCOL_RANGE_JPEG;
            (*p).color_primaries = AVColorPrimaries::AVCOL_PRI_BT470BG;
            (*p).color_trc = AVColorTransferCharacteristic::AVCOL_TRC_SMPTE170M;
        }
        let t = ColorTags::of(&par);
        assert_eq!(t.space, color::Space::SMPTE170M);
        assert_eq!(t.range, color::Range::JPEG);
        assert_eq!(t.primaries, color::Primaries::BT470BG);
        assert_eq!(t.trc, color::TransferCharacteristic::SMPTE170M);
        // swscale turns yuvj into limited range.
        // SAFETY: as above.
        unsafe { (*par.as_mut_ptr()).format = ff::ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32 };
        assert_eq!(ColorTags::of(&par).range, color::Range::MPEG);
    }

    #[test]
    fn rgb_converts_with_bt709() {
        init().unwrap();
        // Pure red, 16x16 BGRA.
        let mut src = frame::Video::new(Pixel::BGRA, 16, 16);
        let stride = src.stride(0);
        for row in src.data_mut(0).chunks_mut(stride) {
            for px in row[..16 * 4].chunks_mut(4) {
                px.copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let mut s = bt709_scaler(Pixel::BGRA, (16, 16), Pixel::NV12, (16, 16)).unwrap();
        let mut dst = frame::Video::empty();
        s.run(&src, &mut dst).unwrap();
        // BT.709 limited: Y = 16 + 219 * 0.2126 = 62.6. BT.601 gives 81.5.
        let y = dst.data(0)[0];
        assert!((62..=64).contains(&y), "Y of red = {y}");
    }

    #[test]
    fn encoder_carries_the_tags() {
        let c = Candidate {
            encoder: "libx264",
            backend: Backend::Software,
            codec: Codec::H264,
            vendor: nyxov_core::Vendor::Nvidia,
            option_sets: vec![vec![("preset", "ultrafast".into())]],
        };
        let enc = Encoder::open_scaled(&[c], PixelFormat::Bgra, 64, 64, 64, 64, 30)
            .expect("libx264 opens");
        // SAFETY: `parameters` holds a valid `AVCodecParameters`.
        let p = unsafe { &*enc.stream_params().parameters.as_ptr() };
        assert_eq!(color::Space::from(p.color_space), color::Space::BT709);
        assert_eq!(color::Range::from(p.color_range), color::Range::MPEG);
        assert_eq!(
            color::Primaries::from(p.color_primaries),
            color::Primaries::BT709
        );
        assert_eq!(
            color::TransferCharacteristic::from(p.color_trc),
            color::TransferCharacteristic::BT709
        );
    }

    #[test]
    fn encoders_open_with_the_deblocking_filter() {
        init().unwrap();
        let c = Candidate {
            encoder: "libx264",
            backend: Backend::Software,
            codec: Codec::H264,
            vendor: nyxov_core::Vendor::Nvidia,
            option_sets: vec![],
        };
        let o: EncoderOptions = vec![("preset", "ultrafast".into())];
        let fmt = Pixel::YUV420P;
        let tags = ColorTags::screen(c.backend, fmt);
        let live = open_one(&c, &o, 64, 64, 30, fmt, None, tags).unwrap();
        let fps = Rational(30, 1);
        let shrink =
            crate::shrink::encoders::open_video(&c, &o, 64, 64, fps, fmt, None, tags).unwrap();
        for enc in [live, shrink] {
            // SAFETY: `enc` is a valid open context.
            let flags = unsafe { (*enc.as_ptr()).flags } as u32;
            assert_ne!(flags & codec::Flags::LOOP_FILTER.bits(), 0);
        }
    }

    #[test]
    fn encoder_scales_resized_cpu_frames() {
        let c = Candidate {
            encoder: "libx264",
            backend: Backend::Software,
            codec: Codec::H264,
            vendor: nyxov_core::Vendor::Nvidia,
            option_sets: vec![vec![
                ("preset", "ultrafast".into()),
                ("tune", "zerolatency".into()),
            ]],
        };
        let mut enc = Encoder::open_scaled(&[c], PixelFormat::Bgra, 64, 64, 64, 64, 30)
            .expect("libx264 opens");
        let small = vec![0u8; 64 * 64 * 4];
        let f1 = VideoFrame {
            width: 64,
            height: 64,
            format: PixelFormat::Bgra,
            pts_ns: 0,
            planes: vec![crate::frame::Plane {
                data: &small,
                stride: 64 * 4,
            }],
        };
        enc.encode(&f1).expect("64x64 encodes");
        let resized = vec![0u8; 96 * 48 * 4];
        let f2 = VideoFrame {
            width: 96,
            height: 48,
            format: PixelFormat::Bgra,
            pts_ns: 33_333_333,
            planes: vec![crate::frame::Plane {
                data: &resized,
                stride: 96 * 4,
            }],
        };
        enc.encode(&f2)
            .expect("resized 96x48 scales into 64x64 encoder without BadFrame");
        enc.finish().expect("finish succeeds");
    }
}
