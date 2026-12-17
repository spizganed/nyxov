//! Windows DXGI Desktop Duplication capture backend.
//!
//! Enumerates outputs across all DXGI adapters (so hybrid iGPU/dGPU and
//! multi-monitor setups work). Without a `monitor_index` it captures the
//! monitor of the focused window and follows it about once a second, as
//! X11 does; with an index out of range it falls back to the primary
//! output. Captures via `IDXGIOutputDuplication` into a reusable D3D11
//! staging texture, copies BGRA pixels into pooled `Arc<Vec<u8>>` buffers,
//! draws the mouse pointer (Desktop Duplication leaves it out), and sends
//! `CapturedFrame`s over the bounded channel.
//!
//! Lock screen, UAC prompts, sleep, mode switches and session switches
//! give `DXGI_ERROR_ACCESS_LOST`, `E_ACCESSDENIED`,
//! `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE` or `DXGI_ERROR_SESSION_DISCONNECTED`.
//! The backend then tries to duplicate again every 500 ms for as long as it
//! takes, and does not stop with an error.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, TrySendError};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
    DXGI_ERROR_NOT_FOUND, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO, IDXGIAdapter, IDXGIFactory1,
    IDXGIOutput, IDXGIOutput1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromWindow};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::Interface;

use crate::diagnostics::{BackendKind, CapturePath, Diagnostics};
use crate::dxgi_util::{self, Cursor, PointerShape, is_transient};
use crate::frame::{CapturedFrame, FrameData, drm, monotonic_ns};
use crate::pacer::FramePacer;
use crate::pool::pool_take;
use crate::{CaptureError, ErrorSlot, report_error, take_error};

const _: () = {
    assert!(dxgi_util::HR_ACCESS_LOST == DXGI_ERROR_ACCESS_LOST.0);
    assert!(dxgi_util::HR_NOT_CURRENTLY_AVAILABLE == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.0);
    assert!(dxgi_util::HR_SESSION_DISCONNECTED == DXGI_ERROR_SESSION_DISCONNECTED.0);
    assert!(dxgi_util::HR_E_ACCESSDENIED == E_ACCESSDENIED.0);
};

/// Retry period while the desktop cannot be duplicated.
const RETRY: Duration = Duration::from_millis(500);
/// How long other open errors may last before the backend stops.
const FATAL_GRACE: Duration = Duration::from_secs(5);
/// How often "active" checks the monitor of the focused window.
const MONITOR_CHECK: Duration = Duration::from_secs(1);

/// DXGI Desktop Duplication capture for one monitor.
pub struct DxgiCapture {
    fps: u32,
    /// `None`: the monitor of the focused window.
    monitor_index: Option<u32>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    error: ErrorSlot,
    diag: Arc<Mutex<Diagnostics>>,
}

