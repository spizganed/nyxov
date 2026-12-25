//! Windows Graphics Capture (WGC) backend, the Windows default.
//!
//! DXGI Desktop Duplication adds GPU work to every present of every app
//! while it runs. WGC gets the desktop image from the compositor, so a
//! game pays much less. Windows draws the pointer. On Windows 11 the
//! yellow capture border is turned off, and on 24H2 `MinUpdateInterval`
//! caps the update rate at the source. Both are skipped where Windows has
//! no support.
//!
//! Monitor choice, the D3D11 device and the frame kinds (CPU copies, or
//! D3D11 textures with `set_gpu_frames`) are the same as in `win_dxgi`.
//! A GPU frame is the surface of WGC itself, with no copy, while the
//! consumer holds only a few of them (see [`MAX_SENT`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
    GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::Interface;

use crate::diagnostics::{BackendKind, CapturePath, Diagnostics};
use crate::dxgi_util::Cursor;
use crate::frame::{BufferHold, CapturedFrame, FrameData, drm, monotonic_ns};
use crate::pacer::FramePacer;
use crate::win_dxgi::{
    D3d, MONITOR_CHECK, OpenError, TexturePool, cpu_frame, deliver, device_for, find_output,
    foreground_monitor, make_texture,
};
use crate::{CaptureError, ErrorSlot, report_error, take_error};

/// WGC surfaces that the consumer may hold: about 5 in NVENC, the last one for
/// repeats and a short stall. Above that a frame is a copy, so the compositor
/// always has a free buffer.
const MAX_SENT: usize = 8;
/// Frame pool buffers: the consumer holds up to [`MAX_SENT`], the backend the
/// newest frame, and the compositor fills the others.
const BUFFERS: i32 = MAX_SENT as i32 + 3;
/// Pause while the consumer is behind.
const POLL: Duration = Duration::from_millis(2);
/// The longest sleep without a new frame: a still screen gives none, and the
/// loop must see a stop and a monitor change.
const IDLE: Duration = Duration::from_millis(50);

fn win(what: &str) -> impl Fn(windows::core::Error) -> CaptureError + '_ {
    move |e| CaptureError::Windows(format!("{what}: {e}"))
}

impl From<OpenError> for CaptureError {
    fn from(e: OpenError) -> Self {
        match e {
            OpenError::Transient(m) => Self::Windows(m),
            OpenError::Fatal(e) => e,
        }
    }
}

impl From<CaptureError> for OpenError {
    fn from(e: CaptureError) -> Self {
        Self::Fatal(e)
    }
}

/// `true` when this Windows has WGC (Windows 10 1903 and later).
pub fn supported() -> bool {
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

/// WGC capture of one monitor.
pub struct WgcCapture {
    fps: u32,
    /// `None`: the monitor of the focused window.
    monitor_index: Option<u32>,
    stop: Arc<AtomicBool>,
    gpu: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    error: ErrorSlot,
    diag: Arc<Mutex<Diagnostics>>,
}

impl WgcCapture {
    pub fn new(fps: u32, monitor_index: Option<u32>) -> Self {
        let diag = Diagnostics {
            backend: BackendKind::Wgc,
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
        request_borderless();
        self.stop.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop);
        let error = Arc::clone(&self.error);
        let diag = Arc::clone(&self.diag);
        let gpu = Arc::clone(&self.gpu);
        let (fps, monitor_index) = (self.fps, self.monitor_index);
        // The WinRT objects stay on the capture thread (they are not
        // `Send`); it reports the open result back.
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let handle = thread::Builder::new()
            .name("nyxov-wgc".into())
            .spawn(move || {
                nyxov_core::debug::set_thread_priority("capture");
                let session = match Session::open(monitor_index, None, fps) {
                    Ok(s) => {
                        let _ = opened_tx.send(Ok(()));
                        s
                    }
                    Err(e) => {
                        let _ = opened_tx.send(Err(e.into()));
                        return;
                    }
                };
                if let Err(e) = run_loop(session, monitor_index, fps, &sender, &stop, &gpu, &diag) {
                    report_error(&error, e);
                }
            })
            .map_err(CaptureError::Io)?;
        let opened = opened_rx
            .recv()
            .unwrap_or_else(|_| Err(CaptureError::Windows("the capture thread died".into())));
        if let Err(e) = opened {
            let _ = handle.join();
            return Err(e);
        }
        self.thread = Some(handle);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }

    /// See [`crate::win_dxgi::DxgiCapture::set_gpu_frames`].
    pub fn set_gpu_frames(&self, on: bool) {
        if self.gpu.swap(on, Ordering::Relaxed) != on {
            log::info!("wgc: {} frames", if on { "GPU (D3D11)" } else { "CPU" });
            if let Ok(mut d) = self.diag.lock() {
                d.path = Some(if on {
                    CapturePath::DmaBuf
                } else {
                    CapturePath::Shm
                });
            }
        }
    }

    /// A DXGI capture with the same settings, for a start that failed.
    pub fn to_dxgi(&self) -> crate::win_dxgi::DxgiCapture {
        let d = crate::win_dxgi::DxgiCapture::new(self.fps, self.monitor_index);
        d.set_gpu_frames(self.gpu.load(Ordering::Relaxed));
        d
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

impl Drop for WgcCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Windows answered the request for a capture without its yellow border.
static BORDER_ANSWERED: AtomicBool = AtomicBool::new(false);

/// Ask once per process for a capture without the border. Unpackaged apps get
/// the answer at once and older Windows has no such call. In the Store package
/// Windows asks the user: the recording starts with the border then, and
/// `run_loop` takes it off after the answer.
fn request_borderless() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let ask = move || {
            match GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
                .and_then(|op| op.join())
            {
                Ok(s) => log::info!("wgc: borderless access {s:?}"),
                Err(e) => log::debug!("wgc: borderless access: {e}"),
            }
            BORDER_ANSWERED.store(true, Ordering::Release);
            drop(tx);
        };
        if let Err(e) = thread::Builder::new()
            .name("nyxov-border".into())
            .spawn(ask)
        {
            log::warn!("wgc: borderless access: {e}");
        }
        // `tx` drops with the answer.
        let _ = rx.recv_timeout(Duration::from_millis(500));
    });
}

