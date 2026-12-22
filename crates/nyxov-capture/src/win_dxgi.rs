//! Windows DXGI Desktop Duplication capture backend.
//!
//! Enumerates outputs across all DXGI adapters (so hybrid iGPU/dGPU and
//! multi-monitor setups work). Without a `monitor_index` it captures the
//! monitor of the focused window and follows it about once a second, as
//! X11 does; with an index out of range it falls back to the primary
//! output. Captures via `IDXGIOutputDuplication` and draws the mouse
//! pointer (Desktop Duplication leaves it out). Two frame kinds:
//! - CPU (default): a staging texture, copied into pooled `Arc<Vec<u8>>`
//!   buffers.
//! - GPU (`set_gpu_frames`): pooled D3D11 textures that the encoder copies
//!   on the same device. Only the pointer rectangle goes through the CPU.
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
use windows::Win32::Foundation::{E_ACCESSDENIED, LUID};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_SESSION_DISCONNECTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    IDXGIAdapter, IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutput5, IDXGIOutput6,
    IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromWindow};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::Interface;

use crate::diagnostics::{BackendKind, CapturePath, Diagnostics};
use crate::dxgi_util::{self, Cursor, PointerShape, is_device_lost, is_transient};
use crate::frame::{BufferHold, CapturedFrame, FrameData, drm, monotonic_ns};
use crate::pacer::FramePacer;
use crate::pool::{POOL_MAX, pool_take};
use crate::{CaptureError, ErrorSlot, report_error, take_error};

const _: () = {
    assert!(dxgi_util::HR_NOT_FOUND == DXGI_ERROR_NOT_FOUND.0);
    assert!(dxgi_util::HR_DEVICE_REMOVED == DXGI_ERROR_DEVICE_REMOVED.0);
    assert!(dxgi_util::HR_DEVICE_RESET == DXGI_ERROR_DEVICE_RESET.0);
    assert!(dxgi_util::HR_ACCESS_LOST == DXGI_ERROR_ACCESS_LOST.0);
    assert!(dxgi_util::HR_NOT_CURRENTLY_AVAILABLE == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.0);
    assert!(dxgi_util::HR_SESSION_DISCONNECTED == DXGI_ERROR_SESSION_DISCONNECTED.0);
    assert!(dxgi_util::HR_E_ACCESSDENIED == E_ACCESSDENIED.0);
};

/// Retry period while the desktop cannot be duplicated.
const RETRY: Duration = Duration::from_millis(500);
/// How long other open errors may last before the backend stops.
const FATAL_GRACE: Duration = Duration::from_secs(5);
/// Poll period for a new image when the desktop is still.
const POLL_NS: u64 = 4_000_000;
/// How often "active" checks the monitor of the focused window.
pub(crate) const MONITOR_CHECK: Duration = Duration::from_secs(1);