impl DxgiCapture {
    pub fn new(fps: u32, monitor_index: Option<u32>) -> Self {
        let diag = Diagnostics {
            backend: BackendKind::Dxgi,
            path: Some(CapturePath::Shm),
            drm_fourcc: Some(drm::ARGB8888),
            ..Default::default()
        };
        Self {
            fps: fps.max(1),
            monitor_index,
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
        // Validate that we can create a D3D11 device + desktop duplication up
        // front. A locked desktop is no failure: the thread waits for it.
        let dup = match open_duplication(self.monitor_index) {
            Ok(d) => Some(d),
            Err(OpenError::Transient(why)) => {
                log::warn!("dxgi: {why}; waiting for the desktop (lock screen or UAC prompt?)");
                None
            }
            Err(OpenError::Fatal(e)) => return Err(e),
        };
        self.stop.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop);
        let error = Arc::clone(&self.error);
        let diag = Arc::clone(&self.diag);
        let fps = self.fps;
        let monitor_index = self.monitor_index;

        let handle = thread::Builder::new()
            .name("revry-dxgi".into())
            .spawn(move || {
                run_loop(dup, monitor_index, fps, sender, stop, error, diag);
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

/// Why a duplication could not be opened.
enum OpenError {
    /// The desktop is locked, behind UAC, asleep or in another session.
    Transient(String),
    Fatal(CaptureError),
}

impl OpenError {
    fn win(what: &str, e: &windows::core::Error) -> Self {
        if is_transient(e.code().0) {
            Self::Transient(format!("{what}: {e}"))
        } else {
            Self::Fatal(CaptureError::Windows(format!("{what}: {e}")))
        }
    }
}

/// An open duplication of one output.
struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    /// `HMONITOR` of the output (as an integer, so the struct is `Send`).
    monitor: isize,
}

/// The monitor of the focused window. `None` without a focused window
/// (for example on the secure desktop).
fn foreground_monitor() -> Option<isize> {
    // SAFETY: plain user32 queries without pointers.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    Some(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) }.0 as isize)
}

/// Enumerate outputs across all DXGI adapters (handling hybrid iGPU/dGPU and
/// multi-monitor setups). `Some(i)` picks the `i`-th output; `None` picks
/// the output of the focused window. Both fall back to the primary output.
fn find_output(
    monitor_index: Option<u32>,
) -> Result<(IDXGIAdapter, IDXGIOutput, isize), OpenError> {
    // SAFETY: standard DXGI 1.1 factory creation.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| OpenError::win("CreateDXGIFactory1", &e))?;

    // (adapter, output, HMONITOR, at the desktop origin)
    let mut outputs: Vec<(IDXGIAdapter, IDXGIOutput, isize, bool)> = Vec::new();
    let mut adapter_idx = 0u32;
    loop {
        let adapter1 = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(OpenError::win(&format!("EnumAdapters1({adapter_idx})"), &e)),
        };
        let adapter: IDXGIAdapter = adapter1
            .cast()
            .map_err(|e| OpenError::win("IDXGIAdapter cast", &e))?;

        let mut output_idx = 0u32;
        loop {
            let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => {
                    return Err(OpenError::win(
                        &format!("EnumOutputs({adapter_idx}, {output_idx})"),
                        &e,
                    ));
                }
            };
            let desc = unsafe { output.GetDesc() }
                .map_err(|e| OpenError::win("IDXGIOutput::GetDesc", &e))?;
            let r = desc.DesktopCoordinates;
            let primary = r.left == 0 && r.top == 0;
            outputs.push((adapter.clone(), output, desc.Monitor.0 as isize, primary));
            output_idx += 1;
        }
        adapter_idx += 1;
    }

    let chosen = match monitor_index {
        Some(i) => {
            let hit = outputs.get(i as usize).cloned();
            if hit.is_none() {
                log::warn!(
                    "dxgi: monitor_index={i} out of range (found {}); falling back to primary output",
                    outputs.len()
                );
            }
            hit
        }
        None => foreground_monitor().and_then(|m| outputs.iter().find(|o| o.2 == m).cloned()),
    };
    chosen
        .or_else(|| outputs.iter().find(|o| o.3).cloned())
        .or_else(|| outputs.first().cloned())
        .map(|(a, o, m, _)| (a, o, m))
        .ok_or_else(|| {
            OpenError::Fatal(CaptureError::Windows(
                "no DXGI display outputs found on any adapter".into(),
            ))
        })
}

fn open_duplication(monitor_index: Option<u32>) -> Result<Duplication, OpenError> {
    let (adapter, output, monitor) = find_output(monitor_index)?;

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
    .map_err(|e| OpenError::win("D3D11CreateDevice", &e))?;

    let fatal = |m: &str| OpenError::Fatal(CaptureError::Windows(m.into()));
    let device = device.ok_or_else(|| fatal("null D3D11 device"))?;
    let context = context.ok_or_else(|| fatal("null D3D11 context"))?;

    // `DuplicateOutput1` with only BGRA8 makes DWM tonemap an HDR desktop
    // to SDR. It needs Windows 10 1703 and per-monitor DPI awareness, which
    // the daemon has no manifest for, so it is set for this call only. On
    // any failure plain `DuplicateOutput` is tried.
    let dupl1 = output.cast::<IDXGIOutput5>().and_then(|o5| unsafe {
        let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let r = o5.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]);
        if !prev.is_invalid() {
            SetThreadDpiAwarenessContext(prev);
        }
        r
    });
    let dupl = match dupl1 {
        Ok(d) => d,
        Err(e1) => {
            log::debug!("dxgi: DuplicateOutput1: {e1}; trying DuplicateOutput");
            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| OpenError::win("IDXGIOutput1 cast", &e))?;
            unsafe { output1.DuplicateOutput(&device) }
                .map_err(|e| OpenError::win("DuplicateOutput", &e))?
        }
    };
    // The staging copy is BGRA8; another format (FP16 on an HDR desktop
    // via plain `DuplicateOutput`) would only give black frames.
    let format = unsafe { dupl.GetDesc() }.ModeDesc.Format;
    if format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return Err(fatal(&format!(
            "desktop duplication format {} is not BGRA8 (HDR desktop without \
             DuplicateOutput1?); turn off HDR for this monitor or update Windows",
            format.0
        )));
    }
    if let Ok(o6) = output.cast::<IDXGIOutput6>()
        && let Ok(desc) = unsafe { o6.GetDesc1() }
    {
        let hdr = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        log::info!(
            "dxgi: output {}-bit, color space {}{}",
            desc.BitsPerColor,
            desc.ColorSpace.0,
            if hdr { " (HDR)" } else { "" }
        );
    }

    Ok(Duplication {
        device,
        context,
        dupl,
        monitor,
    })
}

