//! `nyxov setup-direct-capture` and `nyxov remove-direct-capture`: put the
//! helper with its right into the system, and take it out. Both run as root.
//!
//! The right goes to a copy that only root can write, in folders that only
//! root can write. Else any program of the user could put its own code into
//! a file with that right.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use nyxov_kms::client::INSTALLED;

/// Only this group may start the helper.
const GROUP: &str = "nyxov";

pub fn setup() -> Result<(), String> {
    let user = std::env::var("SUDO_USER").ok().or_else(pkexec_user);
    let user = sudo_user(user, "setup-direct-capture")?;
    let target = Path::new(INSTALLED);
    let folder = target.parent().expect("a full path");
    let source = std::env::current_exe()
        .map(|exe| exe.with_file_name("nyxov-kms"))
        .map_err(|e| format!("cannot find this program: {e}"))?;
    if !source.is_file() {
        return Err(format!("{} is missing. Reinstall Nyxov", source.display()));
    }
    // The umask of sudo can be anything.
    // SAFETY: no preconditions.
    unsafe { libc::umask(0o022) };
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    if let Some(bad) = unsafe_folder(folder, 0).map_err(|e| format!("{INSTALLED}: {e}"))? {
        return Err(format!(
            "users other than root can change {}. Nothing was set up",
            bad.display()
        ));
    }
    if ignores_rights(folder) {
        return Err(format!(
            "{} is on a file system that ignores special rights (nosuid). Nothing was set up",
            folder.display()
        ));
    }
    let gid = match group(GROUP) {
        Some(gid) => gid,
        None => {
            command("groupadd", &["--system", GROUP])?;
            group(GROUP).ok_or_else(|| format!("no group {GROUP}"))?
        }
    };
    install(&source, target, |file| give_right(file, gid))
        .map_err(|e| format!("{INSTALLED}: {e}"))?;
    command("usermod", &["-aG", GROUP, &user])?;
    println!(
        "Direct capture is set up for {user}.\n\
         Any program that {user} starts can now read the screen without asking.\n\n\
         1. Log out and in again, or restart the PC.\n\
         2. Turn on Settings > Capture > Direct capture.\n\n\
         To undo this: sudo {} remove-direct-capture",
        program()
    );
    Ok(())
}

pub fn remove() -> Result<(), String> {
    require_root("remove-direct-capture")?;
    match std::fs::remove_file(INSTALLED) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(format!("cannot remove {INSTALLED}: {e}"));
        }
        _ => {}
    }
    if group(GROUP).is_some() {
        command("groupdel", &[GROUP])?;
    }
    println!(
        "Direct capture is removed: {INSTALLED} and the group {GROUP}.\n\
         A recording that runs now can use it until you restart Nyxov."
    );
    Ok(())
}

/// The path that the user started.
fn program() -> String {
    let path = std::env::var_os("APPIMAGE").map(PathBuf::from);
    path.or_else(|| std::env::current_exe().ok())
        .map_or("nyxov".into(), |p| p.display().to_string())
}

fn require_root(what: &str) -> Result<(), String> {
    // SAFETY: no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err(format!("this needs root. Run: sudo {} {what}", program()));
    }
    Ok(())
}

/// The user who ran `sudo`.
fn sudo_user(user: Option<String>, what: &str) -> Result<String, String> {
    require_root(what)?;
    normal_user(user).ok_or_else(|| "run this with sudo from your own account".into())
}

/// The user who gave the password to `pkexec`: the switch in Settings.
fn pkexec_user() -> Option<String> {
    let uid = std::env::var("PKEXEC_UID").ok()?.parse().ok()?;
    // SAFETY: no other thread runs, so the static result and its name stay
    // valid until they are copied.
    let name = unsafe {
        let user = libc::getpwuid(uid).as_ref()?;
        std::ffi::CStr::from_ptr(user.pw_name)
    };
    name.to_str().ok().map(str::to_owned)
}

/// `user` when it is a user name and not root. It becomes an argument of
/// `usermod`.
fn normal_user(user: Option<String>) -> Option<String> {
    user.filter(|u| !u.is_empty() && u != "root" && !u.starts_with('-'))
}

/// Runs a system program and shows its errors.
fn command(program: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .env_clear()
        .env(
            "PATH",
            "/usr/sbin:/usr/bin:/sbin:/bin:/run/current-system/sw/bin",
        )
        .status()
        .map_err(|e| format!("{program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} {} failed: {status}", args.join(" ")))
    }
}

fn group(name: &str) -> Option<u32> {
    let name = std::ffi::CString::new(name).ok()?;
    // SAFETY: a C string. No other thread runs, so the static result stays.
    unsafe { libc::getgrnam(name.as_ptr()).as_ref() }.map(|g| g.gr_gid)
}

