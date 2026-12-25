//! IPC between `nyxov-daemon` and its clients.
//!
//! Transport: Unix domain socket. Frame: `u32` little-endian header, then a
//! `postcard` payload. The header holds the payload length in the low 24
//! bits and [`PROTOCOL_VERSION`] in the high 8 bits.

use std::io::{self, Read, Write};
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Largest accepted payload, in bytes. Fits in the 24 length bits.
pub const MAX_FRAME_SIZE: u32 = 1024 * 1024;

/// The frame format version. `postcard` is not self-describing, so bump
/// this when `Request` or `Response` change. A peer with another version
/// gets a clear error, not a garbled message.
pub const PROTOCOL_VERSION: u8 = 8;

/// A command from a client to the daemon. Add new variants at the end:
/// `stop_outdated` relies on `Shutdown` keeping its index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Clip,
    Status,
    Pause,
    Resume,
    Shutdown,
    /// Ask for the GPU, the profiles and the hotkey. The daemon answers
    /// `Response::Info`.
    Info,
    /// The daemon answers `Ok`, stops, and starts itself again with the
    /// same arguments. It reads `config.toml` again.
    Restart,
    /// Shrink a clip file to at most `target_mb` MB. The daemon answers
    /// when the job ends.
    Shrink {
        input: PathBuf,
        target_mb: u32,
        edit: ShrinkEdit,
    },
    /// Open the desktop GlobalShortcuts portal configuration UI (Wayland).
    ConfigureShortcuts,
    /// Pause a running buffer, resume a paused one. The daemon answers
    /// `Response::Status` with the new state.
    Toggle,
    /// Start, stop or toggle a full recording. The daemon answers
    /// `Response::Status` with the new state.
    Record(RecordAction),
    /// Play a save sound once (the Settings preview). The daemon answers
    /// `Ok` at once; the sound plays in the background.
    PreviewCue(crate::config::CueSound),
    /// `PreviewCue` at a volume in percent (0-100), for the unsaved slider.
    PreviewCueAt(crate::config::CueSound, u8),
    /// Apply the settings that need no restart (see
    /// `Config::restart_needed`): save folder, container, save sound,
    /// volume and notification, pause when locked. The daemon answers `Ok`.
    SetLive(crate::config::LiveSettings),
    /// `Clip` with only the last seconds of the buffer, at least 1. The
    /// clip starts at a keyframe, so it can be a little longer. More than
    /// the buffer holds saves all of it.
    ClipLast(u32),
    /// Mark this moment in the running full recording. The daemon answers
    /// `Ok`, or `Error` when no recording writes a file.
    Marker,
}

/// The editor state that a Shrink job applies before the size target.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShrinkEdit {
    /// Kept parts `[start, end)` in ns, sorted and apart. Empty: the whole
    /// clip.
    pub segments_ns: Vec<(i64, i64)>,
    /// `(audio stream index, gain in percent)`. 0 leaves the stream out;
    /// a stream not listed keeps 100.
    pub tracks: Vec<(u32, u16)>,
    /// Slower encode with more quality per bit: 2-pass software, or the
    /// multipass mode of the GPU encoder.
    pub high_efficiency: bool,
    /// Container and codecs of the output.
    #[serde(default)]
    pub format: ShrinkFormat,
    /// Video effects (censors, crop/zoom, speed).
    #[serde(default)]
    pub effects: crate::effects::VideoEffects,
}

/// Container and codecs of a Shrink output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShrinkFormat {
    /// H.264 + AAC-LC in MP4: plays in Discord, Safari and phones.
    #[default]
    Mp4,
    /// H.264 + Opus in Matroska.
    Mkv,
    /// AV1 + Opus in WebM.
    WebM,
}

impl ShrinkFormat {
    /// File extension of the output, without the dot.
    pub fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::WebM => "webm",
        }
    }
}

/// What `Request::Record` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordAction {
    Start,
    Stop,
    Toggle,
}

