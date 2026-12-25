//! The input probe, the frame crop and `VideoPipe` (decode, filter, encode).

use super::*;

/// Facts about the input from one demux scan.
pub(super) struct Probe {
    pub(super) duration_s: f64,
    /// Start of the earliest stream, in ns. Output times start at 0.
    pub(super) origin_ns: i64,
    pub(super) video: usize,
    pub(super) fps: Rational,
    /// Padding the container marks on the coded video picture.
    pub(super) crop: Crop,
    pub(super) audio: Vec<usize>,
}

pub(crate) const NS: Rational = Rational(1, 1_000_000_000);

/// Pixels to cut from the coded picture: the container frame cropping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Crop {
    top: u32,
    bottom: u32,
    left: u32,
    right: u32,
}

impl Crop {
    /// Read the frame-cropping side data of stream parameters.
    pub(crate) fn from_parameters(par: &codec::Parameters) -> Self {
        use ff::ffi::AVPacketSideDataType::AV_PKT_DATA_FRAME_CROPPING;
        // SAFETY: `as_ptr` gives the valid `AVCodecParameters` of `par`.
        // `coded_side_data` points to `nb_coded_side_data` entries, and each
        // `data` points to `size` valid bytes.
        unsafe {
            let p = par.as_ptr();
            if (*p).coded_side_data.is_null() {
                return Self::default();
            }
            let list = std::slice::from_raw_parts(
                (*p).coded_side_data,
                usize::try_from((*p).nb_coded_side_data).unwrap_or(0),
            );
            for sd in list {
                if sd.type_ == AV_PKT_DATA_FRAME_CROPPING && sd.size >= 16 && !sd.data.is_null() {
                    let d = std::slice::from_raw_parts(sd.data, 16);
                    let n = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
                    // Layout: top, bottom, left, right.
                    return Self {
                        top: n(0),
                        bottom: n(4),
                        left: n(8),
                        right: n(12),
                    };
                }
            }
        }
        Self::default()
    }

    fn is_none(self) -> bool {
        self == Self::default()
    }

    /// Size left after the crop, or `None` when nothing is left.
    pub(crate) fn apply_to(self, width: u32, height: u32) -> Option<(u32, u32)> {
        let w = width.checked_sub(self.left.checked_add(self.right)?)?;
        let h = height.checked_sub(self.top.checked_add(self.bottom)?)?;
        (w > 0 && h > 0).then_some((w, h))
    }
}

/// The frame rate of a video stream. A stream with no rate gets 30 fps.
pub(crate) fn stream_fps(st: &format::stream::Stream<'_>) -> Rational {
    let positive = |f: Rational| f.numerator() > 0 && f.denominator() > 0;
    [st.avg_frame_rate(), st.rate()]
        .into_iter()
        .find(|f| positive(*f))
        .unwrap_or(Rational(30, 1))
}

pub(super) fn scan(input: &Path) -> Result<Probe, ShrinkError> {
    let mut ictx = crate::open_local(input)?;
    let video = ictx
        .streams()
        .best(media::Type::Video)
        .ok_or_else(|| ShrinkError::BadInput("no video stream".into()))?;
    let crop = Crop::from_parameters(&video.parameters());
    let (video_idx, fps) = (video.index(), stream_fps(&video));
    let tbs: Vec<Rational> = ictx.streams().map(|s| s.time_base()).collect();
    let audio: Vec<usize> = ictx
        .streams()
        .filter(|s| s.parameters().medium() == media::Type::Audio)
        .map(|s| s.index())
        .collect();
    let container_us = ictx.duration();
    let mut first = i64::MAX;
    let mut last = i64::MIN;
    for (s, pkt) in ictx.packets() {
        let i = s.index();
        if i != video_idx && !audio.contains(&i) {
            continue;
        }
        if let Some(p) = pkt.pts().or(pkt.dts()) {
            let start = p.rescale(tbs[i], NS);
            // Audio before 0 is encoder priming: the decoder drops it.
            first = first.min(if i == video_idx { start } else { start.max(0) });
            last = last.max(start + pkt.duration().max(0).rescale(tbs[i], NS));
        }
    }
    let origin_ns = if first == i64::MAX {
        0
    } else {
        first.min(0).max(first)
    };
    let span_s = if last > first {
        (last - first) as f64 / 1e9
    } else {
        0.0
    };
    let duration_s = if container_us > 0 {
        container_us as f64 / 1e6
    } else {
        span_s
    };
    if duration_s <= 0.0 {
        return Err(ShrinkError::BadInput("no duration".into()));
    }
    Ok(Probe {
        duration_s,
        origin_ns,
        video: video_idx,
        fps,
        crop,
        audio,
    })
}