/// A running capture of one monitor.
struct Session {
    d3d: D3d,
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    /// `HMONITOR` as an integer, as in `win_dxgi`.
    monitor: isize,
    size: SizeInt32,
    /// Kept alive so `Closed` fires if the monitor is disconnected or mode-switched.
    _item: GraphicsCaptureItem,
    /// Gets a message when a new frame is in the pool.
    arrived: crossbeam_channel::Receiver<()>,
    closed: Arc<AtomicBool>,
    /// `BORDER_ANSWERED` when this session set its border.
    border_answered: bool,
}

impl Session {
    fn open(monitor_index: Option<u32>, reuse: Option<&D3d>, fps: u32) -> Result<Self, OpenError> {
        let (_, adapter, _, monitor) = find_output(monitor_index)?;
        let d3d = device_for(&adapter, reuse)?;
        let dxgi: IDXGIDevice = d3d.device.cast().map_err(win("IDXGIDevice cast"))?;
        // SAFETY: a live DXGI device.
        let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|i| i.cast())
            .map_err(win("CreateDirect3D11DeviceFromDXGIDevice"))?;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(win("IGraphicsCaptureItemInterop"))?;
        // SAFETY: `monitor` comes from DXGI for a live output.
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(HMONITOR(monitor as *mut _)) }
                .map_err(win("CreateForMonitor"))?;
        let size = item.Size().map_err(win("GraphicsCaptureItem::Size"))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            BUFFERS,
            size,
        )
        .map_err(win("CreateFreeThreaded"))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(win("CreateCaptureSession"))?;
        if let Err(e) = session.SetIsCursorCaptureEnabled(true) {
            log::warn!("wgc: pointer capture: {e}");
        }
        let border_answered = BORDER_ANSWERED.load(Ordering::Acquire);
        hide_border(&session);
        // Updates at twice the frame rate: every slot gets a fresh image,
        // and the compositor skips the rest. Above 60 fps a game loses less
        // with fewer updates: CS2 at 120 fps ran 1.7 % faster with 85 % of a
        // period, and the clip got 0 to 3 % more repeated pictures.
        let percent = if fps > 60 { 85 } else { 50 };
        // 100 ns units.
        let interval = TimeSpan {
            Duration: 100_000 * percent / i64::from(fps),
        };
        if let Err(e) = session.SetMinUpdateInterval(interval) {
            log::info!("wgc: no update interval cap: {e}");
        }
        let closed = Arc::new(AtomicBool::new(false));
        let closed_flag = Arc::clone(&closed);
        let _ = item.Closed(&windows::Foundation::TypedEventHandler::new(move |_, _| {
            closed_flag.store(true, Ordering::Relaxed);
            Ok(())
        }));
        // Room for one: more than "there is something new" is not needed.
        let (tx, arrived) = crossbeam_channel::bounded(1);
        pool.FrameArrived(&windows::Foundation::TypedEventHandler::new(move |_, _| {
            let _ = tx.try_send(());
            Ok(())
        }))
        .map_err(win("FrameArrived"))?;
        session.StartCapture().map_err(win("StartCapture"))?;
        log::info!("wgc: capturing a {}x{} monitor", size.Width, size.Height);
        Ok(Self {
            d3d,
            device,
            pool,
            session,
            monitor,
            size,
            _item: item,
            arrived,
            closed,
            border_answered,
        })
    }
}

