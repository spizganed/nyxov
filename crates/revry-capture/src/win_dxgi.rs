//! Windows DXGI Desktop Duplication capture backend.
//!
//! Enumerates outputs across all DXGI adapters (so hybrid iGPU/dGPU and
//! multi-monitor setups work, falling back to the primary output if
//! `monitor_index` is out of range), captures via `IDXGIOutputDuplication` into
//! a reusable D3D11 staging texture, copies BGRA pixels into a shared
//! `Arc<Vec<u8>>` buffer, and sends `CapturedFrame`s over the bounded channel.
//! Automatically recovers from `DXGI_ERROR_ACCESS_LOST` and
//! `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE` (mode switches, UAC prompts, lock
//! screen, fullscreen transitions, or temporary session contention).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Sender, TrySendError};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
    DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter,
    IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::core::Interface;

use crate::diagnostics::{BackendKind, CapturePath, Diagnostics};
use crate::frame::{CapturedFrame, FrameData, drm, monotonic_ns};
use crate::pacer::FramePacer;
use crate::{CaptureError, ErrorSlot, report_error, take_error};

/// DXGI Desktop Duplication capture for one monitor.
pub struct DxgiCapture {
    fps: u32,
    monitor_index: u32,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    error: ErrorSlot,
    diag: Arc<Mutex<Diagnostics>>,
}

impl DxgiCapture {
    pub fn new(fps: u32, monitor_index: Option<u32>) -> Self {
        let mut diag = Diagnostics::default();
        diag.backend = BackendKind::Dxgi;
        diag.path = Some(CapturePath::Shm);
        diag.drm_fourcc = Some(drm::ARGB8888);
        Self {
            fps: fps.max(1),
            monitor_index: monitor_index.unwrap_or(0),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            error: ErrorSlot::default(),
            diag: Arc::new(Mutex::new(diag)),
        }
    }

    pub fn start(&mut self, sender: Sender<CapturedFrame>) -> Result<(), CaptureError> {
        if self.is_running() {
            return Err(CaptureError::AlreadyRunning);
        }
        // Validate that we can create a D3D11 device + desktop duplication up front.
        let (device, context, dupl) = open_duplication(self.monitor_index)?;
        self.stop.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop);
        let error = Arc::clone(&self.error);
        let diag = Arc::clone(&self.diag);
        let fps = self.fps;
        let monitor_index = self.monitor_index;

        let handle = thread::Builder::new()
            .name("revry-dxgi".into())
            .spawn(move || {
                run_loop(
                    device,
                    context,
                    dupl,
                    monitor_index,
                    fps,
                    sender,
                    stop,
                    error,
                    diag,
                );
            })
            .map_err(CaptureError::Io)?;
        self.thread = Some(handle);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }

    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn take_error(&self) -> Option<CaptureError> {
        take_error(&self.error)
    }

    pub fn diagnostics(&self) -> Diagnostics {
        self.diag.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Drop for DxgiCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Enumerate outputs across all DXGI adapters (handling hybrid iGPU/dGPU and
/// multi-monitor setups). Returns the `monitor_index`-th output, falling back
/// to the first available output if `monitor_index` is out of range.
fn find_output(monitor_index: u32) -> Result<(IDXGIAdapter, IDXGIOutput), CaptureError> {
    // SAFETY: standard DXGI 1.1 factory creation.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
        .map_err(|e| CaptureError::Windows(format!("CreateDXGIFactory1: {e}")))?;

    let mut first: Option<(IDXGIAdapter, IDXGIOutput)> = None;
    let mut seen: u32 = 0;

    let mut adapter_idx = 0u32;
    loop {
        let adapter1 = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => {
                return Err(CaptureError::Windows(format!(
                    "EnumAdapters1({adapter_idx}): {e}"
                )));
            }
        };
        let adapter: IDXGIAdapter = adapter1
            .cast()
            .map_err(|e| CaptureError::Windows(format!("IDXGIAdapter cast: {e}")))?;

        let mut output_idx = 0u32;
        loop {
            let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => {
                    return Err(CaptureError::Windows(format!(
                        "EnumOutputs({adapter_idx}, {output_idx}): {e}"
                    )));
                }
            };
            if seen == monitor_index {
                return Ok((adapter, output));
            }
            if first.is_none() {
                first = Some((adapter.clone(), output));
            }
            seen += 1;
            output_idx += 1;
        }
        adapter_idx += 1;
    }

    if let Some(fallback) = first {
        log::warn!(
            "dxgi: monitor_index={monitor_index} out of range (found {seen}); falling back to primary output"
        );
        Ok(fallback)
    } else {
        Err(CaptureError::Windows(
            "no DXGI display outputs found on any adapter".into(),
        ))
    }
}