/// The daemon state that `Request::Status` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    /// Capture and encode run and fill the buffer.
    pub buffering: bool,
    /// The user paused the buffer, or `pause_when_locked` did.
    pub paused: bool,
    /// The user cancelled the portal dialog or stopped the screen share.
    /// No capture runs until the user resumes.
    pub halted: bool,
    /// Seconds of content in the live buffer. 0 when no pipeline runs.
    pub buffer_seconds: u32,
    /// The disk has no room for the rest of the replay length, or fails: the
    /// live buffer stays shorter.
    pub capped: bool,
    /// Seconds in the kept buffer of the last pipeline. A clip uses it
    /// while the live buffer is empty. 0 when it is too old.
    pub retained_seconds: u32,
    /// Video frames dropped because the encoder was late, since start.
    pub drops: u64,
    /// A full sentence for the user: that the desktop waits for a screen to
    /// share, how to bind the save key by hand
    /// when no backend could bind it, or a warning that GNOME also uses
    /// the bound key. `None` while a backend still binds and when the
    /// key is bound with no clash.
    pub hotkey_hint: Option<String>,
    /// A full recording runs (see `Request::Record`).
    pub recording: bool,
    /// Seconds since the recording started. 0 when none runs.
    pub recording_seconds: u32,
    /// The file the recording writes now (a new file starts after a
    /// pause or a capture restart), or after a stop the last file it
    /// wrote. `None` before the first keyframe of the first file.
    pub recording_path: Option<PathBuf>,
    pub direct_capture: DirectCapture,
}

/// The state of `direct_capture` (Linux).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectCapture {
    /// The setting is off.
    #[default]
    Off,
    /// No picture yet, or no capture runs.
    Waiting,
    /// The frames come straight from the screen.
    Active,
    /// The portal captures instead.
    Portal(PortalReason),
}

/// Why the portal captures instead of `direct_capture`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PortalReason {
    /// The helper is not there, or it lost its right.
    NotSetUp,
    /// The helper is set up, but this login is not in its group yet.
    NotInGroup,
    /// The helper is older or newer than the daemon.
    OtherVersion,
    Locked,
    /// D-Bus does not say if the screen is locked.
    LockUnknown,
    /// Another user or terminal is on the screen.
    OtherSession,
    Hdr,
    Rotated,
    /// KDE draws Night Light into the picture.
    NightLight,
    /// A part of the picture is on a plane of its own.
    Overlay,
    /// Several monitors are on, and `capture.monitor` names none.
    SeveralMonitors,
    /// The picture, the GPU or the desktop does not fit. The log says why.
    Unsupported,
}

impl PortalReason {
    /// For the log and `nyxov doctor`. The UI has its own translated text.
    pub fn text(self) -> &'static str {
        match self {
            Self::NotSetUp => "the helper is not set up (sudo nyxov setup-direct-capture)",
            Self::NotInGroup => "log out and in again to finish the setup",
            Self::OtherVersion => {
                "the helper has another version (run sudo nyxov setup-direct-capture again)"
            }
            Self::Locked => "the screen is locked",
            Self::LockUnknown => "the desktop does not say if the screen is locked",
            Self::OtherSession => "another session is on the screen",
            Self::Hdr => "the monitor is in HDR mode",
            Self::Rotated => "the monitor is rotated",
            Self::NightLight => "KDE Night Light colors the picture",
            Self::Overlay => "a part of the picture is on an overlay plane",
            Self::SeveralMonitors => {
                "several monitors are on (set capture.monitor to a name such as DP-1)"
            }
            Self::Unsupported => "this picture, GPU or desktop does not fit (see the log)",
        }
    }
}

impl StatusInfo {
    /// The hint carries the daemon warning that no GPU encoder opened and
    /// the capture encodes with libx264. Every translation keeps
    /// `(libx264)`; no hotkey hint names it.
    pub fn cpu_encode(&self) -> bool {
        self.hotkey_hint
            .as_deref()
            .is_some_and(|h| h.contains("(libx264)"))
    }
}

/// Which hotkey backend runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HotkeyBackend {
    /// No backend is bound.
    #[default]
    None,
    Portal,
    X11,
    Evdev,
    Windows,
}

/// The save-clip hotkey state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyInfo {
    pub backend: HotkeyBackend,
    /// The key that is bound now, as the backend describes it (the portal
    /// `trigger_description`, else the config key such as `Alt+F10`).
    /// `None` until a backend binds.
    pub trigger: Option<String>,
    /// See `StatusInfo::hotkey_hint`.
    pub hint: Option<String>,
    /// Another app holds the save key (Windows: `RegisterHotKey` says the
    /// key is taken).
    #[serde(default)]
    pub busy: bool,
    /// The keys of `toggle-buffer` and `toggle-recording` as the portal
    /// describes them. `None` when the portal did not bind that key or
    /// another backend runs; the config key then applies.
    pub buffer_trigger: Option<String>,
    pub recording_trigger: Option<String>,
    /// The same for `save-last`.
    pub save_last_trigger: Option<String>,
    /// The same for `marker`.
    pub marker_trigger: Option<String>,
}

