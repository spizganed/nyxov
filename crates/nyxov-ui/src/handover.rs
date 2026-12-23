//! One window per user on Linux: a second start hands its activation token
//! and its `--open` clip to the running app, which comes to the front.
//!
//! The first app holds the lock next to `ui.sock` and answers on it. It
//! answers from the UI thread, after the work: an app that hangs or quits
//! gives no answer, and the second start then opens its own window.

use std::error::Error;
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::Window;
use nyxov_core::ipc::{self, IpcListener, IpcStream};
use raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, XcbWindowHandle,
};
use serde::{Deserialize, Serialize};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

use crate::AppOptions;

/// How long a second start waits for the running app, like on Windows: it
/// may still be opening its window.
const TIMEOUT: Duration = Duration::from_secs(3);
/// Pause between two tries while the running app starts or quits.
const RETRY: Duration = Duration::from_millis(20);
/// How long the running app waits for the message of a caller.
const READ_TIMEOUT: Duration = Duration::from_secs(1);
/// libwayland drops the connection on a request over 4096 bytes. Real
/// tokens have about 50.
const MAX_TOKEN: usize = 1024;

/// What a second start gives to the running app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub token: Option<String>,
    pub open: Option<PathBuf>,
}

impl Message {
    pub fn new(opts: &AppOptions) -> Self {
        Self {
            token: std::env::var("XDG_ACTIVATION_TOKEN").ok(),
            // The running app has another working folder.
            open: opts
                .open
                .as_ref()
                .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())),
        }
    }

    /// Drop what must not reach libwayland or the player.
    fn checked(mut self) -> Self {
        self.token = self
            .token
            .filter(|t| !t.is_empty() && t.len() <= MAX_TOKEN && !t.contains(char::is_control));
        self.open = self.open.filter(|p| p.is_absolute() && p.is_file());
        self
    }
}

/// A second start that waits for the answer.
pub struct Call {
    pub message: Message,
    stream: IpcStream,
}

impl Call {
    /// The window is up: the caller can quit.
    pub fn done(mut self) {
        if let Err(e) = self.stream.write_all(&[1]) {
            log::warn!("handover: answer: {e}");
        }
    }
}

pub enum Start {
    /// No other app runs. Close or drop the receiver to let the next start
    /// open its own window.
    First(async_channel::Receiver<Call>),
    /// The running app came to the front.
    HandedOver,
    /// The running app does not answer: open a window without the guard.
    Alone,
}

pub fn socket_path() -> PathBuf {
    ipc::socket_path().with_file_name("ui.sock")
}

pub fn start(socket: &Path, message: &Message) -> Start {
    start_within(socket, message, TIMEOUT)
}

fn start_within(socket: &Path, message: &Message, timeout: Duration) -> Start {
    let deadline = Instant::now() + timeout;
    loop {
        // Try the lock each time: the running app may be about to quit.
        let result = match ipc::lock_instance(socket) {
            Ok(lock) => listen(socket, lock).map(Start::First),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    log::warn!("handover: the running app does not answer");
                    return Start::Alone;
                }
                match call(socket, message, left) {
                    Ok(()) => Ok(Start::HandedOver),
                    // The message cannot be sent, a retry does not help.
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(e),
                    Err(_) => {
                        std::thread::sleep(RETRY);
                        continue;
                    }
                }
            }
            Err(e) => Err(e),
        };
        return result.unwrap_or_else(|e| {
            log::warn!("handover: {}: {e}", socket.display());
            Start::Alone
        });
    }
}

fn call(socket: &Path, message: &Message, timeout: Duration) -> io::Result<()> {
    let mut stream = IpcStream::connect(socket)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    ipc::write_frame(&mut stream, message)?;
    stream.read_exact(&mut [0])
}