fn make_staging(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, CaptureError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..Default::default()
    };

    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
        .map_err(|e| CaptureError::Windows(format!("CreateTexture2D staging: {e}")))?;
    tex.ok_or_else(|| CaptureError::Windows("null staging texture".into()))
}

/// Takes the pointer position and shape from a frame. Must run before
/// `ReleaseFrame`. `true` when the drawn pointer changed.
fn update_cursor(
    dupl: &IDXGIOutputDuplication,
    info: &DXGI_OUTDUPL_FRAME_INFO,
    cursor: &mut Cursor,
) -> bool {
    if info.LastMouseUpdateTime == 0 {
        return false;
    }
    let pos = info.PointerPosition;
    let visible = pos.Visible.as_bool();
    let (x, y) = (pos.Position.x, pos.Position.y);
    let mut changed = visible != cursor.visible || (visible && (x, y) != (cursor.x, cursor.y));
    cursor.visible = visible;
    if visible {
        cursor.x = x;
        cursor.y = y;
    }
    let size = info.PointerShapeBufferSize;
    if size > 0 {
        let mut data = vec![0u8; size as usize];
        let mut needed = 0u32;
        let mut si = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        // SAFETY: `data` has `size` writable bytes.
        match unsafe {
            dupl.GetFramePointerShape(size, data.as_mut_ptr().cast(), &mut needed, &mut si)
        } {
            Ok(()) => {
                cursor.shape = PointerShape::new(si.Type, si.Width, si.Height, si.Pitch, data);
                changed = true;
            }
            Err(e) => log::debug!("dxgi: GetFramePointerShape: {e}"),
        }
    }
    changed && cursor.shape.is_some()
}

/// Copies the mapped staging texture into a pooled buffer, draws the
/// pointer and sends the frame. A frame that reaches the channel takes its
/// slot in `pacer`. `false`: the consumer is gone.
#[allow(clippy::too_many_arguments)]
fn send_frame(
    context: &ID3D11DeviceContext,
    st: &ID3D11Texture2D,
    (w, h): (u32, u32),
    cursor: &Cursor,
    pool: &mut Vec<Arc<Vec<u8>>>,
    (pts_ns, pacer): (u64, &mut FramePacer),
    sender: &Sender<CapturedFrame>,
    diag: &Mutex<Diagnostics>,
) -> Result<bool, CaptureError> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|e| CaptureError::Windows(format!("Map staging: {e}")))?;

    let row_bytes = (w as usize) * 4;
    let pitch = mapped.RowPitch as usize;
    let i = pool_take(pool, row_bytes * (h as usize));
    let buf = Arc::get_mut(&mut pool[i]).expect("pool_take returns a free buffer");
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
    cursor.blend(buf, w, h, row_bytes);

    let frame = CapturedFrame {
        width: w,
        height: h,
        format: drm::ARGB8888,
        spa_format: None,
        pts_ns,
        data: FrameData::Shm {
            bytes: Arc::clone(&pool[i]),
            stride: row_bytes as u32,
        },
    };

    match sender.try_send(frame) {
        Ok(()) => {
            pacer.accept(pts_ns);
            if let Ok(mut d) = diag.lock() {
                d.frames += 1;
                d.width = w;
                d.height = h;
            }
        }
        Err(TrySendError::Full(_)) => {
            if let Ok(mut d) = diag.lock() {
                d.dropped += 1;
                d.channel_full += 1;
            }
        }
        Err(TrySendError::Disconnected(_)) => return Ok(false),
    }
    Ok(true)
}