/// What `Request::Info` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonInfo {
    /// The selected GPU as a PCI id `vendor:device` (lower-case hex).
    /// `None`: no GPU found, or `--synthetic`.
    pub gpu: Option<String>,
    pub vendor: Option<crate::profile::Vendor>,
    /// The profile the probe picks, with the probed B-frame limit. The
    /// config `profile` key and the `[encode]` overrides do not apply.
    pub recommended: Option<crate::profile::GpuProfile>,
    /// The profile the recorder uses now: config key and `[encode]`
    /// overrides applied, B-frames clamped.
    pub active: Option<crate::profile::GpuProfile>,
    /// Why no profile resolved, if so.
    pub profile_error: Option<String>,
    pub hotkey: HotkeyInfo,
}

/// The daemon answer to a `Request`.
// `Info` is rare and one value at a time, so a box would only add noise.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Ok,
    Status(StatusInfo),
    Info(DaemonInfo),
    /// The saved clip file.
    Clip(PathBuf),
    /// The shrunk file, next to the input.
    Shrunk(PathBuf),
    /// Intermediate progress for a long-running job (0..=1000 permille).
    Progress(u16),
    Error(String),
}

/// How long a client waits for the answer to `req`. `None`: no limit.
///
/// A Shrink job has no length limit: it ends with the job, and the daemon
/// ends the job when the client leaves. A clip save writes the whole
/// buffer to disk, which can take long on a slow disk. All other requests
/// answer at once (`Resume` does not wait for the portal dialog).
pub fn reply_timeout(req: &Request) -> Option<Duration> {
    match req {
        Request::Shrink { .. } => None,
        Request::Clip | Request::ClipLast(_) => Some(Duration::from_secs(120)),
        _ => Some(Duration::from_secs(10)),
    }
}

/// Write one frame.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> io::Result<()> {
    write_frame_as(writer, msg, PROTOCOL_VERSION)
}

fn write_frame_as<W: Write, T: Serialize>(writer: &mut W, msg: &T, version: u8) -> io::Result<()> {
    let payload = postcard::to_stdvec(msg).map_err(invalid_data)?;
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|len| *len <= MAX_FRAME_SIZE)
        .ok_or_else(|| invalid_data("frame too large"))?;
    let header = len | (u32::from(version) << 24);
    // One write: a peer that closes after reading the header (version
    // mismatch) must not fail a second write.
    let mut frame = header.to_le_bytes().to_vec();
    frame.extend_from_slice(&payload);
    writer.write_all(&frame)?;
    writer.flush()
}

/// Read one frame. A closed stream gives `UnexpectedEof`, a peer with
/// another [`PROTOCOL_VERSION`] `InvalidData`.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> io::Result<T> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let header = u32::from_le_bytes(header);
    let version = (header >> 24) as u8;
    if version != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            VersionMismatch(version),
        ));
    }
    let len = header & 0x00ff_ffff;
    if len > MAX_FRAME_SIZE {
        return Err(invalid_data("frame too large"));
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload)?;
    postcard::from_bytes(&payload).map_err(invalid_data)
}

/// The error of [`read_frame`] for a peer with another protocol version.
#[derive(Debug)]
pub struct VersionMismatch(pub u8);

impl std::fmt::Display for VersionMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the Nyxov daemon and this app are different versions \
             (protocol {}, expected {PROTOCOL_VERSION}); restart the daemon",
            self.0
        )
    }
}

impl std::error::Error for VersionMismatch {}

/// The peer's protocol version, when `err` is a [`VersionMismatch`].
pub fn peer_version(err: &io::Error) -> Option<u8> {
    err.get_ref()?
        .downcast_ref::<VersionMismatch>()
        .map(|m| m.0)
}

/// How long [`stop_outdated`] waits. A daemon that stops ends its recording
/// (1 s) and the capture (5 s), and waits for saves and Shrink jobs (30 s),
/// then for track merges (30 s). The rest is for slow disks.
pub const STOP_WAIT: Duration = Duration::from_secs(90);

/// Ask the daemon to stop and wait up to `wait` until it is gone. No daemon
/// is success. A stopping daemon answers no more while it ends its saves,
/// so only a closed socket means that it is gone.
pub fn stop_and_wait(socket: &Path, wait: Duration) -> io::Result<()> {
    let timeout = Some(Duration::from_secs(2));
    let ask = |req: &Request| -> io::Result<Option<Response>> {
        let Ok(mut stream) = IpcStream::connect(socket) else {
            return Ok(None);
        };
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        write_frame(&mut stream, req)?;
        read_frame(&mut stream).map(Some)
    };
    match ask(&Request::Shutdown) {
        Ok(None) => return Ok(()),
        Ok(Some(Response::Error(e))) => return Err(io::Error::other(e)),
        Err(e) if peer_version(&e).is_some() => return Err(e),
        // It may close the socket before it answers.
        Ok(Some(_)) | Err(_) => {}
    }
    let end = Instant::now() + wait;
    while Instant::now() < end {
        // The read ends when the daemon exits, or after the timeout.
        if matches!(ask(&Request::Status), Ok(None)) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "the daemon did not stop",
    ))
}