/// Take calls on a thread that sleeps in `accept`. It owns the lock, so the
/// first call after the receiver closed frees the lock for that caller.
fn listen(socket: &Path, lock: std::fs::File) -> io::Result<async_channel::Receiver<Call>> {
    // We hold the lock, so nobody serves a socket that is still there.
    match std::fs::remove_file(socket) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = IpcListener::bind(socket)?;
    let (tx, rx) = async_channel::unbounded();
    std::thread::Builder::new()
        .name("nyxov-handover".into())
        .spawn(move || {
            let _lock = lock;
            loop {
                let mut stream = match listener.accept() {
                    Ok(stream) => stream,
                    Err(e) => return log::warn!("handover: accept: {e}"),
                };
                let message = stream
                    .set_read_timeout(Some(READ_TIMEOUT))
                    .and_then(|()| ipc::read_frame::<_, Message>(&mut stream));
                let message = match message {
                    Ok(message) => message.checked(),
                    Err(e) => {
                        log::warn!("handover: bad call: {e}");
                        continue;
                    }
                };
                if tx.send_blocking(Call { message, stream }).is_err() {
                    return;
                }
            }
        })?;
    Ok(rx)
}

/// Bring `window` to the front with the focus. Wayland gives the focus only
/// for the `token` of a user action; without one the desktop marks the
/// window in the task bar.
pub fn activate(window: &Window, token: Option<&str>) {
    let handles = (
        HasDisplayHandle::display_handle(window).map(|h| h.as_raw()),
        HasWindowHandle::window_handle(window).map(|h| h.as_raw()),
    );
    let result = match (handles, token) {
        ((Ok(RawDisplayHandle::Wayland(d)), Ok(RawWindowHandle::Wayland(w))), Some(token)) => {
            // SAFETY: GPUI's live display and surface. `window` is borrowed,
            // so both outlive the call.
            unsafe { activate_wayland(d.display.as_ptr(), w.surface.as_ptr(), token) }
        }
        ((_, Ok(RawWindowHandle::Xcb(w))), _) => activate_x11(w),
        _ => Err("no activation token".into()),
    };
    match result {
        Ok(()) => log::info!("handover: window activated"),
        Err(e) => {
            log::info!("handover: {e}; asking the desktop for attention");
            window.activate_window();
        }
    }
}

struct Globals;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Globals {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Globals: XdgActivationV1);

/// `xdg_activation_v1.activate(token, surface)` on GPUI's own connection.
/// GPUI's `activate_window` asks for a new token instead, which has no user
/// action behind it and replaces ours in KWin. The guest backend has its own
/// event queue, as a Vulkan swapchain does: GPUI's events stay in GPUI's
/// queue, and the drop leaves the connection and the surface alone.
///
/// # Safety
/// `display` and `surface` must be a live `wl_display` and a `wl_surface` of
/// it. Call it on the UI thread.
unsafe fn activate_wayland(
    display: *mut c_void,
    surface: *mut c_void,
    token: &str,
) -> Result<(), Box<dyn Error>> {
    // SAFETY: the display outlives this function, see above.
    let conn = Connection::from_backend(unsafe { Backend::from_foreign_display(display.cast()) });
    let (globals, queue) = registry_queue_init::<Globals>(&conn)?;
    let result = (|| -> Result<(), Box<dyn Error>> {
        // SAFETY: the surface outlives this function, see above.
        let surface = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }?;
        let surface = WlSurface::from_id(&conn, surface)?;
        let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ())?;
        activation.activate(token.into(), &surface);
        activation.destroy();
        Ok(())
    })();
    // Also after an error: nothing may stay on the queue that ends here.
    globals.destroy();
    conn.flush()?;
    result
}

