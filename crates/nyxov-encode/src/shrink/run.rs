//! The encode passes and the job of one Shrink.

use super::*;

/// Progress of the job: the span of the current pass in 0..1.
struct Progress<'a> {
    cb: &'a mut dyn FnMut(f32),
    base: f32,
    span: f32,
    last: f32,
}

impl Progress<'_> {
    fn report(&mut self, fraction: f64) {
        let v = (self.base + self.span * fraction.clamp(0.0, 1.0) as f32).min(1.0);
        if v > self.last {
            self.last = v;
            (self.cb)(v);
        }
    }
}

/// One run over the input. Without `output` it is a stats pass: video
/// only, no file.
#[allow(clippy::too_many_arguments)]
fn run_pass(
    input: &Path,
    probe: &Probe,
    opts: &ShrinkOptions,
    segs: Option<&[TrimSegment]>,
    venc: encoder::Video,
    upload: Option<&BufRef>,
    output: Option<(&Path, Container)>,
    audio_codec: AudioCodec,
    audio_kbps: u32,
    vfmt: Pixel,
    cancel: &AtomicBool,
    prog: &mut Progress<'_>,
) -> Result<(), ShrinkError> {
    let mut ictx = crate::open_local(input)?;
    let (init_origin_ns, init_window_ns) = match segs {
        Some(list) => (list[0].start_ns, Some((0, list[0].duration_ns()))),
        None => (probe.origin_ns, None),
    };
    let (mut vpipe, mut out, mut mixer) = {
        let vst = ictx
            .stream(probe.video)
            .ok_or_else(|| ShrinkError::BadInput("video stream vanished".into()))?;
        let vparams = export_parameters(&venc)?;
        let mut vpipe = VideoPipe::open(
            &vst,
            Sink::Encoder(venc),
            upload,
            vfmt,
            probe.crop,
            init_origin_ns,
            init_window_ns,
            0,
        )?;
        if !opts.effects.is_empty() {
            vpipe.set_effects(opts.effects.clone());
        }
        let mut mixer = None;
        let out = match output {
            None => None,
            Some((path, container)) => {
                let mut octx = format::output_as(path, container.muxer())?;
                add_copy_stream(&mut octx, vparams, copied_metadata(&vst))?;
                // The mix is output stream 1.
                mixer = open_mixer(&ictx, probe, opts, audio_codec, audio_kbps)?;
                if let Some(m) = &mixer {
                    add_copy_stream(
                        &mut octx,
                        m.stream_params().parameters.clone(),
                        stream_metadata(m.stream_params()),
                    )?;
                }
                octx.write_header_with(container_header(container))?;
                let tb = octx.streams().map(|s| s.time_base()).collect();
                Some(Out { octx, tb })
            }
        };
        (vpipe, out, mixer)
    };

    match segs {
        None => {
            let dur_ns = probe.duration_s * 1e9;
            for (s, pkt) in ictx.packets() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ShrinkError::Cancelled);
                }
                let i = s.index();
                if i == probe.video {
                    vpipe.send(&pkt, &mut out)?;
                    prog.report(vpipe.last_ns as f64 / dur_ns);
                } else if let (Some(o), Some(m)) = (out.as_mut(), mixer.as_mut()) {
                    for p in m.send(i, &pkt, probe.origin_ns)? {
                        o.write_audio(1, &p)?;
                    }
                }
            }
            vpipe.finish(&mut out)?;
            if let Some(o) = out.as_mut() {
                if let Some(m) = mixer.as_mut() {
                    for p in m.finish(probe.origin_ns)? {
                        o.write_audio(1, &p)?;
                    }
                }
                o.octx.write_trailer()?;
            }
        }
        Some(segs) => {
            let tbs: Vec<Rational> = ictx.streams().map(|s| s.time_base()).collect();
            let mut kept = vec![false; tbs.len()];
            kept[probe.video] = true;
            for &ai in &probe.audio {
                kept[ai] = true;
            }
            let total_ns = segs
                .iter()
                .map(TrimSegment::duration_ns)
                .sum::<i64>()
                .max(1) as f64;
            let mut out_offset_ns: i64 = 0;
            for (seg_idx, seg) in segs.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ShrinkError::Cancelled);
                }
                let seg_dur = seg.duration_ns();
                let out_end_ns = out_offset_ns + seg_dur;
                if seg_idx > 0 {
                    let vst = ictx
                        .stream(probe.video)
                        .ok_or_else(|| ShrinkError::BadInput("video stream vanished".into()))?;
                    vpipe.begin_segment(&vst, seg.start_ns, seg.end_ns, out_offset_ns)?;
                }
                if seg.start_ns > 0 || seg_idx > 0 {
                    let ts = seg.start_ns / 1000;
                    ictx.seek(ts, ..ts)?;
                }
                let mut select = Selector::exact((seg.start_ns, seg.end_ns), probe.video, &kept);
                for (s, pkt) in ictx.packets() {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(ShrinkError::Cancelled);
                    }
                    let i = s.index();
                    let tb = tbs[i];
                    let pts_ns = pkt.pts().map(|t| to_ns(t, tb));
                    let dts_ns = pkt.dts().map(|t| to_ns(t, tb));
                    let straddles = probe.audio.contains(&i)
                        && pts_ns.is_some_and(|t| {
                            t < seg.start_ns && t + to_ns(pkt.duration(), tb) > seg.start_ns
                        });
                    match select.pick(i, pkt.is_key(), pts_ns, dts_ns) {
                        Pick::Skip if straddles => {}
                        Pick::Skip | Pick::Hold | Pick::NoStart => continue,
                        Pick::Stop => break,
                        Pick::Write => {}
                    }
                    if i == probe.video {
                        vpipe.send(&pkt, &mut out)?;
                        let pos = out_offset_ns + vpipe.last_ns.clamp(0, seg_dur);
                        prog.report(pos as f64 / total_ns);
                    } else if let (Some(o), Some(m)) = (out.as_mut(), mixer.as_mut()) {
                        for p in m.send_segment(i, &pkt, seg.start_ns, out_offset_ns, out_end_ns)? {
                            o.write_audio(1, &p)?;
                        }
                    }
                }
                vpipe.end_segment(&mut out)?;
                if let (Some(o), Some(m)) = (out.as_mut(), mixer.as_mut()) {
                    for p in m.end_segment(seg.start_ns, out_offset_ns, out_end_ns)? {
                        o.write_audio(1, &p)?;
                    }
                }
                out_offset_ns = out_end_ns;
            }
            vpipe.finish_encoder(&mut out)?;
            if let Some(o) = out.as_mut() {
                if let Some(m) = mixer.as_mut() {
                    for p in m.finish_segments()? {
                        o.write_audio(1, &p)?;
                    }
                }
                o.octx.write_trailer()?;
            }
        }
    }
    Ok(())
}