/// Stop a daemon that speaks another protocol version. `Request::Shutdown`
/// is variant 4 since protocol 1, so a frame with the peer's version byte
/// stops it. `Ok(true)` once its socket is gone, `Ok(false)` when the
/// daemon has our version or a newer one (left alone). Blocks up to
/// [`STOP_WAIT`].
pub fn stop_outdated(socket: &Path) -> io::Result<bool> {
    stop_outdated_within(socket, STOP_WAIT)
}

fn stop_outdated_within(socket: &Path, wait: Duration) -> io::Result<bool> {
    let timeout = Some(Duration::from_secs(2));
    let mut stream = IpcStream::connect(socket)?;
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    write_frame(&mut stream, &Request::Status)?;
    let version = match read_frame::<_, Response>(&mut stream) {
        Ok(_) => return Ok(false),
        Err(e) => peer_version(&e).ok_or(e)?,
    };
    // A newer daemon than this app is never stopped.
    if version > PROTOCOL_VERSION {
        return Ok(false);
    }
    // The old daemon may close after its error, so use a new connection.
    let mut stream = IpcStream::connect(socket)?;
    stream.set_write_timeout(timeout)?;
    write_frame_as(&mut stream, &Request::Shutdown, version)?;
    let end = Instant::now() + wait;
    while Instant::now() < end {
        let Ok(mut stream) = IpcStream::connect(socket) else {
            return Ok(true);
        };
        // A daemon that stops answers no more: this read ends when it exits,
        // or after the timeout.
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        if write_frame(&mut stream, &Request::Status).is_ok()
            && read_frame::<_, Response>(&mut stream).is_ok()
        {
            // Another starter was faster: a daemon of our version runs.
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "the old daemon did not stop",
    ))
}

fn invalid_data<E: ToString>(err: E) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err.to_string())
}

/// Default socket path: `$XDG_RUNTIME_DIR/nyxov/daemon.sock`, else
/// `/tmp/nyxov-$UID/daemon.sock` (on Windows: `%LOCALAPPDATA%\nyxov\daemon.sock`,
/// in the Store package `LocalState\nyxov.sock`).
pub fn socket_path() -> PathBuf {
    socket_path_named("nyxov")
}

/// The socket of the Store package: in its own folder, or for a long user or
/// package name in the user's folder. A socket path has at most 107 bytes.
#[cfg(any(windows, test))]
fn package_socket(folder: &Path, name: &str, home: Option<PathBuf>) -> PathBuf {
    let path = folder.join(name).with_extension("sock");
    match home {
        Some(home) if path.as_os_str().len() > 107 => home.join(format!(".{name}.sock")),
        _ => path,
    }
}

/// `socket_path` for the app folder `name` (`legacy` uses the old `revry`).
pub(crate) fn socket_path_named(name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(dir) = crate::store::folder() {
            let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
            return package_socket(&dir, name, home);
        }
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join(name).join("daemon.sock")
    }
    #[cfg(not(windows))]
    {
        match std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => {
                let mut dir = PathBuf::from(dir);
                // Each Flatpak instance has its own runtime folder. Only
                // `app/<id>` is shared between them.
                if let Some(id) = std::env::var_os("FLATPAK_ID") {
                    dir.push("app");
                    dir.push(id);
                }
                dir.join(name).join("daemon.sock")
            }
            None => {
                // SAFETY: `getuid` has no preconditions and cannot fail.
                let uid = unsafe { libc::getuid() };
                PathBuf::from(format!("/tmp/{name}-{uid}")).join("daemon.sock")
            }
        }
    }
}

/// Cross-platform local IPC listener (`AF_UNIX` on Unix and Windows 10+).
pub struct IpcListener {
    #[cfg(unix)]
    inner: std::os::unix::net::UnixListener,
    #[cfg(windows)]
    inner: uds_windows::UnixListener,
}

