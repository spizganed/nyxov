//! What the helper gives up before it works: files, memory dumps, all rights
//! but one, and at last every system call that it does not need.

use std::io;
use std::os::fd::RawFd;

use nyxov_kms::drm;

/// `CAP_SYS_ADMIN`
const SYS_ADMIN: u32 = 1 << 21;
/// `_LINUX_CAPABILITY_VERSION_3`
const CAPABILITY_V3: u32 = 0x2008_0522;

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;

/// The system calls after [`forbid_system_calls`], next to `ioctl`.
const CALLS: &[libc::c_long] = &[
    libc::SYS_recvmsg,
    libc::SYS_sendmsg,
    libc::SYS_pread64,
    libc::SYS_fstat,
    libc::SYS_close,
    libc::SYS_capset,
    // Only without a vDSO clock.
    libc::SYS_clock_gettime,
    libc::SYS_exit_group,
    libc::SYS_rt_sigreturn,
    // Rust checks each fd before the close.
    #[cfg(debug_assertions)]
    libc::SYS_fcntl,
];

const IOCTLS: [libc::Ioctl; 4] = [
    drm::GETPLANE,
    drm::GETFB2,
    drm::PRIME_HANDLE_TO_FD,
    drm::GEM_CLOSE,
];

fn check(result: libc::c_long) -> io::Result<()> {
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// `true` when `fd` is one end of a `socketpair` that this user made: no
/// name, so no other program can connect to it.
pub fn is_private_socket(fd: RawFd) -> bool {
    let option = |name| {
        let mut value = 0i32;
        let mut len = 4;
        // SAFETY: room for the int.
        let r = unsafe {
            let value = std::ptr::from_mut(&mut value).cast();
            libc::getsockopt(fd, libc::SOL_SOCKET, name, value, &mut len)
        };
        (r == 0).then_some(value)
    };
    type Get = unsafe extern "C" fn(RawFd, *mut libc::sockaddr, *mut libc::socklen_t) -> i32;
    let unnamed = |get: Get| {
        let mut name = libc::sockaddr_un {
            sun_family: 0,
            sun_path: [0; 108],
        };
        let mut len = size_of_val(&name) as libc::socklen_t;
        // SAFETY: room for `len` bytes.
        let r = unsafe { get(fd, std::ptr::from_mut(&mut name).cast(), &mut len) };
        r == 0 && len as usize == size_of::<libc::sa_family_t>()
    };
    option(libc::SO_DOMAIN) == Some(libc::AF_UNIX)
        && option(libc::SO_TYPE) == Some(libc::SOCK_SEQPACKET)
        && unnamed(libc::getsockname)
        && unnamed(libc::getpeername)
}

/// Limits that need no right and hold until the end. The helper dies with
/// the thread that started it.
pub fn limit() -> io::Result<()> {
    let set = |what, value: u64| {
        let l = libc::rlimit {
            rlim_cur: value,
            rlim_max: value,
        };
        // SAFETY: a struct of this call.
        check(unsafe { libc::setrlimit(what, &l) }.into())
    };
    // SAFETY: closes fds that nothing in this process uses yet, and `prctl`
    // calls without pointers.
    unsafe {
        check(libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0))?;
        set(libc::RLIMIT_CORE, 0)?;
        set(libc::RLIMIT_FSIZE, 0)?;
        set(libc::RLIMIT_NOFILE, 32)?;
        check(libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0).into())?;
        check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0).into())?;
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).into())
    }
}

/// Keeps `CAP_SYS_ADMIN` as the only right, turned on or off. Fails when
/// the helper does not have it.
pub fn admin(on: bool) -> io::Result<()> {
    let header = [CAPABILITY_V3, 0];
    // Effective, permitted, inheritable: for the rights 0 to 31, then 32 up.
    let effective = if on { SYS_ADMIN } else { 0 };
    let rights = [effective, SYS_ADMIN, 0, 0, 0, 0];
    // SAFETY: the two structs of this call as plain `u32` values.
    check(unsafe { libc::syscall(libc::SYS_capset, header.as_ptr(), rights.as_ptr()) })
}

/// From here on every other system call kills the process.
pub fn forbid_system_calls() -> io::Result<()> {
    let program = filter();
    let program = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_ptr().cast_mut(),
    };
    let mode = libc::SECCOMP_SET_MODE_FILTER;
    // SAFETY: a valid program; the kernel copies it.
    check(unsafe { libc::syscall(libc::SYS_seccomp, mode, 0, &program) })
}