/// The first of `folder` and the folders above it, also behind links, that
/// somebody else than `owner` can change.
fn unsafe_folder(folder: &Path, owner: u32) -> io::Result<Option<PathBuf>> {
    let real = folder.canonicalize()?;
    for path in folder.ancestors().chain(real.ancestors()) {
        let m = path.metadata()?;
        if !only_owner_writes(m.uid(), m.mode(), owner) {
            return Ok(Some(path.into()));
        }
    }
    Ok(None)
}

fn only_owner_writes(uid: u32, mode: u32, owner: u32) -> bool {
    uid == owner && mode & 0o022 == 0
}

fn ignores_rights(folder: &Path) -> bool {
    let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
        return true;
    };
    // SAFETY: a C string, and an all-zero `statvfs` is valid.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        libc::statvfs(path.as_ptr(), &mut s) != 0 || s.f_flag & libc::ST_NOSUID != 0
    }
}

/// Copies `source` to `target`. `rights` runs on the complete copy, before
/// it gets its name: a file with the name `target` is always complete.
fn install(
    source: &Path,
    target: &Path,
    rights: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    let new = target.with_extension("new");
    let _ = std::fs::remove_file(&new);
    let copy = || {
        let mut to = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        io::copy(&mut File::open(source)?, &mut to)?;
        rights(&to)?;
        to.sync_all()?;
        std::fs::rename(&new, target)
    };
    copy().inspect_err(|_| _ = std::fs::remove_file(&new))
}

/// `cap_sys_admin=p` as the kernel stores it (`vfs_cap_data`, version 2):
/// permitted, but off until the helper turns it on.
fn capability() -> [u8; 20] {
    const VERSION_2: u32 = 0x0200_0000;
    const SYS_ADMIN: u32 = 1 << 21;
    let mut data = [0; 20];
    data[..4].copy_from_slice(&VERSION_2.to_le_bytes());
    data[4..8].copy_from_slice(&SYS_ADMIN.to_le_bytes());
    data
}

/// Group, mode and capability, in this order: a new owner takes the
/// capability away.
fn give_right(file: &File, gid: u32) -> io::Result<()> {
    let (fd, data) = (file.as_raw_fd(), capability());
    // SAFETY: plain values, a C string and a buffer with its length.
    let ok = unsafe {
        libc::fchown(fd, 0, gid) == 0
            && libc::fchmod(fd, 0o750) == 0
            && libc::fsetxattr(
                fd,
                c"security.capability".as_ptr(),
                data.as_ptr().cast(),
                data.len(),
                0,
            ) == 0
    };
    if ok {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn only_folders_of_root_are_safe() {
        assert!(only_owner_writes(0, 0o40755, 0));
        assert!(!only_owner_writes(1000, 0o40755, 0), "of a user");
        // `root:staff 2775`, as Debian made `/usr/local`.
        assert!(!only_owner_writes(0, 0o42775, 0));
        assert!(!only_owner_writes(0, 0o41777, 0), "like /tmp");
        assert_eq!(unsafe_folder(Path::new("/usr"), 0).unwrap(), None);
    }

    #[test]
    fn a_link_to_an_unsafe_folder_is_unsafe() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: no preconditions.
        let me = unsafe { libc::getuid() };
        let (open, link) = (dir.path().join("open"), dir.path().join("link"));
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, PermissionsExt::from_mode(0o777)).unwrap();
        symlink(&open, &link).unwrap();
        let found = unsafe_folder(&link, me).unwrap().unwrap();
        assert_eq!(found, link);
        // The folder of a user is not safe for root, whatever its mode.
        std::fs::set_permissions(&open, PermissionsExt::from_mode(0o700)).unwrap();
        assert!(unsafe_folder(&open, me + 1).unwrap().is_some());
    }

    #[test]
    fn the_copy_gets_its_name_only_with_its_rights() {
        let dir = tempfile::tempdir().unwrap();
        let (source, target) = (dir.path().join("source"), dir.path().join("nyxov-kms"));
        std::fs::write(&source, "new").unwrap();
        std::fs::write(&target, "old").unwrap();
        let fail = |_: &File| Err(io::Error::other("no"));
        assert!(install(&source, &target, fail).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        // A file of a broken run is in the way.
        std::fs::write(target.with_extension("new"), "rest").unwrap();
        install(&source, &target, |f| {
            let m = f.metadata()?;
            assert_eq!((m.mode() & 0o777, m.len()), (0o600, 3));
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn the_capability_is_permitted_and_not_effective() {
        // What `setcap cap_sys_admin=p` writes.
        let mut want = [0; 20];
        (want[3], want[6]) = (0x02, 0x20);
        assert_eq!(capability(), want);
    }

    #[test]
    fn only_root_from_sudo_can_set_it_up() {
        // SAFETY: no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            assert!(setup().unwrap_err().contains("sudo"));
            assert!(remove().unwrap_err().contains("sudo"));
        }
        let user = |u: &str| normal_user(Some(u.into()));
        assert_eq!(user("ana").as_deref(), Some("ana"));
        for bad in ["", "root", "-G"] {
            assert_eq!(user(bad), None, "{bad:?}");
        }
        assert_eq!(normal_user(None), None);
    }
}