fn open_duplication(
    monitor_index: u32,
) -> Result<(ID3D11Device, ID3D11DeviceContext, IDXGIOutputDuplication), CaptureError> {
    let (adapter, output) = find_output(monitor_index)?;

    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    // SAFETY: D3D11 requires `D3D_DRIVER_TYPE_UNKNOWN` when an explicit
    // `IDXGIAdapter` is passed.
    unsafe {
        D3D11CreateDevice(
            Some(&adapter),
            D3D_DRIVER_TYPE_UNKNOWN,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| CaptureError::Windows(format!("D3D11CreateDevice: {e}")))?;

    let device = device.ok_or_else(|| CaptureError::Windows("null D3D11 device".into()))?;
    let context = context.ok_or_else(|| CaptureError::Windows("null D3D11 context".into()))?;

    let output1: IDXGIOutput1 = output
        .cast()
        .map_err(|e| CaptureError::Windows(format!("IDXGIOutput1 cast: {e}")))?;
    let dupl = unsafe { output1.DuplicateOutput(&device) }.map_err(|e| {
        if e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE {
            CaptureError::Windows(
                "DuplicateOutput: DXGI_ERROR_NOT_CURRENTLY_AVAILABLE (maximum duplication sessions reached or desktop temporarily unavailable)".into(),
            )
        } else {
            CaptureError::Windows(format!("DuplicateOutput: {e}"))
        }
    })?;

    Ok((device, context, dupl))
}

fn make_staging(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, CaptureError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    desc.Width = width;
    desc.Height = height;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.Usage = D3D11_USAGE_STAGING;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;

    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
        .map_err(|e| CaptureError::Windows(format!("CreateTexture2D staging: {e}")))?;
    tex.ok_or_else(|| CaptureError::Windows("null staging texture".into()))
}

#[allow(clippy::too_many_arguments)]
fn run_loop(
    mut device: ID3D11Device,
    mut context: ID3D11DeviceContext,
    mut dupl: IDXGIOutputDuplication,
    monitor_index: u32,
    fps: u32,
    sender: Sender<CapturedFrame>,
    stop: Arc<AtomicBool>,
    error: ErrorSlot,
    diag: Arc<Mutex<Diagnostics>>,
) {
    let mut pacer = FramePacer::new(fps);
    let mut staging: Option<(u32, u32, ID3D11Texture2D)> = None;
    let mut got_first = false;
    let mut idle_timeouts: u32 = 0;
    let timeout_ms = (1000 / fps.max(1)).clamp(5, 50);

    while !stop.load(Ordering::Relaxed) {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let res = unsafe { dupl.AcquireNextFrame(timeout_ms, &mut info, &mut resource) };

        match res {
            Ok(()) => {
                // Pointer-only update: the desktop image did not change.
                if info.LastPresentTime == 0 {
                    let _ = unsafe { dupl.ReleaseFrame() };
                    continue;
                }
                let pts_ns = monotonic_ns();
                let acquired = resource.and_then(|r| r.cast::<ID3D11Texture2D>().ok());
                let frame_result = acquired.map(|tex| {
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe { tex.GetDesc(&mut desc) };
                    let (w, h) = (desc.Width, desc.Height);
                    if !got_first {
                        log::info!("dxgi: first frame {}x{} format={:?}", w, h, desc.Format);
                        got_first = true;
                    }
                    let need_new = staging
                        .as_ref()
                        .is_none_or(|(sw, sh, _)| *sw != w || *sh != h);
                    if need_new {
                        staging = Some((w, h, make_staging(&device, w, h)?));
                    }
                    let st = &staging.as_ref().unwrap().2;
                    unsafe { context.CopyResource(st, &tex) };
                    Ok::<(u32, u32), CaptureError>((w, h))
                });
                let _ = unsafe { dupl.ReleaseFrame() };

                if pacer.accept(pts_ns).is_none() {
                    continue;
                }

                let (w, h) = match frame_result {
                    Some(Ok(dims)) => dims,
                    Some(Err(e)) => {
                        report_error(&error, e);
                        return;
                    }
                    None => continue,
                };

                let st = &staging.as_ref().unwrap().2;
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if let Err(e) = unsafe { context.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
                {
                    report_error(&error, CaptureError::Windows(format!("Map staging: {e}")));
                    return;
                }

                let row_bytes = (w as usize) * 4;
                let pitch = mapped.RowPitch as usize;
                let mut buf = vec![0u8; row_bytes * (h as usize)];
                // SAFETY: `mapped.pData` is valid for `h` rows of `pitch` bytes while mapped.
                unsafe {
                    let src = mapped.pData as *const u8;
                    for y in 0..(h as usize) {
                        std::ptr::copy_nonoverlapping(
                            src.add(y * pitch),
                            buf.as_mut_ptr().add(y * row_bytes),
                            row_bytes,
                        );
                    }
                    context.Unmap(st, 0);
                }

                let frame = CapturedFrame {
                    width: w,
                    height: h,
                    format: drm::ARGB8888,
                    spa_format: None,
                    pts_ns,
                    data: FrameData::Shm {
                        bytes: Arc::new(buf),
                        stride: row_bytes as u32,
                    },
                };

                match sender.try_send(frame) {
                    Ok(()) => {
                        if let Ok(mut d) = diag.lock() {
                            d.frames += 1;
                            d.width = w;
                            d.height = h;
                        }
                    }
                    Err(TrySendError::Full(_)) => {
                        if let Ok(mut d) = diag.lock() {
                            d.dropped += 1;
                        }
                    }
                    Err(TrySendError::Disconnected(_)) => return,
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if !got_first {
                    idle_timeouts += 1;
                    if idle_timeouts == 100 {
                        log::info!(
                            "dxgi: waiting for first frame (desktop idle or display asleep)"
                        );
                    }
                }
                continue;
            }
            Err(e)
                if e.code() == DXGI_ERROR_ACCESS_LOST
                    || e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE =>
            {
                let reason = if e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE {
                    "temporarily unavailable (DXGI_ERROR_NOT_CURRENTLY_AVAILABLE)"
                } else {
                    "lost (DXGI_ERROR_ACCESS_LOST)"
                };
                log::warn!("DXGI output duplication {reason}; reopening");
                staging = None;
                drop(dupl);
                let mut reopened = None;
                for _ in 0..50 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                    if let Ok(triple) = open_duplication(monitor_index) {
                        reopened = Some(triple);
                        break;
                    }
                }
                match reopened {
                    Some((d, c, dup)) => {
                        device = d;
                        context = c;
                        dupl = dup;
                    }
                    None => {
                        report_error(
                            &error,
                            CaptureError::Windows(format!(
                                "DXGI duplication {reason} and failed to reopen"
                            )),
                        );
                        return;
                    }
                }
            }
            Err(e) => {
                report_error(
                    &error,
                    CaptureError::Windows(format!("AcquireNextFrame: {e}")),
                );
                return;
            }
        }
    }
}
