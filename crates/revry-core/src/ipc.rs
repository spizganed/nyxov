//! IPC between `revry-daemon` and its clients.
//!
//! Transport: Unix domain socket. Frame: `u32` little-endian header, then a
//! `postcard` payload. The header holds the payload length in the low 24
//! bits and [`PROTOCOL_VERSION`] in the high 8 bits.

use std::io::{self, Read, Write};
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Largest accepted payload, in bytes. Fits in the 24 length bits.
pub const MAX_FRAME_SIZE: u32 = 1024 * 1024;

/// The frame format version. `postcard` is not self-describing, so bump
/// this when `Request` or `Response` change. A peer with another version
/// gets a clear error, not a garbled message.
pub const PROTOCOL_VERSION: u8 = 2;

/// A command from a client to the daemon.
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
}

/// The daemon state that `Request::Status` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    /// Capture and encode run and fill the buffer.
    pub buffering: bool,
    /// The user paused the buffer.
    pub paused: bool,
    /// The user cancelled the portal dialog or stopped the screen share.
    /// No capture runs until the user resumes.
    pub halted: bool,
    /// Seconds of content in the live buffer. 0 when no pipeline runs.
    pub buffer_seconds: u32,
    /// Seconds in the kept buffer of the last pipeline. A clip uses it
    /// while the live buffer is empty. 0 when it is too old.
    pub retained_seconds: u32,
    /// Video frames dropped because the encoder was late, since start.
    pub drops: u64,
    /// A full sentence for the user: how to bind the save key by hand
    /// when no backend could bind it, or a warning that GNOME also uses
    /// the bound key. `None` while a backend still binds and when the
    /// key is bound with no clash.
    pub hotkey_hint: Option<String>,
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
        Request::Clip => Some(Duration::from_secs(120)),
        _ => Some(Duration::from_secs(10)),
    }
}

/// Write one frame.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> io::Result<()> {
    let payload = postcard::to_stdvec(msg).map_err(invalid_data)?;
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|len| *len <= MAX_FRAME_SIZE)
        .ok_or_else(|| invalid_data("frame too large"))?;
    let header = len | (u32::from(PROTOCOL_VERSION) << 24);
    writer.write_all(&header.to_le_bytes())?;
    writer.write_all(&payload)?;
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
        return Err(invalid_data(format!(
            "the Revry daemon and this app are different versions \
             (protocol {version}, expected {PROTOCOL_VERSION}); restart the daemon"
        )));
    }
    let len = header & 0x00ff_ffff;
    if len > MAX_FRAME_SIZE {
        return Err(invalid_data("frame too large"));
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload)?;
    postcard::from_bytes(&payload).map_err(invalid_data)
}

fn invalid_data<E: ToString>(err: E) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err.to_string())
}

/// Default socket path: `$XDG_RUNTIME_DIR/revry/daemon.sock`, else
/// `/tmp/revry-$UID/daemon.sock` (on Windows: `%LOCALAPPDATA%\revry\daemon.sock`).
pub fn socket_path() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("revry").join("daemon.sock")
    }
    #[cfg(not(windows))]
    {
        match std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => PathBuf::from(dir).join("revry").join("daemon.sock"),
            None => {
                // SAFETY: `getuid` has no preconditions and cannot fail.
                let uid = unsafe { libc::getuid() };
                PathBuf::from(format!("/tmp/revry-{uid}")).join("daemon.sock")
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
    fn round_trip() {
        let mut buf = Vec::new();
        for req in [
            Request::Clip,
            Request::Status,
            Request::Pause,
            Request::Resume,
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
            retained_seconds: 12,
            drops: 7,
            hotkey_hint: Some("Bind revry clip".into()),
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
            },
        });
        buf.clear();
        write_frame(&mut buf, &info).unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut Cursor::new(&buf)).unwrap(),
            info
        );
        let clip = Response::Clip(PathBuf::from("/tmp/Revry_x.mkv"));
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
        let sock = tmp.path().join("revry").join("daemon.sock");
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
        let link = tmp.path().join("revry");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = prepare_socket_dir(&link.join("daemon.sock")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_socket_dir_rejects_foreign_owner() {
        let err = check_dir_owner(9999, 1000, Path::new("/tmp/revry-1000")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(check_dir_owner(1000, 1000, Path::new("/tmp/revry-1000")).is_ok());
    }
}