fn hide_border(session: &GraphicsCaptureSession) {
    if let Err(e) = session.SetIsBorderRequired(false) {
        log::info!("wgc: the capture border stays on: {e}");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The D3D11 texture of a frame.
fn frame_texture(f: &Direct3D11CaptureFrame) -> Result<ID3D11Texture2D, CaptureError> {
    let access: IDirect3DDxgiInterfaceAccess = f
        .Surface()
        .and_then(|s| s.cast())
        .map_err(win("Direct3D11CaptureFrame::Surface"))?;
    // SAFETY: the surface of a live frame.
    unsafe { access.GetInterface() }.map_err(win("IDirect3DDxgiInterfaceAccess"))
}

/// A surface that the consumer reads. It goes back to WGC on drop.
struct SentFrame {
    frame: Direct3D11CaptureFrame,
    /// Counts the sent surfaces (see [`MAX_SENT`]).
    _sent: Arc<()>,
}

impl Drop for SentFrame {
    fn drop(&mut self) {
        let _ = self.frame.Close();
    }
}

fn run_loop(
    mut s: Session,
    monitor_index: Option<u32>,
    fps: u32,
    sender: &Sender<CapturedFrame>,
    stop: &AtomicBool,
    gpu: &AtomicBool,
    diag: &Mutex<Diagnostics>,
) -> Result<(), CaptureError> {
    // As in `win_dxgi`: a copy of the consumer's pacer, so frames that the
    // consumer would drop cost no copy.
    let mut pacer = FramePacer::new(fps);
    let mut latest: Option<Direct3D11CaptureFrame> = None;
    let mut textures = TexturePool::default();
    let sent = Arc::new(());
    // Only the surfaces of the first frame pool go out without a copy. NVENC
    // keeps every texture that it got until the encoder closes, so new pools (a
    // game that switches the display mode back and forth) would add up.
    let mut direct = true;
    let mut staging: Option<(u32, u32, ID3D11Texture2D)> = None;
    let mut pool: Vec<Arc<Vec<u8>>> = Vec::new();
    let no_pointer = Cursor::default();
    let mut full_slot: Option<u64> = None;
    let mut next_monitor_check = Instant::now() + MONITOR_CHECK;
    let mut last_fg = foreground_monitor();

    while !stop.load(Ordering::Relaxed) {
        if s.closed.load(Ordering::Relaxed) {
            log::warn!("wgc: capture item closed (display disconnect or mode switch); reopening");
            latest = None;
            staging = None;
            let mut reopened = None;
            let mut attempt = 1;
            while attempt <= 5 {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(500));
                // The same device: the encoder and the replay buffer go on.
                match Session::open(monitor_index, Some(&s.d3d), fps) {
                    Ok(n) => {
                        reopened = Some(n);
                        break;
                    }
                    // No monitor (a DisplayPort monitor that sleeps goes
                    // away), or the lock screen: wait for it.
                    Err(OpenError::Transient(e)) => log::debug!("wgc: reopen: {e}"),
                    Err(OpenError::Fatal(e)) => {
                        log::warn!("wgc: reopen attempt {attempt}/5 failed: {e}");
                        attempt += 1;
                    }
                }
            }
            match reopened {
                Some(n) => {
                    s = n;
                    direct = false;
                    continue;
                }
                None => {
                    return Err(CaptureError::Windows(
                        "wgc: capture item closed and reopen failed".into(),
                    ));
                }
            }
        }

        if !s.border_answered && BORDER_ANSWERED.load(Ordering::Acquire) {
            s.border_answered = true;
            hide_border(&s.session);
        }

        // "active": follow the focused window to another monitor.
        if monitor_index.is_none() && Instant::now() >= next_monitor_check {
            next_monitor_check = Instant::now() + MONITOR_CHECK;
            let fg = foreground_monitor();
            if fg.is_some() && fg != last_fg {
                // `last_fg` moves only once the switch worked, so a failed one
                // is tried again at the next check.
                if fg == Some(s.monitor) {
                    last_fg = fg;
                } else {
                    match Session::open(None, Some(&s.d3d), fps) {
                        Ok(n) if n.monitor != s.monitor => {
                            last_fg = fg;
                            log::info!(
                                "wgc: the focused window moved to another monitor; capture follows"
                            );
                            latest = None;
                            s = n;
                            direct = false;
                            staging = None;
                            continue;
                        }
                        Ok(_) => last_fg = fg,
                        Err(e) => {
                            log::debug!("wgc: monitor switch: {}", CaptureError::from(e));
                        }
                    }
                }
            }
        }

        // Keep only the newest frame; the older ones go back to the pool.
        while let Ok(f) = s.pool.TryGetNextFrame() {
            if let Some(old) = latest.replace(f) {
                let _ = old.Close();
            }
        }

        let now = monotonic_ns();
        if latest.is_none() {
            let _ = s.arrived.recv_timeout(IDLE);
            continue;
        }
        if sender.is_full() {
            // The consumer is behind: keep the image for a later slot, and
            // count the slot once.
            if let Some(slot) = pacer.slot_for(now)
                && full_slot != Some(slot)
            {
                full_slot = Some(slot);
                if let Ok(mut d) = diag.lock() {
                    d.dropped += 1;
                    d.channel_full += 1;
                }
            }
            thread::sleep(POLL);
            continue;
        }
        if pacer.slot_for(now).is_none() {
            // The next slot takes a frame from its midpoint on.
            let at = pacer.last_slot().map_or(now, |l| {
                pacer.slot_ns(l + 1).saturating_sub(pacer.period_ns() / 2)
            });
            thread::sleep(Duration::from_nanos(
                at.saturating_sub(now).clamp(500_000, 20_000_000),
            ));
            continue;
        }

        // Sent frames are not resent: the consumer repeats the last frame
        // in slots without a new one.
        let Some(frame) = latest.take() else {
            continue;
        };
        let size = frame.ContentSize().map_err(win("ContentSize"))?;
        if size.Width <= 0 || size.Height <= 0 {
            // Display sleep, disconnect, or mode switch can emit a 0x0 frame;
            // passing it to Recreate fails with E_INVALIDARG and kills capture.
            let _ = frame.Close();
            continue;
        }
        if (size.Width, size.Height) != (s.size.Width, s.size.Height) {
            // The monitor changed its mode: new buffers, next frame.
            let _ = frame.Close();
            log::info!("wgc: monitor size now {}x{}", size.Width, size.Height);
            s.pool
                .Recreate(
                    &s.device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    BUFFERS,
                    size,
                )
                .map_err(win("Recreate"))?;
            s.size = size;
            direct = false;
            continue;
        }
        let tex = frame_texture(&frame)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a live texture.
        unsafe { tex.GetDesc(&mut desc) };
        let wh = (desc.Width, desc.Height);
        let d = &s.d3d;
        let on_gpu = gpu.load(Ordering::Relaxed);
        if on_gpu && direct && Arc::strong_count(&sent) <= MAX_SENT {
            let hold = BufferHold::new(Box::new(SentFrame {
                frame,
                _sent: Arc::clone(&sent),
            }));
            let data = FrameData::D3d11 { texture: tex, hold };
            if !deliver(Some(data), wh, (now, &mut pacer), sender, diag, &mut false) {
                return Ok(());
            }
            continue;
        }
        let data = if on_gpu {
            textures.take(&d.device, wh)?.map(|(texture, hold)| {
                // SAFETY: same size and format, both on `d.device`.
                unsafe { d.context.CopyResource(&texture, &tex) };
                FrameData::D3d11 { texture, hold }
            })
        } else {
            if staging.as_ref().is_none_or(|(w, h, _)| (*w, *h) != wh) {
                staging = Some((wh.0, wh.1, make_texture(&d.device, wh.0, wh.1, false)?));
            }
            let st = &staging.as_ref().expect("set above").2;
            // SAFETY: same size and format, both on `d.device`.
            unsafe { d.context.CopyResource(st, &tex) };
            Some(cpu_frame(&d.context, st, wh, &no_pointer, &mut pool)?)
        };
        drop(tex);
        let _ = frame.Close();
        // A frame that finds no room is lost; the next update replaces it.
        if !deliver(data, wh, (now, &mut pacer), sender, diag, &mut false) {
            return Ok(());
        }
    }
    Ok(())
}