pub(super) fn shrink_inner(
    input: &Path,
    output: &Path,
    opts: &ShrinkOptions,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<ShrinkReport, ShrinkError> {
    init()?;
    let segs = validate_segments(&opts.segments)?;
    let probe = scan(input)?;
    let eff_dur_s = effective_duration_s(&probe, segs.as_deref(), &opts.effects);
    let ShrinkTarget::SizeMb(mb) = opts.target;
    if !mb.is_finite() || mb <= 0.0 {
        return Err(ShrinkError::BadTarget(format!("{mb} MB")));
    }
    let target = (mb * MB) as u64;
    let audio_codec = AudioCodec::resolve(opts.container, opts.audio_codec);
    // Estimate audio bitrate with tentative plan, then measure real VBR mix.
    // Muted sound takes no part of the size, so a tight target can still fit.
    let gain = |i: usize| (opts.audio.iter().rfind(|e| e.stream == i)).map_or(1.0, |e| e.gain);
    let probe_has_audio = probe.audio.iter().any(|&i| gain(i) > 0.0);
    let tentative = plan_bitrate_for(target, eff_dur_s, probe_has_audio, audio_codec)?;
    let (measured, has_audio) = measure_mix(
        input,
        &probe,
        opts,
        segs.as_deref(),
        eff_dur_s,
        audio_codec,
        tentative.audio_kbps,
        cancel,
    )?;
    let mut plan = if has_audio == probe_has_audio {
        tentative
    } else {
        plan_bitrate_for(target, eff_dur_s, has_audio, audio_codec)?
    };
    let budget_kbps = video_kbps_after_audio(target, eff_dur_s, measured)?;
    plan.video_kbps = if segs.is_none() && opts.effects.is_empty() {
        cap_video_kbps(
            budget_kbps,
            std::fs::metadata(input).map_or(u64::MAX, |m| m.len()),
            eff_dur_s,
        )
    } else {
        budget_kbps.min(MAX_VIDEO_KBPS)
    };
    let audio_kbps = plan.audio_kbps;
    let mut rate = Rate::Vbr {
        kbps: plan.video_kbps,
    };
    let cands = usable_for(
        &opts.profile,
        opts.backend,
        opts.high_efficiency,
        opts.container,
    )?;
    let ((cw0, ch0), tags) = {
        let ictx = crate::open_local(input)?;
        let st = ictx
            .stream(probe.video)
            .ok_or_else(|| ShrinkError::BadInput("video stream vanished".into()))?;
        // The re-encode keeps the colour of the source.
        let tags = ColorTags::of(&st.parameters());
        let d = codec::context::Context::from_parameters(st.parameters())?
            .decoder()
            .video()?;
        // The output has the cropped size. 4:2:0 needs even sizes.
        let (mut w, mut h) = probe
            .crop
            .apply_to(d.width(), d.height())
            .ok_or_else(|| ShrinkError::BadInput("crop leaves no picture".into()))?;
        if let Some((_, _, ew, eh)) = opts.effects.crop.and_then(|c| c.to_even_pixels(w, h)) {
            (w, h) = (ew, eh);
        }
        let (w, h) = (w & !1, h & !1);
        (plan_resolution(w, h, budget_kbps), tags)
    };
    let gop = default_gop(probe.fps);
    let tmp = TempDir::new()?;
    let mut attempts = Vec::new();
    for c in &cands {
        let (mut cw, mut ch) = (cw0, ch0);
        let mut upload = if c.backend == Backend::Vaapi {
            match gpu::vaapi_upload_frames(c.vendor, cw, ch) {
                Ok(f) => Some(f),
                Err(e) => {
                    attempts.push(format!("{}: {e}", c.encoder));
                    continue;
                }
            }
        } else {
            None
        };
        // x264 and x265 run 2 passes; libsvtav1 runs one.
        let two_pass = c.backend == Backend::Software && c.codec != Codec::Av1;
        let fmt = match c.backend {
            Backend::Software => Pixel::YUV420P,
            Backend::Nvenc | Backend::Vaapi | Backend::Amf | Backend::Qsv => Pixel::NV12,
        };
        let first_pass = if two_pass { Pass::First } else { Pass::Single };
        // The first option set that opens wins, as in `Encoder::open`.
        'sets: for set in &c.option_sets {
            let opts_for = |rate, pass, stats: Option<&str>| {
                with_rate(
                    set,
                    video_options(
                        c.backend,
                        c.codec,
                        rate,
                        pass,
                        opts.high_efficiency,
                        gop,
                        stats,
                    ),
                )
            };
            // The first try, kept while a fill-up retry runs: if that one
            // overshoots, the first try is the result.
            let mut first_try: Option<(PathBuf, u64)> = None;
            let mut prog = Progress {
                cb: progress,
                base: 0.0,
                span: 1.0,
                last: 0.0,
            };
            // Bitrate retries first; once they run out, each further try
            // steps the resolution down one rung.
            // The first try as the result, when a fill-up retry fails.
            let use_first = |(kept, bytes): (PathBuf, u64), retry: usize| {
                std::fs::copy(&kept, output)
                    .map_err(|e| ShrinkError::BadInput(format!("restore first try: {e}")))?;
                Ok(ShrinkReport {
                    output_bytes: bytes,
                    encoder: c.encoder,
                    two_pass,
                    retries: retry as u32,
                    plan: Some(plan),
                })
            };
            for retry in 0.. {
                let (base, span) = TRY_SPANS[retry.min(MAX_RETRIES)];
                // Use a fresh stats path per pass: on Windows, libx264's C
                // `rename("*.temp", "pass.log")` fails if the target exists or
                // is transiently held by another handle.
                let stats_seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let stats_path = tmp.0.join(format!("pass-{retry}-{stats_seq}.log"));
                let stats_str = stats_path.to_string_lossy().into_owned();
                let stats_opt = two_pass.then_some(stats_str.as_str());
                let o1 = opts_for(rate, first_pass, stats_opt);
                let venc = match open_video(c, &o1, cw, ch, probe.fps, fmt, upload.as_ref(), tags) {
                    Ok(v) => v,
                    Err(e) if retry == 0 => {
                        attempts.push(format!("{} {:?}: {e}", c.encoder, o1));
                        continue 'sets;
                    }
                    Err(e) => {
                        if let Some(ft) = first_try.take() {
                            (prog.cb)(1.0);
                            return use_first(ft, retry);
                        }
                        return Err(EncodeError::NoEncoder(vec![format!(
                            "{} retry: {e}",
                            c.encoder
                        )])
                        .into());
                    }
                };
                prog.base = base;
                prog.span = if two_pass { span / 2.0 } else { span };
                let passed = (|| -> Result<(), ShrinkError> {
                    if two_pass {
                        run_pass(
                            input,
                            &probe,
                            opts,
                            segs.as_deref(),
                            venc,
                            upload.as_ref(),
                            None,
                            audio_codec,
                            audio_kbps,
                            fmt,
                            cancel,
                            &mut prog,
                        )?;
                        tmp.finish_stats();
                        prog.base = base + span / 2.0;
                        let o2 = opts_for(rate, Pass::Second, stats_opt);
                        let venc2 =
                            open_video(c, &o2, cw, ch, probe.fps, fmt, upload.as_ref(), tags)
                                .map_err(|e| {
                                    EncodeError::NoEncoder(vec![format!(
                                        "{} pass 2: {e}",
                                        c.encoder
                                    )])
                                })?;
                        run_pass(
                            input,
                            &probe,
                            opts,
                            segs.as_deref(),
                            venc2,
                            upload.as_ref(),
                            Some((output, opts.container)),
                            audio_codec,
                            audio_kbps,
                            fmt,
                            cancel,
                            &mut prog,
                        )?;
                    } else {
                        run_pass(
                            input,
                            &probe,
                            opts,
                            segs.as_deref(),
                            venc,
                            upload.as_ref(),
                            Some((output, opts.container)),
                            audio_codec,
                            audio_kbps,
                            fmt,
                            cancel,
                            &mut prog,
                        )?;
                    }
                    Ok(())
                })();
                if let Err(e) = passed {
                    return match first_try.take() {
                        Some(ft) if !matches!(e, ShrinkError::Cancelled) => {
                            (prog.cb)(1.0);
                            use_first(ft, retry)
                        }
                        _ => Err(e),
                    };
                }
                let output_bytes = std::fs::metadata(output).map_or(0, |m| m.len());
                // A size target is a hard limit. Encoders overshoot, so
                // encode the video again with a lower bitrate.
                let Rate::Vbr { kbps } = rate;
                if output_bytes > target
                    && let Some((kept, bytes)) = first_try.take()
                {
                    std::fs::copy(&kept, output)
                        .map_err(|e| ShrinkError::BadInput(format!("restore first try: {e}")))?;
                    (prog.cb)(1.0);
                    return Ok(ShrinkReport {
                        output_bytes: bytes,
                        encoder: c.encoder,
                        two_pass,
                        retries: retry as u32,
                        plan: Some(plan),
                    });
                }
                if output_bytes > target {
                    let missed = ShrinkError::TargetMissed {
                        bytes: output_bytes,
                        target_bytes: target,
                    };
                    let next = retry_video_kbps(kbps, target, output_bytes, measured, eff_dur_s);
                    let next = match next {
                        Some(k) if retry < MAX_RETRIES => k,
                        _ => {
                            let Some((w, h)) = step_down_resolution(cw, ch) else {
                                return Err(missed);
                            };
                            (cw, ch) = (w, h);
                            if c.backend == Backend::Vaapi {
                                upload = Some(
                                    gpu::vaapi_upload_frames(c.vendor, cw, ch)
                                        .map_err(|_| missed)?,
                                );
                            }
                            next.unwrap_or(MIN_VIDEO_KBPS)
                        }
                    };
                    rate = Rate::Vbr { kbps: next };
                    continue;
                }
                if retry == 0
                    && kbps == budget_kbps
                    && (output_bytes as f64) < target as f64 * UNDERSHOOT_RETRY
                    && let Some(next) =
                        retry_video_kbps(kbps, target, output_bytes, measured, eff_dur_s)
                {
                    let kept = tmp.0.join("first-try");
                    match std::fs::copy(output, &kept) {
                        Ok(_) => {
                            first_try = Some((kept, output_bytes));
                            rate = Rate::Vbr {
                                kbps: next.min(MAX_VIDEO_KBPS),
                            };
                            continue;
                        }
                        // The first try is a good result.
                        Err(e) => log::warn!("shrink: no second try: keep the first: {e}"),
                    }
                }
                (prog.cb)(1.0);
                return Ok(ShrinkReport {
                    output_bytes,
                    encoder: c.encoder,
                    two_pass,
                    retries: retry as u32,
                    plan: Some(plan),
                });
            }
        }
    }
    Err(EncodeError::NoEncoder(attempts).into())
}