/// The program over `seccomp_data`: call number at 0, architecture at 4, the
/// low half of the second argument at 24.
fn filter() -> Vec<libc::sock_filter> {
    let load = |offset| libc::sock_filter {
        code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
        jt: 0,
        jf: 0,
        k: offset,
    };
    let end = |k| libc::sock_filter {
        code: (libc::BPF_RET | libc::BPF_K) as u16,
        jt: 0,
        jf: 0,
        k,
    };
    // Skips `jt` steps when the loaded value is `k`, else `jf`.
    let is = |k, jt, jf| libc::sock_filter {
        code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
        jt,
        jf,
        k,
    };
    let kill = end(libc::SECCOMP_RET_KILL_PROCESS);
    let allow = end(libc::SECCOMP_RET_ALLOW);
    let mut p = vec![load(4), is(ARCH, 1, 0), kill, load(0)];
    for &call in CALLS {
        p.extend([is(call as u32, 0, 1), allow]);
    }
    p.extend([is(libc::SYS_ioctl as u32, 1, 0), kill, load(24)]);
    // The kernel takes the request as 32 bits too.
    for request in IOCTLS {
        p.extend([is(request as u32, 0, 1), allow]);
    }
    p.push(kill);
    p
}

/// Runs `f` in a child process. Returns its exit code, or minus the
/// signal that killed it. `f` must do little: the other test threads do not
/// exist there.
#[cfg(test)]
pub fn in_child(f: impl FnOnce() -> i32) -> i32 {
    // SAFETY: the child runs only `f` and `_exit`.
    unsafe {
        let pid = libc::fork();
        assert!(pid >= 0);
        if pid == 0 {
            // No memory dump of a killed child.
            libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
            libc::_exit(f());
        }
        let mut status = 0;
        assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
        if libc::WIFSIGNALED(status) {
            -libc::WTERMSIG(status)
        } else {
            libc::WEXITSTATUS(status)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyxov_kms::wire;
    use std::os::fd::AsRawFd;

    /// `f` after the filter is on.
    fn filtered(f: impl FnOnce() -> i32) -> i32 {
        let program = filter();
        in_child(|| {
            let program = libc::sock_fprog {
                len: program.len() as u16,
                filter: program.as_ptr().cast_mut(),
            };
            // SAFETY: as in `forbid_system_calls`.
            let on = unsafe {
                libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
                    && libc::syscall(libc::SYS_seccomp, 1, 0, &program) == 0
            };
            if on { f() } else { 99 }
        })
    }

    #[test]
    fn a_forbidden_call_kills_the_helper() {
        let (a, _b) = wire::pair().unwrap();
        let fd = a.as_raw_fd();
        // SAFETY (all blocks): plain system calls on our own fds.
        assert_eq!(filtered(|| 7), 7);
        // No DRM device: an error, but no kill.
        for request in IOCTLS {
            assert_eq!(
                filtered(|| unsafe { libc::ioctl(fd, request, 0) }.min(0) + 8),
                7
            );
        }
        let killed = -libc::SIGSYS;
        for request in [drm::DROP_MASTER, drm::SET_CLIENT_CAP, libc::FIONREAD] {
            assert_eq!(filtered(|| unsafe { libc::ioctl(fd, request, 0) }), killed);
        }
        for call in [
            libc::SYS_openat,
            libc::SYS_socket,
            libc::SYS_connect,
            libc::SYS_execve,
            libc::SYS_write,
            libc::SYS_clone,
            libc::SYS_ptrace,
            libc::SYS_mmap,
        ] {
            let got = filtered(|| unsafe { libc::syscall(call, 0, 0, 0, 0, 0, 0) } as i32);
            assert_eq!(got, killed, "{call}");
        }
    }

    #[test]
    fn only_a_private_socket_pair_is_accepted() {
        let (a, b) = wire::pair().unwrap();
        assert!(is_private_socket(a.as_raw_fd()));
        assert!(is_private_socket(b.as_raw_fd()));
        let null = std::fs::File::open("/dev/null").unwrap();
        assert!(!is_private_socket(null.as_raw_fd()));
        let (stream, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(!is_private_socket(stream.as_raw_fd()), "a byte stream");
        // SAFETY: a new socket, a zeroed address with a name, own fds.
        unsafe {
            let kind = libc::SOCK_SEQPACKET;
            let named = libc::socket(libc::AF_UNIX, kind, 0);
            let family = libc::AF_UNIX as libc::sa_family_t;
            // The kernel picks a name.
            let r = libc::bind(named, std::ptr::from_ref(&family).cast(), 2);
            assert_eq!(r, 0);
            assert_eq!(libc::listen(named, 1), 0);
            let mut name: libc::sockaddr_un = std::mem::zeroed();
            let mut len = size_of_val(&name) as u32;
            let at = std::ptr::from_mut(&mut name).cast::<libc::sockaddr>();
            assert_eq!(libc::getsockname(named, at, &mut len), 0);
            let client = libc::socket(libc::AF_UNIX, kind, 0);
            assert_eq!(libc::connect(client, at, len), 0);
            assert!(!is_private_socket(client));
            assert!(!is_private_socket(named));
            libc::close(client);
            libc::close(named);
        }
    }

    #[test]
    fn without_the_right_the_helper_does_not_get_it() {
        // SAFETY: no preconditions.
        if unsafe { libc::getuid() } != 0 {
            assert_ne!(in_child(|| i32::from(admin(true).is_ok())), 1);
        }
    }
}