impl IpcListener {
    pub fn bind<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        #[cfg(unix)]
        let inner = std::os::unix::net::UnixListener::bind(path)?;
        #[cfg(windows)]
        let inner = uds_windows::UnixListener::bind(path)?;
        Ok(Self { inner })
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.inner.set_nonblocking(nonblocking)
    }

    /// Sleeps until a client waits, at most `time`.
    pub fn wait(&self, time: std::time::Duration) {
        let ms = i32::try_from(time.as_millis()).unwrap_or(i32::MAX);
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let mut fd = libc::pollfd {
                fd: self.inner.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid entry; the fd lives as long as `self`.
            unsafe { libc::poll(&mut fd, 1, ms) };
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            use windows::Win32::Networking::WinSock::{POLLIN, SOCKET, WSAPOLLFD, WSAPoll};
            let mut fd = WSAPOLLFD {
                fd: SOCKET(self.inner.as_raw_socket() as usize),
                events: POLLIN,
                revents: Default::default(),
            };
            // SAFETY: one valid entry; the socket lives as long as `self`.
            if unsafe { WSAPoll(&mut fd, 1, ms) } < 0 {
                // Not supported: do not spin.
                std::thread::sleep(time.min(std::time::Duration::from_millis(50)));
            }
        }
    }

    pub fn accept(&self) -> io::Result<IpcStream> {
        let (stream, _) = self.inner.accept()?;
        // Winsock `accept()` inherits non-blocking mode from the listener;
        // reset accepted streams to blocking to match POSIX semantics.
        #[cfg(windows)]
        stream.set_nonblocking(false)?;
        Ok(IpcStream { inner: stream })
    }
}

/// Cross-platform local IPC stream (`AF_UNIX` on Unix and Windows 10+).
pub struct IpcStream {
    #[cfg(unix)]
    inner: std::os::unix::net::UnixStream,
    #[cfg(windows)]
    inner: uds_windows::UnixStream,
}

impl IpcStream {
    pub fn connect<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        #[cfg(unix)]
        let inner = std::os::unix::net::UnixStream::connect(path)?;
        #[cfg(windows)]
        let inner = uds_windows::UnixStream::connect(path)?;
        let stream = Self { inner };
        #[cfg(target_os = "linux")]
        stream.check_peer_uid()?;
        Ok(stream)
    }

    /// Fail unless our own user runs the peer. The `/tmp` fallback socket
    /// path is guessable, so another user could listen there first.
    #[cfg(target_os = "linux")]
    fn check_peer_uid(&self) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: `ucred` is plain data; all zero is a valid value.
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid fd; `cred` and `len` describe a writable buffer.
        let rc = unsafe {
            libc::getsockopt(
                self.inner.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `getuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        if cred.uid != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("the socket belongs to uid {}, not {uid}", cred.uid),
            ));
        }
        Ok(())
    }

    pub fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(dur)
    }

    pub fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(dur)
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        self.inner.shutdown(how)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            inner: self.inner.try_clone()?,
        })
    }

    /// Non-blocking check for whether the peer has closed the connection.
    pub fn peer_closed(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let mut buf = [0u8; 1];
            // SAFETY: valid fd, 1-byte buffer, non-blocking peek.
            let n = unsafe {
                libc::recv(
                    self.inner.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    1,
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            if n == 0 {
                return true;
            }
            if n < 0 {
                let err = io::Error::last_os_error();
                return !matches!(err.raw_os_error(), Some(libc::EAGAIN | libc::EINTR));
            }
            false
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            use windows::Win32::Networking::WinSock::{
                FD_SET, MSG_PEEK, SOCKET, TIMEVAL, WSAEWOULDBLOCK, WSAGetLastError, recv, select,
            };

            let raw = self.inner.as_raw_socket() as usize;
            let mut readfds = FD_SET {
                fd_count: 1,
                fd_array: [SOCKET(0); 64],
            };
            readfds.fd_array[0] = SOCKET(raw);
            let timeout = TIMEVAL {
                tv_sec: 0,
                tv_usec: 0,
            };
            // SAFETY: valid socket in readfds with zero timeout.
            let ready = unsafe { select(0, Some(&mut readfds), None, None, Some(&timeout)) };
            if ready <= 0 {
                return false;
            }
            let mut buf = [0u8; 1];
            // SAFETY: valid socket, 1-byte buffer, peek only.
            let n = unsafe { recv(SOCKET(raw), &mut buf, MSG_PEEK) };
            if n == 0 {
                return true;
            }
            if n < 0 {
                let err = unsafe { WSAGetLastError() };
                return err != WSAEWOULDBLOCK;
            }
            false
        }
    }
}

impl Read for IpcStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for IpcStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Create the parent directory of `socket` with mode 0700 (Unix) or user-private
/// directory (Windows). Rejects symlinks, non-directories, and (on Unix)
/// directories owned by another user.
pub fn prepare_socket_dir(socket: &Path) -> io::Result<()> {
    let Some(dir) = socket.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(());
    };
    #[cfg(unix)]
    {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) => {
                if !meta.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{} is not a directory", dir.display()),
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)?;
            }
            Err(e) => return Err(e),
        }
        // Open without following symlinks so owner check and chmod hit one inode.
        let fd = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)?;
        let meta = fd.metadata()?;
        // SAFETY: `getuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        check_dir_owner(meta.uid(), uid, dir)?;
        fd.set_permissions(std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) => {
                if !meta.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("{} is not a directory", dir.display()),
                    ));
                }
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::create_dir_all(dir),
            Err(e) => Err(e),
        }
    }
}

