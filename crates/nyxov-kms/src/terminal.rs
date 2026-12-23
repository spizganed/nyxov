//! Whose screen it is: the terminal (VT) in front and its owner.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// The terminal that was in front at the start. Its files stay open: the
/// helper cannot open others later.
pub struct Terminal {
    /// `/sys/class/tty/tty0/active`: the name of the terminal in front.
    active: File,
    name: Name,
    /// `/dev/<name>`. logind gives it to the user of the session.
    node: File,
    uid: u32,
}

type Name = [u8; 8];

impl Terminal {
    pub fn open(uid: u32) -> io::Result<Self> {
        let active = Path::new("/sys/class/tty/tty0/active");
        Self::open_at(active, Path::new("/dev"), uid)
    }

    fn open_at(active: &Path, dev: &Path, uid: u32) -> io::Result<Self> {
        let active = File::open(active)?;
        let name = read_name(&active)?;
        let path = tty(&name).ok_or(io::ErrorKind::InvalidData)?;
        let node = File::options()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(dev.join(path))?;
        Ok(Self {
            active,
            name,
            node,
            uid,
        })
    }

    /// `true` while the same terminal is in front and belongs to the user.
    pub fn is_ours(&self) -> bool {
        read_name(&self.active).is_ok_and(|n| n == self.name)
            && owner(&self.node).is_ok_and(|uid| uid == self.uid)
    }
}

/// `true` when the user `uid` owns the terminal in front.
pub fn in_front(uid: u32) -> bool {
    Terminal::open(uid).is_ok_and(|t| t.is_ours())
}

fn read_name(active: &File) -> io::Result<Name> {
    let mut name = Name::default();
    // SAFETY: room for the bytes. `pread` at 0 makes sysfs read the value
    // again.
    let n = unsafe { libc::pread(active.as_raw_fd(), name.as_mut_ptr().cast(), name.len(), 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(name)
}

/// `ttyN` from `ttyN\n`.
fn tty(name: &Name) -> Option<&str> {
    let name = std::str::from_utf8(name).ok()?.split_once('\n')?.0;
    let n: u8 = name.strip_prefix("tty")?.parse().ok()?;
    (1..=63).contains(&n).then_some(name)
}

/// The owner of an open file. The plain system call: `fstat` of glibc and
/// `metadata` of Rust use calls that also take a path.
fn owner(file: &File) -> io::Result<u32> {
    // SAFETY: an all-zero `stat` is valid, and on 64-bit systems the struct
    // of libc is the one of the kernel.
    unsafe {
        let mut s: libc::stat = std::mem::zeroed();
        if libc::syscall(libc::SYS_fstat, file.as_raw_fd(), &mut s) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(s.st_uid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_terminal_name_is_a_path() {
        let name = |s: &str| {
            let mut n = Name::default();
            n[..s.len()].copy_from_slice(s.as_bytes());
            tty(&n).map(str::to_string)
        };
        assert_eq!(name("tty1\n").as_deref(), Some("tty1"));
        assert_eq!(name("tty63\n").as_deref(), Some("tty63"));
        for bad in [
            "", "tty1", "tty0\n", "tty64\n", "ttyS0\n", "../x\n", "tty/a\n",
        ] {
            assert_eq!(name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn another_terminal_or_another_owner_is_not_ours() {
        let dir = std::env::temp_dir().join(format!("nyxov-kms-tty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let active = dir.join("active");
        std::fs::write(&active, "tty3\n").unwrap();
        assert!(Terminal::open_at(&active, &dir, 0).is_err(), "no such node");
        std::fs::write(dir.join("tty3"), "").unwrap();
        // SAFETY: no preconditions.
        let uid = unsafe { libc::getuid() };
        let other = Terminal::open_at(&active, &dir, uid + 1).unwrap();
        assert!(!other.is_ours());
        let t = Terminal::open_at(&active, &dir, uid).unwrap();
        assert!(t.is_ours());
        // The user goes to another terminal and comes back.
        std::fs::write(&active, "tty4\n").unwrap();
        assert!(!t.is_ours());
        std::fs::write(&active, "tty3\n").unwrap();
        assert!(t.is_ours());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
