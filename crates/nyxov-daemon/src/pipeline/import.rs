//! The GPU importer: opening it and importing captured buffers.

use super::*;

/// Opens the GPU importer of the profile vendor and gives the capture the
/// DMA-BUF formats that it can import (Windows: turns on D3D11 frames).
/// Without an importer the capture offers SHM only.
pub(super) fn open_importer(spec: &PipelineSpec, cap: &mut CaptureSource) -> Option<Importer> {
    #[cfg(target_os = "linux")]
    {
        // X11 has no DMA-BUF.
        if spec.preference == BackendPreference::Software || matches!(cap, CaptureSource::X11(_)) {
            return None;
        }
        let vendor = spec.profile.architecture.vendor;
        let capture_device = cap.drm_device();
        let mut importer = match Importer::open_on(vendor, capture_device) {
            Ok(i) => i,
            Err(e) => {
                log::info!("DMA-BUF import is off ({vendor:?}: {e}); capture uses SHM");
                return None;
            }
        };
        importer.set_max_resolution(spec.profile.recommended.max_resolution_bounds());
        if let CaptureSource::Kms(k) = cap
            && let Some((fourcc, modifier)) = k.format()
            && !importer.modifiers(fourcc).contains(&modifier)
        {
            log::info!("DMA-BUF import: no {} {modifier:#x}", fourcc_name(fourcc));
            return None;
        }
        let formats = DmaBufFormats::query(|fourcc| importer.modifiers(fourcc));
        if formats.is_empty() {
            log::info!("DMA-BUF import is off: no importable modifier; capture uses SHM");
            return None;
        }
        log::info!("DMA-BUF import: {importer:?}");
        cap.set_dmabuf_formats(formats);
        Some(importer)
    }
    #[cfg(target_os = "windows")]
    {
        // `NYXOV_GPU_FRAMES=0`: CPU frames, to compare the two paths.
        if spec.preference == BackendPreference::Software
            || std::env::var("NYXOV_GPU_FRAMES").is_ok_and(|v| v == "0")
        {
            return None;
        }
        let vendor = spec.profile.architecture.vendor;
        let mut importer = match Importer::open(vendor) {
            Ok(i) => i,
            Err(e) => {
                log::info!("GPU frames are off ({e}); capture copies frames to the CPU");
                return None;
            }
        };
        importer.set_max_resolution(spec.profile.recommended.max_resolution_bounds());
        log::info!("GPU frames: {importer:?}");
        cap.set_gpu_frames(true);
        Some(importer)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (spec, cap);
        None
    }
}

/// Direct capture with its importer, when the user wants it and it works
/// here. It has no CPU frames, so without an importer there is none.
#[cfg(target_os = "linux")]
pub(super) fn open_direct(spec: &PipelineSpec, fps: u32) -> Option<(CaptureSource, Importer)> {
    let mut cap = CaptureSource::Kms(KmsCapture::new(fps, spec.direct.as_deref()?)?);
    let importer = open_importer(spec, &mut cap);
    if importer.is_none() {
        KmsCapture::give_up("the GPU cannot import the scanout buffer");
    }
    Some((cap, importer?))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn open_direct(_: &PipelineSpec, _: u32) -> Option<(CaptureSource, Importer)> {
    None
}

/// Makes an encoder frame of a D3D11 frame, with the time `pts_ns`. On a
/// rejected texture, or after `TRANSIENT_FAILURES` failures in a row, the
/// capture goes back to CPU frames.
#[cfg(target_os = "windows")]
pub(super) fn import_d3d11(
    frame: CapturedFrame,
    pts_ns: i64,
    importer: Option<&mut Importer>,
    flags: &Flags,
    capture: Option<&Mutex<CaptureSource>>,
    err_log: &mut RateLog,
    streak: &mut u32,
) -> Option<GpuFrame> {
    let FrameData::D3d11 { texture, hold } = frame.data else {
        return None;
    };
    let result = match importer {
        Some(i) => i.import_d3d11(&texture, Box::new(hold), pts_ns),
        None => Err(nyxov_encode::ImportError::rejected("no importer")),
    };
    match result {
        Ok(g) => {
            *streak = 0;
            Some(g)
        }
        Err(e) => {
            flags.import_fail.fetch_add(1, Ordering::Relaxed);
            *streak += 1;
            if import_action(e.rejected, *streak) != ImportAction::Skip
                && let Some(c) = capture
            {
                lock(c).report_dmabuf_failure(None);
            }
            err_log.log(|n| log::warn!("video: D3D11 import failed: {e} (+{n} more)"));
            None
        }
    }
}

/// One frame for the encoder.
pub(super) enum Input<'a> {
    /// The pixels, and the buffer that holds them (the encoder shares it).
    Cpu(VideoFrame<'a>, Option<Arc<Vec<u8>>>),
    Gpu(GpuFrame),
}

impl Input<'_> {
    pub(super) fn size(&self) -> (u32, u32) {
        match self {
            Self::Cpu(v, _) => (v.width, v.height),
            Self::Gpu(g) => (g.width(), g.height()),
        }
    }

    pub(super) fn is_gpu(&self) -> bool {
        matches!(self, Self::Gpu(_))
    }
}