/// Lock `<socket>.lock` next to the socket so only one process serves it.
/// Take it before the bind: a stale check, remove and bind are not atomic.
/// Keep the file open while the process serves; the lock ends when it
/// closes. `AddrInUse` when another process holds it.
pub fn lock_instance(socket: &Path) -> io::Result<std::fs::File> {
    prepare_socket_dir(socket)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(socket.with_extension("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("another instance already runs on {}", socket.display()),
        )),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(unix)]
fn check_dir_owner(owner_uid: u32, expected_uid: u32, dir: &Path) -> io::Result<()> {
    if owner_uid != expected_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not owned by uid {expected_uid}", dir.display()),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn a_long_package_folder_does_not_break_the_socket_path() {
        let home = |user: &str| PathBuf::from("/Users").join(user);
        let folder = |user: &str| {
            let package = "12345spizganed.Nyxov_0887f190ew8fm";
            home(user)
                .join("AppData/Local/Packages")
                .join(package)
                .join("LocalState")
        };
        let short = package_socket(&folder("ann"), "nyxov", Some(home("ann")));
        assert_eq!(short, folder("ann").join("nyxov.sock"));
        // Two bytes for each letter.
        let long = package_socket(
            &folder("александрович"),
            "nyxov",
            Some(home("александрович")),
        );
        assert_eq!(long, home("александрович").join(".nyxov.sock"));
        assert!(long.as_os_str().len() <= 107);
    }

    #[test]
    fn round_trip() {
        let mut buf = Vec::new();
        for req in [
            Request::Clip,
            Request::ClipLast(30),
            Request::Marker,
            Request::Status,
            Request::Pause,
            Request::Resume,
            Request::Toggle,
            Request::Record(RecordAction::Start),
            Request::Record(RecordAction::Stop),
            Request::Record(RecordAction::Toggle),
            Request::PreviewCue(crate::config::CueSound::SoftPop),
            Request::PreviewCue(crate::config::CueSound::Off),
            Request::PreviewCueAt(crate::config::CueSound::Click, 35),
            Request::SetLive(crate::config::Config::default().live()),
            Request::ConfigureShortcuts,
            Request::Shutdown,
            Request::Info,
            Request::Restart,
            Request::Shrink {
                input: PathBuf::from("/tmp/a.mkv"),
                target_mb: 10,
                edit: ShrinkEdit::default(),
            },
            Request::Shrink {
                input: PathBuf::from("/tmp/b.mkv"),
                target_mb: 25,
                edit: ShrinkEdit {
                    segments_ns: vec![(0, 1_500_000_000), (3_000_000_000, 9_000_000_000)],
                    tracks: vec![(1, 0), (2, 150)],
                    high_efficiency: true,
                    format: ShrinkFormat::WebM,
                    effects: crate::effects::VideoEffects {
                        censors: vec![crate::effects::CensorRegion {
                            x: 0.1,
                            y: 0.2,
                            w: 0.3,
                            h: 0.15,
                            start_ns: 0,
                            end_ns: 1_000_000_000,
                            style: crate::effects::CensorStyle::Tape {
                                rgb: crate::effects::DEFAULT_TAPE_RGB,
                            },
                        }],
                        crop: Some(crate::effects::CropRect {
                            x: 0.1,
                            y: 0.1,
                            w: 0.8,
                            h: 0.8,
                        }),
                        speed: 0.5,
                    },
                },
            },
        ] {
            buf.clear();
            write_frame(&mut buf, &req).unwrap();
            let got: Request = read_frame(&mut Cursor::new(&buf)).unwrap();
            assert_eq!(got, req);
        }
        let resp = Response::Status(StatusInfo {
            buffering: true,
            paused: false,
            halted: true,
            buffer_seconds: 30,
            capped: false,
            retained_seconds: 12,
            drops: 7,
            hotkey_hint: Some("Bind nyxov clip".into()),
            recording: true,
            recording_seconds: 754,
            recording_path: Some(PathBuf::from("/tmp/Nyxov_rec.mkv")),
            direct_capture: DirectCapture::Portal(PortalReason::Hdr),
        });
        buf.clear();
        write_frame(&mut buf, &resp).unwrap();
        let got: Response = read_frame(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(got, resp);
        let info = Response::Info(DaemonInfo {
            gpu: Some("10de:2684".into()),
            vendor: Some(crate::profile::Vendor::Nvidia),
            recommended: None,
            active: None,
            profile_error: Some("none".into()),
            hotkey: HotkeyInfo {
                backend: HotkeyBackend::Portal,
                trigger: Some("Alt+F10".into()),
                hint: None,
                busy: false,
                buffer_trigger: Some("Alt+F8".into()),
                recording_trigger: None,
                save_last_trigger: Some("Alt+F6".into()),
                marker_trigger: Some("Alt+F5".into()),
            },
        });
        buf.clear();
        write_frame(&mut buf, &info).unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut Cursor::new(&buf)).unwrap(),
            info
        );
        let clip = Response::Clip(PathBuf::from("/tmp/Nyxov_x.mkv"));
        buf.clear();
        write_frame(&mut buf, &clip).unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut Cursor::new(&buf)).unwrap(),
            clip
        );
        let err = Response::Error("boom".into());
        buf.clear();
        write_frame(&mut buf, &err).unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut Cursor::new(&buf)).unwrap(),
            err
        );
    }

    #[test]
    fn oversize_frame_rejected_on_read() {
        let header = (MAX_FRAME_SIZE + 1) | (u32::from(PROTOCOL_VERSION) << 24);
        let mut buf = header.to_le_bytes().to_vec();
        buf.extend_from_slice(&[0; 8]);
        let err = read_frame::<_, Request>(&mut Cursor::new(buf)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("too large"), "{err}");
    }

    #[test]
    fn other_protocol_version_is_a_clear_error() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Request::Status).unwrap();
        buf[3] = PROTOCOL_VERSION.wrapping_add(1);
        let err = read_frame::<_, Request>(&mut Cursor::new(&buf)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("restart the daemon"), "{err}");
        // A frame from before the version (high byte 0) too.
        buf[3] = 0;
        let err = read_frame::<_, Request>(&mut Cursor::new(&buf)).unwrap_err();
        assert!(err.to_string().contains("different versions"), "{err}");
    }

    /// A daemon or client from before `ClipLast` (protocol 5) and this one
    /// refuse each other by the version, never by a garbled payload.
    #[test]
    fn clip_last_and_a_protocol_5_peer_refuse_each_other() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Request::ClipLast(30)).unwrap();
        assert!(buf[3] > 5);
        buf.clear();
        write_frame_as(&mut buf, &Request::Clip, 5).unwrap();
        let err = read_frame::<_, Request>(&mut Cursor::new(&buf)).unwrap_err();
        assert_eq!(peer_version(&err), Some(5));
        // `ClipLast` without its length is an error, not a full clip.
        buf.clear();
        write_frame(&mut buf, &Request::ClipLast(30)).unwrap();
        buf.pop();
        buf[0] -= 1;
        let err = read_frame::<_, Request>(&mut Cursor::new(&buf)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn shutdown_is_variant_4_in_every_version() {
        let mut buf = Vec::new();
        write_frame_as(&mut buf, &Request::Shutdown, 1).unwrap();
        assert_eq!(buf, [1, 0, 0, 1, 4]);
    }

    #[test]
    fn stop_outdated_sends_shutdown_in_the_old_version() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        let listener = IpcListener::bind(&sock).unwrap();
        let old = std::thread::spawn(move || {
            // The old daemon reads the request, answers with its own version, then closes.
            let mut s = listener.accept().unwrap();
            let mut req_head = [0u8; 5];
            let _ = s.read_exact(&mut req_head);
            write_frame_as(&mut s, &Response::Error("bad".into()), 1).unwrap();
            drop(s);
            let mut s = listener.accept().unwrap();
            let mut got = [0u8; 5];
            s.read_exact(&mut got).unwrap();
            // Dropping the listener stops it.
            drop(listener);
            got
        });
        assert!(stop_outdated(&sock).unwrap());
        assert_eq!(old.join().unwrap(), [1, 0, 0, 1, 4]);
    }

    /// An old daemon that takes the shutdown and is then busy for `busy`
    /// before `end` gets its listener.
    fn slow_old_daemon(
        sock: &Path,
        busy: Duration,
        end: impl FnOnce(IpcListener) + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        let listener = IpcListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            let _ = s.read_exact(&mut [0u8; 5]);
            write_frame_as(&mut s, &Response::Error("bad".into()), 1).unwrap();
            drop(s);
            let mut s = listener.accept().unwrap();
            s.read_exact(&mut [0u8; 5]).unwrap();
            std::thread::sleep(busy);
            end(listener);
        })
    }

    #[test]
    fn stop_outdated_waits_for_a_busy_daemon_and_ends_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        let busy = Duration::from_millis(600);
        let old = slow_old_daemon(&sock, busy, drop);
        let start = Instant::now();
        assert!(stop_outdated(&sock).unwrap());
        assert!(start.elapsed() >= busy && start.elapsed() < Duration::from_secs(10));
        old.join().unwrap();

        // Longer than the wait: an error.
        let sock = dir.path().join("e.sock");
        let old = slow_old_daemon(&sock, Duration::from_secs(3), drop);
        let err = stop_outdated_within(&sock, Duration::from_millis(100)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        old.join().unwrap();
    }

    #[test]
    fn stop_and_wait_ends_only_when_a_busy_daemon_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        // No daemon.
        stop_and_wait(&sock, Duration::ZERO).unwrap();
        // It takes the shutdown, then answers nobody while it saves. With
        // and without an answer to the shutdown.
        for answer in [true, false] {
            let listener = IpcListener::bind(&sock).unwrap();
            let busy = Duration::from_millis(2500);
            let daemon = std::thread::spawn(move || {
                let mut s = listener.accept().unwrap();
                let req: Request = read_frame(&mut s).unwrap();
                assert!(matches!(req, Request::Shutdown));
                if answer {
                    write_frame(&mut s, &Response::Ok).unwrap();
                }
                drop(s);
                std::thread::sleep(busy);
            });
            let start = Instant::now();
            stop_and_wait(&sock, Duration::from_secs(20)).unwrap();
            assert!(start.elapsed() >= busy, "{:?}", start.elapsed());
            daemon.join().unwrap();
            std::fs::remove_file(&sock).unwrap();
        }
    }

    #[test]
    fn stop_outdated_ends_when_a_daemon_of_our_version_took_over() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        let old = slow_old_daemon(&sock, Duration::ZERO, |listener| {
            let mut s = listener.accept().unwrap();
            read_frame::<_, Request>(&mut s).unwrap();
            write_frame(&mut s, &Response::Ok).unwrap();
        });
        assert!(!stop_outdated(&sock).unwrap());
        old.join().unwrap();
    }

    #[test]
    fn stop_outdated_leaves_a_newer_daemon_alone() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        let listener = IpcListener::bind(&sock).unwrap();
        let newer = std::thread::spawn(move || {
            let mut s = listener.accept().unwrap();
            write_frame_as(&mut s, &Response::Ok, PROTOCOL_VERSION + 1).unwrap();
            // No second connection comes.
            listener.set_nonblocking(true).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            listener.accept().is_err()
        });
        assert!(!stop_outdated(&sock).unwrap());
        assert!(newer.join().unwrap());
    }

    #[test]
    fn mismatch_error_carries_the_peer_version() {
        let mut buf = Vec::new();
        write_frame_as(&mut buf, &Request::Status, 1).unwrap();
        let err = read_frame::<_, Request>(&mut Cursor::new(&buf)).unwrap_err();
        assert_eq!(peer_version(&err), Some(1));
    }

    #[test]
    fn oversize_frame_rejected_on_write() {
        let msg = Response::Error("x".repeat(MAX_FRAME_SIZE as usize + 1));
        let err = write_frame(&mut Vec::new(), &msg).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn truncated_frame_errors() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Response::Error("hello".into())).unwrap();
        buf.pop();
        let err = read_frame::<_, Response>(&mut Cursor::new(buf)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        let err = read_frame::<_, Response>(&mut Cursor::new(vec![1, 0])).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[cfg(unix)]
    #[test]
    fn socket_dir_is_private() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("nyxov").join("daemon.sock");
        prepare_socket_dir(&sock).unwrap();
        let mode = std::fs::metadata(sock.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_socket_dir_rejects_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = tmp.path().join("nyxov");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = prepare_socket_dir(&link.join("daemon.sock")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_socket_dir_rejects_foreign_owner() {
        let err = check_dir_owner(9999, 1000, Path::new("/tmp/nyxov-1000")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(check_dir_owner(1000, 1000, Path::new("/tmp/nyxov-1000")).is_ok());
    }
}
