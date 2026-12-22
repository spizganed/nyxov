//! The messages between the daemon and the helper: one fixed-size struct per
//! packet of a `SOCK_SEQPACKET` socket, with the plane fds as `SCM_RIGHTS`.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

/// Raise it with every change of the messages or of their meaning. The
/// helper is a copy that only root can replace, so it can be older or newer
/// than the daemon. The version stays the first field of both messages.
pub const VERSION: u32 = 1;

/// `Answer::status`: not the version of the helper.
pub const WRONG_VERSION: i32 = libc::EPROTO;
/// The helper has no right to read the screen: it is not set up.
pub const NO_RIGHT: i32 = libc::EPERM;
/// The terminal on the screen is not the one of the caller.
pub const OTHER_TERMINAL: i32 = libc::EACCES;
/// The plane shows nothing now.
pub const NO_PICTURE: i32 = libc::ENOENT;
/// Too many requests in this second.
pub const TOO_MANY: i32 = libc::EAGAIN;
/// A card or a plane that the helper does not give out.
pub const BAD_REQUEST: i32 = libc::EINVAL;

/// Asks for the picture that is now on `plane`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Request {
    pub version: u32,
    /// `/dev/dri/card<card>`.
    pub card: u32,
    pub plane: u32,
}

/// The picture. One fd per plane comes with it.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Answer {
    pub version: u32,
    /// 0, or an errno (then no fds), see [`WRONG_VERSION`] and the next.
    pub status: i32,
    pub fb: u32,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub pitches: [u32; 4],
    pub offsets: [u32; 4],
}

/// Plain integers without padding: every byte pattern is a valid value.
///
/// # Safety
/// The type must keep that promise.
pub unsafe trait Message: Copy + Default {}
// SAFETY: three `u32`.
unsafe impl Message for Request {}
// SAFETY: six 32-bit values, a `u64` at offset 24, eight `u32`.
unsafe impl Message for Answer {}

/// Most fds in one message.
const MAX_FDS: usize = 4;
/// The control buffer: room for a header and `MAX_FDS` fds, aligned.
type Control = [u64; 8];

/// Sends `msg` with `fds` (at most 4).
pub fn send<T: Message>(socket: BorrowedFd, msg: &T, fds: &[OwnedFd]) -> io::Result<()> {
    assert!(fds.len() <= MAX_FDS);
    let mut iov = libc::iovec {
        iov_base: std::ptr::from_ref(msg).cast_mut().cast(),
        iov_len: size_of::<T>(),
    };
    let mut control: Control = [0; 8];
    // SAFETY: an all-zero `msghdr` is valid. The pointers live during the
    // call, and `control` has room for the header and 4 fds.
    let sent = unsafe {
        let mut h: libc::msghdr = std::mem::zeroed();
        h.msg_iov = &mut iov;
        h.msg_iovlen = 1;
        if !fds.is_empty() {
            let len = size_of_val(fds) as u32;
            h.msg_control = control.as_mut_ptr().cast();
            h.msg_controllen = libc::CMSG_SPACE(len) as _;
            let c = libc::CMSG_FIRSTHDR(&h);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(len) as _;
            let data = libc::CMSG_DATA(c).cast::<i32>();
            for (i, fd) in fds.iter().enumerate() {
                data.add(i).write_unaligned(fd.as_raw_fd());
            }
        }
        libc::sendmsg(socket.as_raw_fd(), &h, libc::MSG_NOSIGNAL)
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Receives one message with its fds. `None`: the other end is closed.
/// `InvalidData`: a message of another size, so of another version.
pub fn recv<T: Message>(socket: BorrowedFd) -> io::Result<Option<(T, Vec<OwnedFd>)>> {
    let mut msg = T::default();
    let mut iov = libc::iovec {
        iov_base: std::ptr::from_mut(&mut msg).cast(),
        iov_len: size_of::<T>(),
    };
    let mut control: Control = [0; 8];
    let mut fds = Vec::new();
    // SAFETY: as in `send`; any bytes make a valid `T`. The kernel writes
    // whole control messages, and each fd in them is new and ours.
    let (n, flags) = unsafe {
        let mut h: libc::msghdr = std::mem::zeroed();
        h.msg_iov = &mut iov;
        h.msg_iovlen = 1;
        h.msg_control = control.as_mut_ptr().cast();
        h.msg_controllen = size_of::<Control>() as _;
        let n = loop {
            let n = libc::recvmsg(socket.as_raw_fd(), &mut h, libc::MSG_CMSG_CLOEXEC);
            if n >= 0 {
                break n as usize;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        let mut c = libc::CMSG_FIRSTHDR(&h);
        while !c.is_null() {
            if ((*c).cmsg_level, (*c).cmsg_type) == (libc::SOL_SOCKET, libc::SCM_RIGHTS) {
                let count = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / 4;
                let data = libc::CMSG_DATA(c).cast::<i32>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(data.add(i).read_unaligned()));
                }
            }
            c = libc::CMSG_NXTHDR(&h, c);
        }
        (n, h.msg_flags)
    };
    if n == 0 {
        return Ok(None);
    }
    if n != size_of::<T>() || flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some((msg, fds)))
}

/// A connected pair of `SOCK_SEQPACKET` sockets, both close-on-exec.
pub fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
    // SAFETY: room for the 2 fds that the kernel writes.
    if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: two new fds that nothing else owns.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn messages_have_no_padding() {
        assert_eq!(size_of::<Request>(), 12);
        assert_eq!(std::mem::offset_of!(Answer, modifier), 24);
        assert_eq!(size_of::<Answer>(), 64);
    }

    #[test]
    fn an_answer_brings_its_fds_and_a_closed_end_is_none() {
        let (a, b) = pair().unwrap();
        let answer = Answer {
            version: VERSION,
            fb: 42,
            modifier: 0x0300_0000_0060_6014,
            pitches: [7680, 1, 2, 3],
            ..Default::default()
        };
        let open = |p| OwnedFd::from(std::fs::File::open(p).unwrap());
        let fds = [
            open("/dev/null"),
            open("/dev/zero"),
            open("/dev/null"),
            open("/dev/zero"),
        ];
        send(a.as_fd(), &answer, &fds).unwrap();
        let (got, got_fds) = recv::<Answer>(b.as_fd()).unwrap().unwrap();
        assert_eq!(got, answer);
        let rdev = |fd: &OwnedFd| {
            use std::os::unix::fs::MetadataExt;
            std::fs::File::from(fd.try_clone().unwrap())
                .metadata()
                .unwrap()
                .rdev()
        };
        assert_eq!(
            got_fds.iter().map(rdev).collect::<Vec<_>>(),
            fds.iter().map(rdev).collect::<Vec<_>>()
        );
        // A message of another size is an error, not a wrong value.
        send(a.as_fd(), &Request::default(), &[]).unwrap();
        let e = recv::<Answer>(b.as_fd()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        drop(a);
        assert!(recv::<Answer>(b.as_fd()).unwrap().is_none());
    }
}