/// Consecutive import failures that are not a rejected buffer. After this
/// many the importer counts as broken and the capture goes to SHM.
pub(super) const TRANSIENT_FAILURES: u32 = 30;

/// What to do after one failed import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImportAction {
    /// Drop the frame. The next frame can work (memory, a resize).
    Skip,
    /// The driver rejects this modifier. Stop offering it.
    DropModifier,
    /// The importer fails again and again. Stop offering DMA-BUF.
    DropAll,
}

/// `rejected`: the buffer itself is the cause. `streak`: failures in a row,
/// this one included.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
pub(super) fn import_action(rejected: bool, streak: u32) -> ImportAction {
    if rejected {
        ImportAction::DropModifier
    } else if streak >= TRANSIENT_FAILURES {
        ImportAction::DropAll
    } else {
        ImportAction::Skip
    }
}

/// Imports a DMA-BUF frame with the time `pts_ns`. On a failure it counts the drop and, when
/// `import_action` says so, tells the capture to stop offering the
/// modifier (or all modifiers), so the stream settles on a format that
/// works. With `defer` the GPU may still read the buffer until the
/// `PendingRead` is dropped.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub(super) fn import_dmabuf(
    frame: &CapturedFrame,
    pts_ns: i64,
    importer: Option<&mut Importer>,
    flags: &Flags,
    capture: Option<&Mutex<CaptureSource>>,
    err_log: &mut RateLog,
    streak: &mut u32,
    defer: bool,
) -> Option<(GpuFrame, Option<PendingRead>)> {
    let modifier = match &frame.data {
        FrameData::DmaBuf { modifier, .. } => Some(*modifier),
        FrameData::Shm { .. } => None,
    };
    let result = match (importer, to_dmabuf(frame)) {
        (Some(i), Some(d)) => if defer {
            i.import_deferred(&d, pts_ns)
        } else {
            i.import(&d, pts_ns).map(|g| (g, None))
        }
        .map_err(|e| (e.msg, Some(e.rejected))),
        (None, _) => Err(("no importer".to_string(), None)),
        (_, None) => Err(("bad DMA-BUF plane list".to_string(), Some(true))),
    };
    match result {
        Ok(g) => {
            *streak = 0;
            nyxov_core::debug::vram_step("first-frame");
            nyxov_core::debug::vram_step("steady");
            Some(g)
        }
        // `rejected` is `None` when there is no importer.
        Err((e, rejected)) => {
            flags.import_fail.fetch_add(1, Ordering::Relaxed);
            *streak += 1;
            let report = match rejected {
                None => Some(None),
                Some(r) => match import_action(r, *streak) {
                    ImportAction::Skip => None,
                    ImportAction::DropModifier => Some(modifier),
                    ImportAction::DropAll => Some(None),
                },
            };
            if let (Some(m), Some(c)) = (report, capture) {
                lock(c).report_dmabuf_failure(m);
            }
            err_log.log(|n| log::warn!("video: DMA-BUF import failed: {e} (+{n} more)"));
            None
        }
    }
}