fn run_loop(
    mut dup: Option<Duplication>,
    monitor_index: Option<u32>,
    fps: u32,
    sender: Sender<CapturedFrame>,
    stop: Arc<AtomicBool>,
    error: ErrorSlot,
    diag: Arc<Mutex<Diagnostics>>,
) {
    // The consumer's pacer is the authority on which frame fills a slot.
    // This copy sees the same frames in the same order (every frame that
    // reaches the channel), and SHM frames never give a slot back, so it
    // drops exactly the frames that the consumer drops: before the copy, so
    // a monitor above the target rate costs no copies.
    let mut pacer = FramePacer::new(fps);
    let mut staging: Option<(u32, u32, ID3D11Texture2D)> = None;
    let mut cursor = Cursor::default();
    let mut pool: Vec<Arc<Vec<u8>>> = Vec::new();
    // The staging texture or the pointer changed since the last sent frame.
    let mut dirty = false;
    let mut got_first = false;
    let mut idle_timeouts: u32 = 0;
    let timeout_ms = (1000 / fps.max(1)).clamp(5, 50);
    let mut fatal_since: Option<Instant> = None;
    let mut next_monitor_check = Instant::now() + MONITOR_CHECK;
    let mut last_fg = foreground_monitor();

    while !stop.load(Ordering::Relaxed) {
        let Some(d) = dup.as_ref() else {
            // Lost or never had the desktop: try again until it comes back.
            match open_duplication(monitor_index) {
                Ok(n) => {
                    log::info!("dxgi: desktop duplication resumed");
                    dup = Some(n);
                    fatal_since = None;
                    continue;
                }
                Err(OpenError::Transient(_)) => fatal_since = None,
                Err(OpenError::Fatal(e)) => {
                    if fatal_since.get_or_insert_with(Instant::now).elapsed() >= FATAL_GRACE {
                        report_error(&error, e);
                        return;
                    }
                }
            }
            thread::sleep(RETRY);
            continue;
        };

        // "active": follow the focused window to another monitor.
        if monitor_index.is_none() && Instant::now() >= next_monitor_check {
            next_monitor_check = Instant::now() + MONITOR_CHECK;
            let fg = foreground_monitor();
            if fg.is_some() && fg != last_fg {
                let current = d.monitor;
                if fg == Some(current) {
                    last_fg = fg;
                } else {
                    // `last_fg` moves only once the switch worked, so a
                    // failed one is tried again at the next check.
                    match open_duplication(None) {
                        Ok(n) if n.monitor != current => {
                            last_fg = fg;
                            log::info!(
                                "dxgi: the focused window moved to another monitor; capture follows"
                            );
                            dup = Some(n);
                            staging = None;
                            cursor = Cursor::default();
                            dirty = false;
                            continue;
                        }
                        Ok(_) => last_fg = fg,
                        Err(OpenError::Transient(e)) => log::debug!("dxgi: monitor switch: {e}"),
                        Err(OpenError::Fatal(e)) => log::debug!("dxgi: monitor switch: {e}"),
                    }
                }
            }
        }

        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let res = unsafe {
            d.dupl
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        };

        match res {
            Ok(()) => {
                if update_cursor(&d.dupl, &info, &mut cursor) {
                    dirty = true;
                }
                // `LastPresentTime == 0`: pointer-only update, the desktop
                // image did not change.
                let acquired = resource
                    .filter(|_| info.LastPresentTime != 0)
                    .and_then(|r| r.cast::<ID3D11Texture2D>().ok());
                let copied = acquired.map(|tex| {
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
                        staging = Some((w, h, make_staging(&d.device, w, h)?));
                    }
                    let st = &staging.as_ref().unwrap().2;
                    unsafe { d.context.CopyResource(st, &tex) };
                    Ok::<(), CaptureError>(())
                });
                let _ = unsafe { d.dupl.ReleaseFrame() };
                match copied {
                    Some(Err(e)) => {
                        report_error(&error, e);
                        return;
                    }
                    Some(Ok(())) => dirty = true,
                    None => {}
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
            }
            Err(e) if is_transient(e.code().0) => {
                log::warn!(
                    "dxgi: desktop duplication lost ({e}); retrying every {} ms",
                    RETRY.as_millis()
                );
                dup = None;
                staging = None;
                cursor = Cursor::default();
                dirty = false;
                continue;
            }
            Err(e) => {
                report_error(
                    &error,
                    CaptureError::Windows(format!("AcquireNextFrame: {e}")),
                );
                return;
            }
        }

        // A frame that the pacer drops stays dirty and goes out in a later
        // slot, so the last desktop image and pointer position are not lost.
        // No new image (an AcquireNextFrame timeout): nothing goes out, and
        // the consumer repeats the last frame.
        let Some((w, h, st)) = staging.as_ref().filter(|_| dirty) else {
            continue;
        };
        let pts_ns = monotonic_ns();
        if pacer.slot_for(pts_ns).is_none() {
            continue;
        }
        dirty = false;
        match send_frame(
            &d.context,
            st,
            (*w, *h),
            &cursor,
            &mut pool,
            (pts_ns, &mut pacer),
            &sender,
            &diag,
        ) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                report_error(&error, e);
                return;
            }
        }
    }
}
