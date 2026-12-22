//! Nyxov capture.
//!
//! Linux backends:
//! - Wayland: xdg-desktop-portal ScreenCast and a PipeWire stream. The
//!   stream offers DMA-BUF formats with the modifiers that the consumer can
//!   import ([`DmaBufFormats`]), and SHM (MemFd/MemPtr) formats. When an
//!   import fails, the consumer reports the modifier and the stream
//!   negotiates again without it. See [`diagnostics::select_path`].
//! - X11: MIT-SHM `ShmGetImage` of the root window.
//!
//! Windows backends:
//! - Windows Graphics Capture (`win_wgc::WgcCapture`), the default. It
//!   costs a game much less GPU time than DXGI. Windows draws the pointer.
//! - DXGI Desktop Duplication, where Windows has no WGC, when WGC fails to
//!   start, or with `NYXOV_CAPTURE=dxgi` (`win_dxgi::DxgiCapture`): enumerates outputs
//!   across all DXGI adapters (hybrid GPU and multi-monitor safe). Without
//!   an index it follows the monitor of the focused window; an index out of
//!   range falls back to the primary output. Draws the mouse pointer, and
//!   waits out the lock screen, UAC prompts and sleep without an error.
//!
//! Frames go to the consumer over a `crossbeam_channel` sender. Use a
//! bounded channel: when it is full, the backend drops the frame and does
//! not block.
//!
//! When a backend thread stops by itself (an error), it drops the sender,
//! so the consumer sees a disconnected channel. The owner then gets the
//! cause from [`CaptureSource::take_error`] and can call `start` again.

pub mod backend;
pub mod diagnostics;
#[cfg(any(target_os = "windows", test))]
mod dxgi_util;
pub mod formats;
pub mod frame;
#[cfg(target_os = "linux")]
pub mod kms;
pub mod pacer;
mod pool;
#[cfg(target_os = "linux")]
pub mod pw_params;
#[cfg(target_os = "linux")]
mod syncobj;
#[cfg(target_os = "linux")]
pub mod token;
#[cfg(target_os = "linux")]
pub mod wayland;
#[cfg(target_os = "windows")]
pub mod win_dxgi;
#[cfg(target_os = "windows")]
pub mod win_wgc;
#[cfg(target_os = "linux")]
pub mod x11;

pub use diagnostics::{BackendKind, Diagnostics};
pub use formats::DmaBufFormats;
#[cfg(target_os = "linux")]
pub use frame::AcquirePoint;
pub use frame::{BufferHold, CapturedFrame, FrameData};
pub use pacer::{FramePacer, PaceGate};

use std::fmt;
use std::sync::{Arc, Mutex};

/// The error of a backend thread that stopped by itself.
pub(crate) type ErrorSlot = Arc<Mutex<Option<CaptureError>>>;

/// Logs `e` and stores it for the owner. A later error does not replace
/// the first one.
pub(crate) fn report_error(slot: &ErrorSlot, e: CaptureError) {
    log::error!("capture stops: {e}");
    let mut g = slot.lock().unwrap_or_else(|p| p.into_inner());
    if g.is_none() {
        *g = Some(e);
    }
}

/// Takes the stored error.
pub(crate) fn take_error(slot: &ErrorSlot) -> Option<CaptureError> {
    slot.lock().unwrap_or_else(|p| p.into_inner()).take()
}