/// DXGI Desktop Duplication capture for one monitor.
pub struct DxgiCapture {
    fps: u32,
    /// `None`: the monitor of the focused window.
    monitor_index: Option<u32>,
    stop: Arc<AtomicBool>,
    /// Send D3D11 textures instead of CPU copies (see `set_gpu_frames`).
    gpu: Arc<AtomicBool>,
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
            gpu: Arc::new(AtomicBool::new(false)),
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
        let dup = match open_duplication(self.monitor_index, None) {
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
        let gpu = Arc::clone(&self.gpu);
        let fps = self.fps;
        let monitor_index = self.monitor_index;

        let handle = thread::Builder::new()
            .name("nyxov-dxgi".into())
            .spawn(move || {
                nyxov_core::debug::set_thread_priority("capture");
                run_loop(dup, monitor_index, fps, sender, stop, gpu, error, diag);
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

    /// `true`: send frames as D3D11 textures ([`FrameData::D3d11`]) that
    /// the consumer copies on the GPU. `false`: CPU copies. The running
    /// capture switches at the next frame.
    pub fn set_gpu_frames(&self, on: bool) {
        if self.gpu.swap(on, Ordering::Relaxed) != on {
            log::info!("dxgi: {} frames", if on { "GPU (D3D11)" } else { "CPU" });
            if let Ok(mut d) = self.diag.lock() {
                d.path = Some(if on {
                    CapturePath::DmaBuf
                } else {
                    CapturePath::Shm
                });
            }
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
pub(crate) enum OpenError {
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

/// A D3D11 device on one adapter.
#[derive(Clone)]
pub(crate) struct D3d {
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    adapter: LUID,
}

/// An open duplication of one output.
struct Duplication {
    factory: IDXGIFactory1,
    d3d: D3d,
    dupl: IDXGIOutputDuplication,
    /// `HMONITOR` of the output (as an integer, so the struct is `Send`).
    monitor: isize,
}

/// The monitor of the focused window. `None` without a focused window
/// (for example on the secure desktop).
pub(crate) fn foreground_monitor() -> Option<isize> {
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
pub(crate) fn find_output(
    monitor_index: Option<u32>,
) -> Result<(IDXGIFactory1, IDXGIAdapter, IDXGIOutput, isize), OpenError> {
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
        .map(|(a, o, m, _)| (factory, a, o, m))
        .ok_or_else(|| OpenError::Transient("no DXGI display outputs found on any adapter".into()))
}

/// Duplicates an output. `reuse`: a device to keep when the output is on
/// its adapter. A new device makes the consumer open its encoder again,
/// which empties the replay buffer (GPU frames).
fn open_duplication(
    monitor_index: Option<u32>,
    reuse: Option<&D3d>,
) -> Result<Duplication, OpenError> {
    let (factory, adapter, output, monitor) = find_output(monitor_index)?;
    let d3d = device_for(&adapter, reuse)?;
    let device = &d3d.device;
    let fatal = |m: &str| OpenError::Fatal(CaptureError::Windows(m.into()));

    // `DuplicateOutput1` with only BGRA8 makes DWM tonemap an HDR desktop
    // to SDR. It needs Windows 10 1703 and per-monitor DPI awareness, which
    // the daemon has no manifest for, so it is set for this call only. On
    // any failure plain `DuplicateOutput` is tried.
    let dupl1 = output.cast::<IDXGIOutput5>().and_then(|o5| unsafe {
        let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let r = o5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]);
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
            unsafe { output1.DuplicateOutput(device) }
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
        factory,
        d3d,
        dupl,
        monitor,
    })
}

/// `reuse` when it is on `adapter` and still works, else a new device.
pub(crate) fn device_for(adapter: &IDXGIAdapter, reuse: Option<&D3d>) -> Result<D3d, OpenError> {
    let luid = unsafe { adapter.GetDesc() }
        .map_err(|e| OpenError::win("IDXGIAdapter::GetDesc", &e))?
        .AdapterLuid;
    // SAFETY: a plain query on a live device.
    let works = |r: &&D3d| unsafe { r.device.GetDeviceRemovedReason() }.is_ok();
    match reuse.filter(|r| r.adapter == luid).filter(works) {
        Some(r) => Ok(r.clone()),
        None => create_device(adapter, luid),
    }
}

/// A D3D11 device on `adapter`. The capture thread and the encoder use
/// its immediate context, so D3D11 serializes the calls.
fn create_device(adapter: &IDXGIAdapter, luid: LUID) -> Result<D3d, OpenError> {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    // SAFETY: D3D11 requires `D3D_DRIVER_TYPE_UNKNOWN` when an explicit
    // `IDXGIAdapter` is passed.
    unsafe {
        D3D11CreateDevice(
            Some(adapter),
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
    match context.cast::<ID3D11Multithread>() {
        // SAFETY: a plain flag on a live context.
        Ok(mt) => unsafe {
            let _ = mt.SetMultithreadProtected(true);
        },
        Err(e) => log::warn!("dxgi: no ID3D11Multithread: {e}"),
    }
    Ok(D3d {
        device,
        context,
        adapter: luid,
    })
}

/// A BGRA texture: `gpu` a GPU texture that the encoder can take, else a
/// staging texture that the CPU reads.
pub(crate) fn make_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    gpu: bool,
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
        Usage: if gpu {
            D3D11_USAGE_DEFAULT
        } else {
            D3D11_USAGE_STAGING
        },
        BindFlags: if gpu {
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32
        } else {
            0
        },
        CPUAccessFlags: if gpu {
            0
        } else {
            D3D11_CPU_ACCESS_READ.0 as u32
        },
        ..Default::default()
    };

    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }
        .map_err(|e| CaptureError::Windows(format!("CreateTexture2D: {e}")))?;
    tex.ok_or_else(|| CaptureError::Windows("null texture".into()))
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

/// Copies the mapped staging texture into a pooled buffer and draws the
/// pointer.
pub(crate) fn cpu_frame(
    context: &ID3D11DeviceContext,
    st: &ID3D11Texture2D,
    (w, h): (u32, u32),
    cursor: &Cursor,
    pool: &mut Vec<Arc<Vec<u8>>>,
) -> Result<FrameData, CaptureError> {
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
    Ok(FrameData::Shm {
        bytes: Arc::clone(&pool[i]),
        stride: row_bytes as u32,
    })
}

/// Textures for GPU frames. A frame holds its texture until the consumer
/// has queued its copy.
#[derive(Default)]
pub(crate) struct TexturePool {
    size: (u32, u32),
    textures: Vec<(ID3D11Texture2D, Arc<()>)>,
    /// Staging texture for the pointer rectangle, and its size.
    pointer: Option<(u32, u32, ID3D11Texture2D)>,
    pointer_buf: Vec<u8>,
}

impl TexturePool {
    /// A texture that no frame holds. `None`: all are in use.
    pub(crate) fn take(
        &mut self,
        device: &ID3D11Device,
        (w, h): (u32, u32),
    ) -> Result<Option<(ID3D11Texture2D, BufferHold)>, CaptureError> {
        if self.size != (w, h) {
            self.textures.clear();
            self.size = (w, h);
        }
        let i = match self
            .textures
            .iter()
            .position(|(_, a)| Arc::strong_count(a) == 1)
        {
            Some(i) => i,
            None if self.textures.len() < POOL_MAX => {
                self.textures
                    .push((make_texture(device, w, h, true)?, Arc::new(())));
                self.textures.len() - 1
            }
            None => return Ok(None),
        };
        let (t, a) = &self.textures[i];
        Ok(Some((t.clone(), BufferHold::new(Box::new(Arc::clone(a))))))
    }

    /// Draws the pointer into `tex`. Only the pointer rectangle goes to
    /// the CPU and back.
    fn draw_pointer(
        &mut self,
        d: &D3d,
        tex: &ID3D11Texture2D,
        (w, h): (u32, u32),
        cursor: &Cursor,
    ) -> Result<(), CaptureError> {
        let Some((x, y, rw, rh)) = cursor.rect(w, h) else {
            return Ok(());
        };
        if self
            .pointer
            .as_ref()
            .is_none_or(|(pw, ph, _)| (*pw, *ph) != (rw, rh))
        {
            self.pointer = Some((rw, rh, make_texture(&d.device, rw, rh, false)?));
        }
        let st = &self.pointer.as_ref().expect("set above").2;
        let rect = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + rw,
            bottom: y + rh,
            back: 1,
        };
        let row = rw as usize * 4;
        self.pointer_buf.resize(row * rh as usize, 0);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures are BGRA8 on `d.device`; `rect` lies inside
        // `tex` (`Cursor::rect` clips it) and has the size of `st`.
        unsafe {
            d.context.CopySubresourceRegion(
                st,
                0,
                0,
                0,
                0,
                tex,
                0,
                Some(&rect as *const D3D11_BOX),
            );
            d.context
                .Map(st, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| CaptureError::Windows(format!("Map pointer: {e}")))?;
            let src = mapped.pData as *const u8;
            for r in 0..rh as usize {
                std::ptr::copy_nonoverlapping(
                    src.add(r * mapped.RowPitch as usize),
                    self.pointer_buf.as_mut_ptr().add(r * row),
                    row,
                );
            }
            d.context.Unmap(st, 0);
        }
        cursor.blend_at(&mut self.pointer_buf, (x, y), rw, rh, row);
        // SAFETY: `pointer_buf` holds `rh` rows of `row` bytes.
        unsafe {
            d.context.UpdateSubresource(
                tex,
                0,
                Some(&rect as *const D3D11_BOX),
                self.pointer_buf.as_ptr().cast(),
                row as u32,
                0,
            )
        };
        Ok(())
    }
}

/// Copies the last desktop image into a pool texture and draws the
/// pointer. `None`: the consumer holds every pool texture.
fn gpu_frame(
    d: &D3d,
    latest: &ID3D11Texture2D,
    size: (u32, u32),
    cursor: &Cursor,
    textures: &mut TexturePool,
) -> Result<Option<FrameData>, CaptureError> {
    let Some((texture, hold)) = textures.take(&d.device, size)? else {
        return Ok(None);
    };
    // SAFETY: same size and format, both on `d.device`.
    unsafe { d.context.CopyResource(&texture, latest) };
    textures.draw_pointer(d, &texture, size, cursor)?;
    Ok(Some(FrameData::D3d11 { texture, hold }))
}

/// Sends a frame. A frame that reaches the channel takes its slot in
/// `pacer`. A full channel (`data` is `None`: the pool is used up, which
/// means the same) sets `dirty` again, so the image goes out in a later
/// slot. `false`: the consumer is gone.
pub(crate) fn deliver(
    data: Option<FrameData>,
    (w, h): (u32, u32),
    (pts_ns, pacer): (u64, &mut FramePacer),
    sender: &Sender<CapturedFrame>,
    diag: &Mutex<Diagnostics>,
    dirty: &mut bool,
) -> bool {
    let sent = data.map(|data| {
        sender.try_send(CapturedFrame {
            width: w,
            height: h,
            format: drm::ARGB8888,
            spa_format: None,
            pts_ns,
            data,
        })
    });
    match sent {
        Some(Ok(())) => {
            pacer.accept(pts_ns);
            if let Ok(mut d) = diag.lock() {
                d.frames += 1;
                d.width = w;
                d.height = h;
            }
        }
        Some(Err(TrySendError::Full(_))) | None => {
            *dirty = true;
            if let Ok(mut d) = diag.lock() {
                d.dropped += 1;
                d.channel_full += 1;
            }
        }
        Some(Err(TrySendError::Disconnected(_))) => return false,
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn run_loop(
    mut dup: Option<Duplication>,
    monitor_index: Option<u32>,
    fps: u32,
    sender: Sender<CapturedFrame>,
    stop: Arc<AtomicBool>,
    gpu: Arc<AtomicBool>,
    error: ErrorSlot,
    diag: Arc<Mutex<Diagnostics>>,
) {
    // The consumer's pacer is the authority on which frame fills a slot.
    // This copy sees the same frames in the same order (every frame that
    // reaches the channel), and DXGI frames never give a slot back, so it
    // drops exactly the frames that the consumer drops: before the copy, so
    // a monitor above the target rate costs no copies.
    let mut pacer = FramePacer::new(fps);
    // The last desktop image: width, height, GPU texture (else staging),
    // texture.
    let mut staging: Option<(u32, u32, bool, ID3D11Texture2D)> = None;
    let mut cursor = Cursor::default();
    let mut pool: Vec<Arc<Vec<u8>>> = Vec::new();
    let mut textures = TexturePool::default();
    // The device of a lost duplication, to use again.
    let mut spare: Option<D3d> = None;
    // No acquire before this time (ns): the last poll found no new image.
    let mut next_poll = 0u64;
    // The last slot that found the channel full.
    let mut full_slot: Option<u64> = None;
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
            match open_duplication(monitor_index, spare.as_ref()) {
                Ok(n) => {
                    log::info!("dxgi: desktop duplication resumed");
                    spare = None;
                    dup = Some(n);
                    fatal_since = None;
                    continue;
                }
                Err(OpenError::Transient(_)) => fatal_since = None,
                Err(OpenError::Fatal(e)) => {
                    // A removed device (GPU reset) fails here: do not keep it.
                    spare = None;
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
                    match open_duplication(None, Some(&d.d3d)) {
                        Ok(n) if n.monitor != current => {
                            last_fg = fg;
                            log::info!(
                                "dxgi: the focused window moved to another monitor; capture follows"
                            );
                            dup = Some(n);
                            staging = None;
                            textures = TexturePool::default();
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

        // Acquire only when a frame can go out: no free slot yet, or the
        // consumer is behind. A monitor above the target rate presents more
        // often than the pacer takes frames, and AcquireNextFrame holds the
        // device lock while it waits, which blocks the encoder's copy.
        // DXGI keeps the newest image, so a later acquire gets it.
        if got_first {
            let now = monotonic_ns();
            let at = if sender.is_full() {
                now + 2_000_000
            } else if pacer.slot_for(now).is_none() {
                // The next slot takes a frame from its midpoint on.
                pacer.last_slot().map_or(now, |l| {
                    pacer.slot_ns(l + 1).saturating_sub(pacer.period_ns() / 2)
                })
            } else {
                now
            }
            .max(next_poll);
            if at > now {
                thread::sleep(Duration::from_nanos((at - now).clamp(500_000, 20_000_000)));
                continue;
            }
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // After the first frame, never wait in AcquireNextFrame: it holds
        // the device lock while it waits, which blocks the encoder.
        let wait_ms = if got_first { 0 } else { timeout_ms };
        let res = unsafe { d.dupl.AcquireNextFrame(wait_ms, &mut info, &mut resource) };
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
                    let gpu = gpu.load(Ordering::Relaxed);
                    let need_new = staging
                        .as_ref()
                        .is_none_or(|(sw, sh, sg, _)| (*sw, *sh, *sg) != (w, h, gpu));
                    if need_new {
                        staging = Some((w, h, gpu, make_texture(&d.d3d.device, w, h, gpu)?));
                    }
                    let st = &staging.as_ref().unwrap().3;
                    unsafe { d.d3d.context.CopyResource(st, &tex) };
                    Ok::<(), CaptureError>(())
                });
                let _ = unsafe { d.dupl.ReleaseFrame() };
                match copied {
                    Some(Err(e)) => {
                        log::warn!(
                            "dxgi: frame copy failed ({e}); rebuilding duplication in {} ms",
                            RETRY.as_millis()
                        );
                        dup = None;
                        spare = None;
                        staging = None;
                        textures = TexturePool::default();
                        cursor = Cursor::default();
                        dirty = false;
                        got_first = false;
                        continue;
                    }
                    Some(Ok(())) => dirty = true,
                    None => {}
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                // Check if display topology or HDR mode changed under us.
                // SAFETY: `d.factory` is a live IDXGIFactory1.
                if unsafe { !d.factory.IsCurrent().as_bool() } {
                    log::info!(
                        "dxgi: DXGI factory is no longer current (display/HDR change); rebuilding"
                    );
                    let prev = dup.take().map(|d| d.d3d);
                    spare = prev;
                    staging = None;
                    textures = TexturePool::default();
                    cursor = Cursor::default();
                    dirty = false;
                    got_first = false;
                    continue;
                }
                // No new image: poll again in a few ms, not in a tight loop.
                if got_first {
                    next_poll = monotonic_ns() + POLL_NS;
                }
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
                let prev = dup.take().map(|d| d.d3d);
                spare = if is_device_lost(e.code().0) {
                    None
                } else {
                    prev
                };
                staging = None;
                textures = TexturePool::default();
                cursor = Cursor::default();
                dirty = false;
                got_first = false;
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
        let Some(&(w, h, on_gpu, ref st)) = staging.as_ref().filter(|_| dirty) else {
            continue;
        };
        let pts_ns = monotonic_ns();
        let Some(slot) = pacer.slot_for(pts_ns) else {
            continue;
        };
        // The consumer is behind: keep the image for a later slot, and
        // count the slot once, not once per present.
        if sender.is_full() {
            if full_slot != Some(slot) {
                full_slot = Some(slot);
                if let Ok(mut d) = diag.lock() {
                    d.dropped += 1;
                    d.channel_full += 1;
                }
            }
            continue;
        }
        dirty = false;
        let data = if on_gpu {
            gpu_frame(&d.d3d, st, (w, h), &cursor, &mut textures)
        } else {
            cpu_frame(&d.d3d.context, st, (w, h), &cursor, &mut pool).map(Some)
        };
        match data {
            Ok(data) => {
                if !deliver(
                    data,
                    (w, h),
                    (pts_ns, &mut pacer),
                    &sender,
                    &diag,
                    &mut dirty,
                ) {
                    return;
                }
            }
            Err(e) => {
                log::warn!(
                    "dxgi: frame readback failed ({e}); rebuilding duplication in {} ms",
                    RETRY.as_millis()
                );
                dup = None;
                spare = None;
                staging = None;
                textures = TexturePool::default();
                cursor = Cursor::default();
                dirty = false;
                got_first = false;
                continue;
            }
        }
    }
}