/// `_NET_ACTIVE_WINDOW` with the time of the X server. GPUI sends no time,
/// and KWin then takes the last use of the window and refuses the focus.
fn activate_x11(window: XcbWindowHandle) -> Result<(), Box<dyn Error>> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::*;
    use x11rb::wrapper::ConnectionExt as _;

    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    // An empty append to a property gives an event with the server time.
    let probe = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        probe,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?
    .check()?;
    conn.change_property8(
        PropMode::APPEND,
        probe,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        &[],
    )?
    .check()?;
    let time = loop {
        if let Event::PropertyNotify(e) = conn.wait_for_event()? {
            break e.time;
        }
    };
    let atom = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
        .reply()?
        .atom;
    conn.send_event(
        false,
        root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        ClientMessageEvent::new(32, window.window.get(), atom, [1, time, 0, 0, 0]),
    )?
    .check()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    const LONG: Duration = Duration::from_secs(30);
    const NONE: Message = Message {
        token: None,
        open: None,
    };

    fn first(socket: &Path) -> async_channel::Receiver<Call> {
        match start_within(socket, &NONE, LONG) {
            Start::First(calls) => calls,
            _ => panic!("not the first"),
        }
    }

    #[test]
    fn a_second_start_hands_over_its_token_and_clip() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, clip) = (dir.path().join("n/ui.sock"), dir.path().join("a.mp4"));
        std::fs::write(&clip, "").unwrap();
        let calls = first(&socket);
        let message = Message {
            token: Some("kwin-token".into()),
            open: Some(clip),
        };
        std::thread::scope(|s| {
            let second = s.spawn(|| start_within(&socket, &message, LONG));
            let call = calls.recv_blocking().unwrap();
            assert_eq!(call.message, message);
            call.done();
            assert!(matches!(second.join().unwrap(), Start::HandedOver));
        });
    }

    #[test]
    fn a_stale_socket_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("n/ui.sock");
        ipc::prepare_socket_dir(&socket).unwrap();
        drop(IpcListener::bind(&socket).unwrap());
        assert!(socket.exists());
        let calls = first(&socket);
        std::thread::scope(|s| {
            let second = s.spawn(|| start_within(&socket, &NONE, LONG));
            calls.recv_blocking().unwrap().done();
            assert!(matches!(second.join().unwrap(), Start::HandedOver));
        });
    }

    #[test]
    fn a_hung_first_app_does_not_block_the_second() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("n/ui.sock");
        // Takes the call, never answers.
        let _calls = first(&socket);
        let second = start_within(&socket, &NONE, Duration::from_millis(100));
        assert!(matches!(second, Start::Alone));
    }

    #[test]
    fn a_first_app_that_quits_makes_the_second_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("n/ui.sock");
        first(&socket).close();
        first(&socket);
    }

    #[test]
    fn two_starts_at_once_give_one_window() {
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("n/ui.sock");
            let gate = Barrier::new(2);
            let run = || {
                gate.wait();
                match start_within(&socket, &NONE, LONG) {
                    Start::First(calls) => {
                        calls.recv_blocking().unwrap().done();
                        1
                    }
                    Start::HandedOver => 0,
                    Start::Alone => panic!("no answer"),
                }
            };
            let firsts = std::thread::scope(|s| {
                let (a, b) = (s.spawn(run), s.spawn(run));
                a.join().unwrap() + b.join().unwrap()
            });
            assert_eq!(firsts, 1);
        }
    }

    #[test]
    fn a_bad_call_is_dropped_and_the_next_one_works() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("n/ui.sock");
        let calls = first(&socket);
        let mut bad = IpcStream::connect(&socket).unwrap();
        // The right version, a length over the limit.
        let header = (u32::from(ipc::PROTOCOL_VERSION) << 24) | 0x00ff_ffff;
        bad.write_all(&header.to_le_bytes()).unwrap();
        assert_eq!(bad.read(&mut [0]).unwrap(), 0, "closed without an answer");
        std::thread::scope(|s| {
            let second = s.spawn(|| start_within(&socket, &NONE, LONG));
            calls.recv_blocking().unwrap().done();
            assert!(matches!(second.join().unwrap(), Start::HandedOver));
        });
    }

    #[test]
    fn unsafe_tokens_and_paths_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        for token in ["", "a\0b", "a\nb", &"x".repeat(MAX_TOKEN + 1)] {
            let message = Message {
                token: Some(token.into()),
                open: None,
            };
            assert_eq!(message.checked(), NONE, "{token:?}");
        }
        for path in [Path::new("Cargo.toml"), dir.path(), &dir.path().join("no")] {
            let message = Message {
                token: None,
                open: Some(path.into()),
            };
            assert_eq!(message.checked(), NONE, "{path:?}");
        }
    }
}