/// The decoder wants more packets, or it is at its end.
pub(crate) fn again(e: &ff::Error) -> bool {
    matches!(e, ff::Error::Other { errno } if *errno == ff::util::error::EAGAIN)
        || matches!(e, ff::Error::Eof)
}

/// Output file with its stream time bases (known after the header).
pub(crate) struct Out {
    pub(crate) octx: format::context::Output,
    pub(crate) tb: Vec<Rational>,
}

impl Out {
    /// Write a packet of the mix to output stream `index`. The encoder
    /// priming comes before the first sample, so its time can be negative.
    /// The muxer needs that time to mark the priming (MP4 edit list,
    /// Matroska `CodecDelay`).
    pub(crate) fn write_audio(&mut self, index: usize, p: &EncodedPacket) -> Result<(), ff::Error> {
        let mut pkt = ff::Packet::copy(&p.data);
        pkt.set_pts(Some(p.pts));
        pkt.set_dts(Some(p.dts));
        pkt.set_duration(p.duration.max(0));
        if p.keyframe {
            pkt.set_flags(ff::packet::Flags::KEY);
        }
        pkt.set_stream(index);
        pkt.rescale_ts(Rational(1, TIME_BASE_DEN), self.tb[index]);
        pkt.write_interleaved(&mut self.octx)
    }
}

/// Where the frames of `VideoPipe` go.
pub(crate) enum Sink {
    Encoder(encoder::Video),
    /// RGBA frames, no output stream.
    Gif(Box<GifSink>),
}

impl Sink {
    fn size(&self) -> (u32, u32) {
        match self {
            Self::Encoder(e) => (e.width(), e.height()),
            Self::Gif(g) => (g.width, g.height),
        }
    }

    fn encoder(&self) -> Option<&encoder::Video> {
        match self {
            Self::Encoder(e) => Some(e),
            Self::Gif(_) => None,
        }
    }

    /// Whether a frame at `pts` is needed.
    fn wants(&self, pts: i64) -> bool {
        match self {
            Self::Encoder(_) => true,
            Self::Gif(g) => g.wants(pts),
        }
    }

    fn push(&mut self, f: &frame::Video) -> Result<(), EncodeError> {
        match self {
            Self::Encoder(e) => Ok(e.send_frame(f)?),
            Self::Gif(g) => g.push(f),
        }
    }

    fn finish(&mut self) -> Result<(), EncodeError> {
        match self {
            Self::Encoder(e) => Ok(e.send_eof()?),
            Self::Gif(g) => g.finish(),
        }
    }
}

/// Video: decoder, scaler, optional VA-API uploader and encoder.
pub(crate) struct VideoPipe<'a> {
    dec: decoder::Video,
    /// Active hardware decoder API and surface pixel format, if any.
    hw: Option<(crate::hwdec::HwDecode, Pixel)>,
    /// Reusable CPU frame for `av_hwframe_transfer_data`.
    download: frame::Video,
    sink: Sink,
    /// VA-API frames context for CPU-frame upload when encoding with VA-API.
    upload: Option<&'a BufRef>,
    /// The scaler and the input (format, width, height) it was built for.
    scaler: Option<((Pixel, u32, u32), scaling::Context)>,
    in_tb: Rational,
    origin_pts: i64,
    width: u32,
    height: u32,
    fmt: Pixel,
    /// Container crop and the coded size it applies to.
    crop: Crop,
    coded: (u32, u32),
    /// Time of the last frame in ns, for progress.
    pub(crate) last_ns: i64,
    /// Frames outside `[from, to)` ns of the output timeline are dropped.
    /// A trim sets it: the decoder starts at a keyframe before the start.
    window_ns: Option<(i64, i64)>,
    /// The last frame before the window start. It is on screen at the
    /// start, so it opens the window at time 0 when no frame starts there.
    held: Option<frame::Video>,
    /// Index of the video stream in the output file.
    out_index: usize,
    /// Offset added to output timestamps for multi-segment concatenation.
    out_offset_ns: i64,
    /// Last PTS sent to `sink` (in `ENC_TB`), ensuring strictly increasing input PTS.
    last_in_pts: Option<i64>,
    /// Last written output DTS in `o.tb` units for monotonic clamping.
    last_dts: Option<i64>,
    /// Optional video effects (censors, crop, speed). Empty: zero overhead.
    effects: VideoEffects,
    /// Cached scaler from decoded pixel format to RGBA for effect processing.
    fx_to_rgba: Option<((Pixel, u32, u32), scaling::Context)>,
    /// Reusable buffer for cropped RGBA rows.
    fx_crop_buf: Vec<u8>,
}