/// Capture errors.
#[derive(Debug)]
pub enum CaptureError {
    /// No usable backend in this session.
    NoBackend(&'static str),
    /// The ScreenCast portal failed or the user cancelled the dialog.
    Portal(String),
    /// The ScreenCast portal returned a response with no stream.
    NoStream,
    /// PipeWire failed.
    PipeWire(String),
    /// The X server failed.
    X11(String),
    /// KMS capture failed. The next start uses the portal.
    Kms(String),
    /// Windows DXGI/WGC capture failed.
    Windows(String),
    /// The user stopped the screen share (the portal session closed or
    /// the stream lost its producer).
    ShareEnded,
    /// The owner cancelled the start with [`Cancel`].
    Aborted,
    /// `start` was called twice.
    AlreadyRunning,
    Io(std::io::Error),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBackend(why) => write!(f, "no capture backend: {why}"),
            Self::Portal(e) => write!(f, "ScreenCast portal: {e}"),
            Self::NoStream => write!(f, "ScreenCast portal: portal returned no stream"),
            Self::PipeWire(e) => write!(f, "PipeWire: {e}"),
            Self::X11(e) => write!(f, "X11: {e}"),
            Self::Kms(e) => write!(f, "KMS: {e}"),
            Self::Windows(e) => write!(f, "Windows capture: {e}"),
            Self::ShareEnded => write!(f, "the screen share was stopped"),
            Self::Aborted => write!(f, "the capture start was cancelled"),
            Self::AlreadyRunning => write!(f, "capture is already running"),
            Self::Io(e) => write!(f, "I/O: {e}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// Cancels a capture start that waits for the portal. The owner keeps a
/// clone and calls [`Cancel::cancel`]. The start then closes the portal
/// session (and its dialog) and returns [`CaptureError::Aborted`].
#[cfg(target_os = "linux")]
#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelState>);

#[cfg(target_os = "linux")]
#[derive(Default)]
struct CancelState {
    set: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

#[cfg(target_os = "linux")]
impl Cancel {
    pub fn cancel(&self) {
        self.0.set.store(true, std::sync::atomic::Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.set.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Completes when [`Cancel::cancel`] is called.
    async fn cancelled(&self) {
        loop {
            // A `Notified` gets `notify_waiters` from its creation on, so
            // a cancel between the check and the await is not lost.
            let notified = self.0.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }

    /// Runs `fut` until it completes or the cancel comes. `None`: the
    /// cancel came first. When both are ready, `fut` wins, so a portal
    /// answer that arrived is not lost.
    pub(crate) async fn run<F: std::future::Future>(&self, fut: F) -> Option<F::Output> {
        use std::task::Poll;
        let mut fut = std::pin::pin!(fut);
        let mut cancelled = std::pin::pin!(self.cancelled());
        std::future::poll_fn(|cx| {
            if let Poll::Ready(v) = fut.as_mut().poll(cx) {
                return Poll::Ready(Some(v));
            }
            if cancelled.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            Poll::Pending
        })
        .await
    }
}

#[cfg(not(target_os = "linux"))]
#[derive(Clone, Default)]
pub struct Cancel(Arc<std::sync::atomic::AtomicBool>);

#[cfg(not(target_os = "linux"))]
impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Capture settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureConfig {
    /// Target frame rate. X11 grabs at this rate. The Wayland stream asks
    /// the compositor for this rate as the maximum (`maxFramerate`). The
    /// consumer drops the frames above it (see [`FramePacer`]).
    pub fps: u32,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self { fps: 60 }
    }
}

/// A capture backend.
#[cfg(target_os = "linux")]
pub enum CaptureSource {
    Wayland(wayland::WaylandCapture),
    X11(x11::X11Capture),
    Kms(kms::KmsCapture),
}

#[cfg(target_os = "linux")]
impl CaptureSource {
    /// Picks the backend: Wayland if `WAYLAND_DISPLAY` is set and the
    /// portal answers, else X11 if `DISPLAY` is set, else an error.
    /// `NYXOV_KMS` comes first while it works (see [`kms`]).
    pub fn detect(config: CaptureConfig) -> Result<Self, CaptureError> {
        if let Some(c) = kms::KmsCapture::from_env(config.fps) {
            return Ok(Self::Kms(c));
        }
        let wayland = backend::env_set("WAYLAND_DISPLAY");
        let portal = wayland && wayland::portal_available();
        let x11 = backend::env_set("DISPLAY");
        Ok(match backend::choose_backend(wayland, portal, x11)? {
            BackendKind::Wayland => Self::Wayland(wayland::WaylandCapture::new(config.fps)),
            BackendKind::X11 => Self::X11(x11::X11Capture::new(config.fps, None)),
            BackendKind::Kms | BackendKind::Dxgi | BackendKind::Wgc | BackendKind::None => {
                unreachable!("choose_backend returns only Wayland or X11")
            }
        })
    }

    pub fn kind(&self) -> BackendKind {
        match self {
            Self::Wayland(_) => BackendKind::Wayland,
            Self::X11(_) => BackendKind::X11,
            Self::Kms(_) => BackendKind::Kms,
        }
    }

    /// Starts the capture. Frames go to `sender` until `stop`, or until the
    /// backend stops with an error (see [`CaptureSource::take_error`]).
    /// `cancel` ends a Wayland start that waits for the portal dialog.
    pub fn start(
        &mut self,
        sender: crossbeam_channel::Sender<CapturedFrame>,
        cancel: &Cancel,
    ) -> Result<(), CaptureError> {
        match self {
            Self::Wayland(c) => c.start(sender, cancel),
            Self::X11(c) => c.start(sender),
            Self::Kms(c) => c.start(sender),
        }
    }

    /// Stops the capture and joins the backend thread.
    pub fn stop(&mut self) {
        match self {
            Self::Wayland(c) => c.stop(),
            Self::X11(c) => c.stop(),
            Self::Kms(c) => c.stop(),
        }
    }

    /// `true` while the backend thread runs.
    pub fn is_running(&self) -> bool {
        match self {
            Self::Wayland(c) => c.is_running(),
            Self::X11(c) => c.is_running(),
            Self::Kms(c) => c.is_running(),
        }
    }

    /// The error that stopped the backend thread, if it stopped by itself.
    pub fn take_error(&self) -> Option<CaptureError> {
        match self {
            Self::Wayland(c) => c.take_error(),
            Self::X11(c) => c.take_error(),
            Self::Kms(c) => c.take_error(),
        }
    }

    /// A snapshot of the diagnostics.
    pub fn diagnostics(&self) -> Diagnostics {
        match self {
            Self::Wayland(c) => c.diagnostics(),
            Self::X11(c) => c.diagnostics(),
            Self::Kms(c) => c.diagnostics(),
        }
    }

    /// The DRM device (`dev_t`) that produces the stream's DMA-BUFs, when
    /// reported by the compositor. Always `None` on X11.
    pub fn drm_device(&self) -> Option<u64> {
        match self {
            Self::Wayland(c) => c.drm_device(),
            Self::Kms(c) => c.drm_device(),
            Self::X11(_) => None,
        }
    }

    /// The gate that drops, in the capture thread, the frames that the
    /// consumer's pacer drops. The consumer commits its pacer to it. Only
    /// the Wayland stream has one.
    pub fn pace_gate(&self) -> Option<PaceGate> {
        match self {
            Self::Wayland(c) => Some(c.pace_gate()),
            Self::X11(_) | Self::Kms(_) => None,
        }
    }

    /// Sets the DMA-BUF formats and modifiers that the consumer can import.
    /// Call before `start`. Without it the Wayland stream is SHM only. X11
    /// ignores it.
    pub fn set_dmabuf_formats(&mut self, formats: DmaBufFormats) {
        if let Self::Wayland(c) = self {
            c.set_dmabuf_formats(formats);
        }
    }

    /// The consumer calls this when it cannot import a DMA-BUF frame with
    /// `modifier` (`None`: with any modifier). The Wayland stream removes
    /// the modifier and negotiates again; with no modifier left it is SHM
    /// only. X11 ignores it. KMS capture stops with an error.
    pub fn report_dmabuf_failure(&self, modifier: Option<u64>) {
        match self {
            Self::Wayland(c) => c.report_dmabuf_failure(modifier),
            Self::X11(_) => {}
            Self::Kms(c) => c.reject(),
        }
    }

    /// The consumer copied the frame with the time `pts_ns`. Only KMS
    /// capture uses it: nothing holds its buffers during the copy.
    pub fn copy_done(&self, pts_ns: u64) {
        if let Self::Kms(c) = self {
            c.copy_done(pts_ns);
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for CaptureSource {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "windows")]
pub enum CaptureSource {
    Wgc(win_wgc::WgcCapture),
    Dxgi(win_dxgi::DxgiCapture),
}

#[cfg(target_os = "windows")]
impl CaptureSource {
    pub fn detect(config: CaptureConfig) -> Result<Self, CaptureError> {
        Ok(Self::for_monitor(config.fps, None))
    }

    /// WGC, else DXGI (see the crate docs). `monitor`: an output index;
    /// `None` follows the focused window.
    pub fn for_monitor(fps: u32, monitor: Option<u32>) -> Self {
        if std::env::var("NYXOV_CAPTURE").is_ok_and(|v| v == "dxgi") || !win_wgc::supported() {
            Self::Dxgi(win_dxgi::DxgiCapture::new(fps, monitor))
        } else {
            Self::Wgc(win_wgc::WgcCapture::new(fps, monitor))
        }
    }

    pub fn kind(&self) -> BackendKind {
        match self {
            Self::Wgc(_) => BackendKind::Wgc,
            Self::Dxgi(_) => BackendKind::Dxgi,
        }
    }

    /// A WGC start that fails falls back to DXGI.
    pub fn start(
        &mut self,
        sender: crossbeam_channel::Sender<CapturedFrame>,
        _cancel: &Cancel,
    ) -> Result<(), CaptureError> {
        match self {
            Self::Wgc(c) => match c.start(sender.clone()) {
                Ok(()) => Ok(()),
                Err(e) => {
                    log::warn!("wgc: {e}; capturing with DXGI");
                    let mut d = c.to_dxgi();
                    let r = d.start(sender);
                    *self = Self::Dxgi(d);
                    r
                }
            },
            Self::Dxgi(c) => c.start(sender),
        }
    }

    pub fn stop(&mut self) {
        match self {
            Self::Wgc(c) => c.stop(),
            Self::Dxgi(c) => c.stop(),
        }
    }

    pub fn is_running(&self) -> bool {
        match self {
            Self::Wgc(c) => c.is_running(),
            Self::Dxgi(c) => c.is_running(),
        }
    }

    pub fn take_error(&self) -> Option<CaptureError> {
        match self {
            Self::Wgc(c) => c.take_error(),
            Self::Dxgi(c) => c.take_error(),
        }
    }

    pub fn diagnostics(&self) -> Diagnostics {
        match self {
            Self::Wgc(c) => c.diagnostics(),
            Self::Dxgi(c) => c.diagnostics(),
        }
    }

    /// Both backends keep an exact copy of the consumer's pacer.
    pub fn pace_gate(&self) -> Option<PaceGate> {
        None
    }

    pub fn drm_device(&self) -> Option<u64> {
        None
    }

    pub fn set_dmabuf_formats(&mut self, _formats: DmaBufFormats) {}

    /// Send D3D11 textures (see [`win_dxgi::DxgiCapture::set_gpu_frames`]).
    pub fn set_gpu_frames(&self, on: bool) {
        match self {
            Self::Wgc(c) => c.set_gpu_frames(on),
            Self::Dxgi(c) => c.set_gpu_frames(on),
        }
    }

    /// The consumer cannot take the GPU frames: back to CPU frames.
    pub fn report_dmabuf_failure(&self, _modifier: Option<u64>) {
        self.set_gpu_frames(false);
    }
}

#[cfg(target_os = "windows")]
impl Drop for CaptureSource {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn cancel_ends_a_waiting_future_and_a_ready_future_wins() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let cancel = Cancel::default();
        assert_eq!(rt.block_on(cancel.run(async { 1 })), Some(1));
        let c = cancel.clone();
        let waiter = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            rt.block_on(c.run(std::future::pending::<()>()))
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        cancel.cancel();
        assert_eq!(waiter.join().unwrap(), None);
        // After the cancel, a ready future still wins.
        assert_eq!(rt.block_on(cancel.run(async { 2 })), Some(2));
        assert_eq!(rt.block_on(cancel.run(std::future::pending::<()>())), None);
    }

    #[test]
    fn error_slot_keeps_first_error() {
        let slot = ErrorSlot::default();
        assert!(take_error(&slot).is_none());
        report_error(&slot, CaptureError::X11("first".into()));
        report_error(&slot, CaptureError::X11("second".into()));
        assert!(matches!(take_error(&slot), Some(CaptureError::X11(m)) if m == "first"));
        assert!(take_error(&slot).is_none());
    }
}