impl<'a> VideoPipe<'a> {
    /// A pipe from the decoder of `vst` into `sink`. Output times start at
    /// `origin_ns` of the input clock. `fmt` is the pixel format that the
    /// encoder takes (or the software format of the VA-API frames).
    /// `out_index` is the output stream of the video.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open(
        vst: &format::stream::Stream<'_>,
        sink: Sink,
        upload: Option<&'a BufRef>,
        fmt: Pixel,
        crop: Crop,
        origin_ns: i64,
        window_ns: Option<(i64, i64)>,
        out_index: usize,
    ) -> Result<Self, EncodeError> {
        let (dec, hw) = crate::hwdec::open_video_decoder(
            vst,
            &crate::hwdec::HwDecode::order(),
            sink.encoder(),
        )?;
        let coded = (dec.width(), dec.height());
        let (width, height) = sink.size();
        Ok(Self {
            dec,
            hw,
            download: frame::Video::empty(),
            sink,
            upload,
            scaler: None,
            in_tb: vst.time_base(),
            origin_pts: origin_ns.rescale(NS, vst.time_base()),
            width,
            height,
            fmt,
            crop,
            coded,
            last_ns: 0,
            window_ns,
            held: None,
            out_index,
            out_offset_ns: 0,
            last_in_pts: None,
            last_dts: None,
            effects: VideoEffects::default(),
            fx_to_rgba: None,
            fx_crop_buf: Vec::new(),
        })
    }

    /// Attach video effects (censors, crop, speed) to this pipe.
    pub(crate) fn set_effects(&mut self, effects: VideoEffects) {
        self.effects = effects;
    }

    /// Start a new input segment `[from_ns, to_ns)` placed at `out_offset_ns`
    /// on the output timeline. Reopens the decoder cleanly while keeping the
    /// encoder, scaler, and output stream continuous.
    pub(crate) fn begin_segment(
        &mut self,
        vst: &format::stream::Stream<'_>,
        from_ns: i64,
        to_ns: i64,
        out_offset_ns: i64,
    ) -> Result<(), EncodeError> {
        let (dec, hw) = crate::hwdec::open_video_decoder(
            vst,
            &crate::hwdec::HwDecode::order(),
            self.sink.encoder(),
        )?;
        self.dec = dec;
        self.hw = hw;
        self.in_tb = vst.time_base();
        self.origin_pts = from_ns.rescale(NS, vst.time_base());
        self.window_ns = Some((0, to_ns - from_ns));
        self.out_offset_ns = out_offset_ns;
        self.held = None;
        self.last_ns = 0;
        Ok(())
    }

    /// Flush the decoder at the end of a segment without closing the encoder.
    pub(crate) fn end_segment(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        self.dec.send_eof()?;
        self.drain_dec(out)?;
        self.flush_held(out)
    }

    /// Flush the encoder after all segments have been ended with `end_segment`.
    pub(crate) fn finish_encoder(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        self.sink.finish()?;
        self.drain_enc(out)
    }

    pub(crate) fn send(
        &mut self,
        pkt: &ff::Packet,
        out: &mut Option<Out>,
    ) -> Result<(), EncodeError> {
        self.dec.send_packet(pkt)?;
        self.drain_dec(out)
    }

    pub(crate) fn finish(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        self.dec.send_eof()?;
        self.drain_dec(out)?;
        self.flush_held(out)?;
        self.sink.finish()?;
        self.drain_enc(out)
    }

    fn drain_dec(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        let mut f = frame::Video::empty();
        loop {
            match self.dec.receive_frame(&mut f) {
                Ok(()) => {
                    let mut dl = std::mem::replace(&mut self.download, frame::Video::empty());
                    let res = if crate::hwdec::transfer_hw(self.hw, &f, &mut dl)? {
                        self.encode(&mut dl, out)
                    } else {
                        self.encode(&mut f, out)
                    };
                    self.download = dl;
                    res?;
                }
                Err(e) if again(&e) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Cut the container padding from a decoded frame. A frame of another
    /// size is left alone: the decoder has cropped it already. Returns
    /// whether the frame changed. The cropped planes may be unaligned, so
    /// the caller sends such a frame through the scaler.
    fn cut_padding(&self, f: &mut frame::Video) -> Result<bool, EncodeError> {
        if self.crop.is_none() || (f.width(), f.height()) != self.coded {
            return Ok(false);
        }
        // SAFETY: `as_mut_ptr` gives the valid `AVFrame` that `f` owns. The
        // crop fields are plain integers. `av_frame_apply_cropping` only
        // moves the plane pointers inside the frame buffers.
        let r = unsafe {
            let p = f.as_mut_ptr();
            (*p).crop_top = self.crop.top as usize;
            (*p).crop_bottom = self.crop.bottom as usize;
            (*p).crop_left = self.crop.left as usize;
            (*p).crop_right = self.crop.right as usize;
            ff::ffi::av_frame_apply_cropping(p, ff::ffi::AV_FRAME_CROP_UNALIGNED as i32)
        };
        if r < 0 {
            return Err(ff::Error::from(r).into());
        }
        Ok(true)
    }

    fn encode(&mut self, f: &mut frame::Video, out: &mut Option<Out>) -> Result<(), EncodeError> {
        let ts = f.timestamp().or(f.pts()).unwrap_or(0);
        let src_pts_ns = ts.rescale(self.in_tb, NS);
        self.last_ns = src_pts_ns - self.origin_pts.rescale(self.in_tb, NS);
        if let Some((from, to)) = self.window_ns {
            if self.last_ns < from {
                self.held = Some(f.clone());
                return Ok(());
            }
            if self.last_ns > from {
                self.flush_held(out)?;
            }
            self.held = None;
            if self.last_ns >= to {
                return Ok(());
            }
        }
        let pts = if self.effects.has_speed_change() {
            let speed = f64::from(self.effects.effective_speed());
            let base_ns = (ts - self.origin_pts).rescale(self.in_tb, NS) + self.out_offset_ns;
            ((base_ns as f64 / speed).round() as i64).rescale(NS, ENC_TB)
        } else {
            (ts - self.origin_pts).rescale(self.in_tb, ENC_TB)
                + self.out_offset_ns.rescale(NS, ENC_TB)
        };
        self.emit(f, pts, src_pts_ns, out)
    }

    /// Encode the held frame at the start of the window.
    fn flush_held(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        if let (Some(mut f), Some((from, _))) = (self.held.take(), self.window_ns) {
            let pts_ns = if self.effects.has_speed_change() {
                let speed = f64::from(self.effects.effective_speed());
                ((from + self.out_offset_ns) as f64 / speed).round() as i64
            } else {
                from + self.out_offset_ns
            };
            let src_pts_ns = (self.origin_pts.rescale(self.in_tb, NS)) + from;
            self.emit(&mut f, pts_ns.rescale(NS, ENC_TB), src_pts_ns, out)?;
        }
        Ok(())
    }

    fn emit(
        &mut self,
        f: &mut frame::Video,
        pts: i64,
        src_pts_ns: i64,
        out: &mut Option<Out>,
    ) -> Result<(), EncodeError> {
        let pts = match self.last_in_pts {
            Some(prev) if pts <= prev => prev + 1,
            _ => pts,
        };
        self.last_in_pts = Some(pts);
        if !self.sink.wants(pts) {
            return Ok(());
        }
        let cropped = self.cut_padding(f)?;

        // Fast path: apply pixel effects only when censors are active or crop applies.
        let need_censors = self.effects.censors.iter().any(|c| c.is_active(src_pts_ns));
        let crop_px = self
            .effects
            .crop
            .and_then(|c| c.to_even_pixels(f.width(), f.height()));
        // An encoder gets YUV again, with the matrix of the source: the colour
        // of a censor box needs it. The range stays as it is, but `yuvj*`
        // becomes limited (see `ColorTags::of`). A GIF stays RGB.
        let to_rgb = self.sink.encoder().is_none();
        let (space, full) = colours(f);
        let yuvj = matches!(
            f.format(),
            Pixel::YUVJ420P | Pixel::YUVJ422P | Pixel::YUVJ444P
        );
        let source = (space, full && (to_rgb || yuvj));
        let mut fx_frame = None;
        if need_censors || crop_px.is_some() {
            let key = (f.format(), f.width(), f.height());
            if self.fx_to_rgba.as_ref().is_none_or(|(k, _)| *k != key) {
                let mut ctx = scaling::Context::get(
                    key.0,
                    key.1,
                    key.2,
                    Pixel::RGBA,
                    key.1,
                    key.2,
                    scaling::Flags::BILINEAR,
                )?;
                set_colours(&mut ctx, source);
                self.fx_to_rgba = Some((key, ctx));
            }
            let mut rgba = frame::Video::empty();
            if let Some((_, s)) = self.fx_to_rgba.as_mut() {
                s.run(f, &mut rgba)?;
            }
            if need_censors {
                let stride = rgba.stride(0);
                let (rw, rh) = (rgba.width(), rgba.height());
                apply_censors_rgba(
                    rgba.data_mut(0),
                    stride,
                    rw,
                    rh,
                    src_pts_ns,
                    &self.effects.censors,
                );
            }
            if let Some((cx, cy, cw, ch)) = crop_px {
                let src_stride = rgba.stride(0);
                crop_rgba(
                    rgba.data(0),
                    src_stride,
                    cx,
                    cy,
                    cw,
                    ch,
                    &mut self.fx_crop_buf,
                );
                let mut cf = frame::Video::new(Pixel::RGBA, cw, ch);
                let dst_stride = cf.stride(0);
                let row_bytes = cw as usize * 4;
                let dst_data = cf.data_mut(0);
                for ly in 0..ch as usize {
                    let s_start = ly * row_bytes;
                    let d_start = ly * dst_stride;
                    dst_data[d_start..d_start + row_bytes]
                        .copy_from_slice(&self.fx_crop_buf[s_start..s_start + row_bytes]);
                }
                fx_frame = Some(cf);
            } else {
                fx_frame = Some(rgba);
            }
        }
        let has_fx = fx_frame.is_some();
        let work_frame: &mut frame::Video = fx_frame.as_mut().unwrap_or(f);
        let same = !cropped
            && !has_fx
            && work_frame.format() == self.fmt
            && work_frame.width() == self.width
            && work_frame.height() == self.height;
        if same {
            if let Some(frames) = self.upload {
                let mut hw = gpu::upload(frames, work_frame).map_err(|e| EncodeError::Hw(e.msg))?;
                hw.set_pts(Some(pts));
                self.sink.push(&hw)?;
            } else {
                work_frame.set_pts(Some(pts));
                // The decoder picture type would force the frame type.
                work_frame.set_kind(ff::picture::Type::None);
                self.sink.push(work_frame)?;
            }
        } else {
            let key = (work_frame.format(), work_frame.width(), work_frame.height());
            if self.scaler.as_ref().is_none_or(|(k, _)| *k != key) {
                let flags = if key.1 != self.width || key.2 != self.height {
                    scaling::Flags::LANCZOS
                } else {
                    scaling::Flags::BILINEAR
                };
                let mut ctx = scaling::Context::get(
                    key.0,
                    key.1,
                    key.2,
                    self.fmt,
                    self.width,
                    self.height,
                    flags,
                )?;
                if to_rgb != has_fx {
                    set_colours(&mut ctx, source);
                }
                self.scaler = Some((key, ctx));
            }
            let mut dst = frame::Video::empty();
            if let Some((_, s)) = self.scaler.as_mut() {
                s.run(work_frame, &mut dst)?;
            }
            if let Some(frames) = self.upload {
                let mut hw = gpu::upload(frames, &dst).map_err(|e| EncodeError::Hw(e.msg))?;
                hw.set_pts(Some(pts));
                self.sink.push(&hw)?;
            } else {
                dst.set_pts(Some(pts));
                self.sink.push(&dst)?;
            }
        }
        self.drain_enc(out)
    }

    fn drain_enc(&mut self, out: &mut Option<Out>) -> Result<(), EncodeError> {
        let Sink::Encoder(enc) = &mut self.sink else {
            return Ok(());
        };
        let mut pkt = ff::Packet::empty();
        // Slow motion shows each frame longer, also the last one.
        let speed = match self.effects.has_speed_change() {
            true => f64::from(self.effects.effective_speed()),
            false => 1.0,
        };
        // SAFETY: `enc` owns a valid, open codec context.
        let frame_time = unsafe { Rational::from((*enc.as_ptr()).framerate) }.invert();
        loop {
            match enc.receive_packet(&mut pkt) {
                Ok(()) => {
                    if let Some(o) = out {
                        pkt.set_stream(self.out_index);
                        pkt.rescale_ts(ENC_TB, o.tb[self.out_index]);
                        // The frames have no duration in `ENC_TB`. Without
                        // one, the MP4 edit list ends at the start of the
                        // last frame and players skip it.
                        let one = 1.rescale(frame_time, o.tb[self.out_index]) as f64;
                        pkt.set_duration(((one / speed).round() as i64).max(1));
                        let dts = pkt.dts().unwrap_or(0);
                        let (pts, dts) = crate::mux::sanitize_packet_ts(
                            pkt.pts().unwrap_or(dts),
                            dts,
                            &mut self.last_dts,
                        );
                        pkt.set_pts(Some(pts));
                        pkt.set_dts(Some(dts));
                        pkt.write_interleaved(&mut o.octx)?;
                    }
                }
                Err(e) if again(&e) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    }
}
