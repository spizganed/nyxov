//! "Delete old clips": which clips move to the Trash. Off by default, Linux
//! only. The daemon deletes and Settings shows the list first, both from
//! [`plan`].
//!
//! Every doubt keeps the clip: a file that Nyxov did not save as a clip, a
//! star list, folder or Trash that does not answer, a file somebody has open.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::config::{folder_name, is_clip_name};

/// One run deletes at most this many clips, so a wrong limit cannot empty
/// the library at once.
pub const MAX_PER_RUN: usize = 50;

/// A newer clip always stays, whatever the limits say.
const MIN_AGE: Duration = Duration::from_secs(24 * 3600);

/// The limits. `None` and 0 are no limit; the default deletes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Limits {
    pub days: Option<u32>,
    /// The total size of the clips in GB (10^9 bytes).
    pub gb: Option<u32>,
}

/// What the daemon needs for a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cleanup {
    pub limits: Limits,
    /// The `ui.toml` that the UI writes the stars to.
    pub ui_toml: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clip {
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: SystemTime,
    /// The ctime: a copy, a restore from the Trash or a backup sets it to
    /// now and can keep an old `modified`.
    pub changed: SystemTime,
    pub starred: bool,
}

/// The clips to delete, oldest first, at most `cap`. A clip goes when it is
/// older than the age limit, or while all clips together are over the size
/// limit. A starred clip stays and does not count toward the size. A clip
/// modified or changed less than [`MIN_AGE`] ago or in the future stays but
/// counts.
pub fn to_delete(clips: &[Clip], limits: Limits, now: SystemTime, cap: usize) -> Vec<Clip> {
    let max_age = limits
        .days
        .filter(|d| *d > 0)
        .map(|d| Duration::from_secs(u64::from(d) * 24 * 3600));
    let max_bytes = limits
        .gb
        .filter(|gb| *gb > 0)
        .map(|gb| u64::from(gb) * 1_000_000_000);
    let mut clips: Vec<&Clip> = clips.iter().filter(|c| !c.starred).collect();
    clips.sort_by(|a, b| (a.modified, &a.path).cmp(&(b.modified, &b.path)));
    let mut total = clips.iter().fold(0u64, |n, c| n.saturating_add(c.bytes));
    let mut out = Vec::new();
    for clip in clips {
        if out.len() == cap {
            break;
        }
        let since = |t| now.duration_since(t).unwrap_or_default();
        let age = since(clip.modified);
        if age.min(since(clip.changed)) < MIN_AGE {
            continue;
        }
        if max_age.is_some_and(|max| age > max) || max_bytes.is_some_and(|max| total > max) {
            total = total.saturating_sub(clip.bytes);
            out.push(clip.clone());
        }
    }
    out
}

/// The file names in `starred` of `ui.toml`. All that hides the stars is an
/// error: no file, one that does not parse or has no list, and the `ui.toml.bak` that the UI leaves when it
/// starts over from a broken file.
pub fn read_stars(ui_toml: &Path) -> Result<BTreeSet<String>, String> {
    #[derive(Deserialize)]
    struct Ui {
        starred: BTreeSet<String>,
    }
    let bak = ui_toml.with_extension("toml.bak");
    if bak.symlink_metadata().is_ok() {
        return Err(format!(
            "{} was broken once and may have lost stars; check your stars, then remove {}",
            ui_toml.display(),
            bak.display()
        ));
    }
    let text = std::fs::read_to_string(ui_toml)
        .map_err(|e| format!("no star list in {}: {e}", ui_toml.display()))?;
    toml::from_str::<Ui>(&text)
        .map(|ui| ui.starred)
        .map_err(|e| format!("cannot read the stars in {}: {e}", ui_toml.display()))
}

#[cfg(unix)]
fn changed(meta: &std::fs::Metadata) -> std::io::Result<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let secs = u64::try_from(meta.ctime()).unwrap_or(0);
    Ok(SystemTime::UNIX_EPOCH + Duration::new(secs, meta.ctime_nsec() as u32))
}

#[cfg(not(unix))]
fn changed(meta: &std::fs::Metadata) -> std::io::Result<SystemTime> {
    meta.modified()
}

/// The files in `dir` with a clip name and, with `by_game`, those one folder
/// down. No symlink is followed below `dir`. Any read error fails the scan.
fn scan(dir: &Path, by_game: bool, stars: &BTreeSet<String>) -> std::io::Result<Vec<Clip>> {
    let mut clips = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if kind.is_dir() && by_game && !name.starts_with('.') {
            clips.extend(scan(&entry.path(), false, stars)?);
        } else if kind.is_file() && is_clip_name(name) {
            let meta = entry.metadata()?;
            clips.push(Clip {
                path: entry.path(),
                bytes: meta.len(),
                modified: meta.modified()?,
                changed: changed(&meta)?,
                starred: stars.contains(name),
            });
        }
    }
    Ok(clips)
}

/// What a cleanup of the clip folder `dir` deletes now ([`to_delete`]).
/// `saved_game` reads the file: the `game` tag ("" without one) of a clip
/// that the replay buffer saved, `None` for a recording, an edit or any
/// other file. It runs only when the names alone already give work.
pub fn plan(
    dir: &Path,
    by_game: bool,
    limits: Limits,
    stars: &BTreeSet<String>,
    now: SystemTime,
    cap: usize,
    saved_game: &mut dyn FnMut(&Clip) -> Option<String>,
) -> Result<Vec<Clip>, String> {
    let mut clips =
        scan(dir, by_game, stars).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    // Fewer clips never give more to delete, so nothing here is final.
    if to_delete(&clips, limits, now, cap).is_empty() {
        return Ok(Vec::new());
    }
    clips.retain(|c| {
        let folder = c.path.parent().filter(|p| *p != dir);
        saved_game(c).is_some_and(|game| {
            // A folder of the user is not the folder of the clip's game.
            folder.is_none_or(|f| f.file_name() == Some(folder_name(&game).as_ref()))
        })
    });
    let out = to_delete(&clips, limits, now, cap);
    if !out.is_empty() {
        trash_ready(dir)?;
    }
    Ok(out)
}

/// The `/proc/mounts` escapes, as `getmntent` reads them.
#[cfg(target_os = "linux")]
fn mount_points(mounts: &str) -> Vec<PathBuf> {
    let dirs = mounts.lines().filter_map(|l| l.split(' ').nth(1));
    dirs.map(|d| {
        d.replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\")
            .into()
    })
    .collect()
}

/// Mount and device of `path`, or of its nearest parent when it does not
/// exist yet, and whether this user can make files there. A rename works
/// only between two folders with the same mount and device (a btrfs
/// subvolume has its own device). `None` when the system does not tell.
#[cfg(target_os = "linux")]
fn place(path: &Path) -> Option<((u64, u32, u32), bool)> {
    // A folder that this user cannot look into tells nothing.
    let missing = |p: &Path| {
        let e = p.symlink_metadata().err();
        e.is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    };
    let path = path.ancestors().find(|p| !missing(p))?;
    let st = statx(path)?;
    let c_path = c_path(path)?;
    // SAFETY: `c_path` ends with NUL and lives across the call.
    let writable = unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) } == 0;
    (st.stx_mask & libc::STATX_MNT_ID != 0).then_some((
        (st.stx_mnt_id, st.stx_dev_major, st.stx_dev_minor),
        writable,
    ))
}

#[cfg(target_os = "linux")]
fn c_path(path: &Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

/// Follows a symlink.
#[cfg(target_os = "linux")]
fn statx(path: &Path) -> Option<libc::statx> {
    let path = c_path(path)?;
    // SAFETY: all-zero is a valid `statx`.
    let mut st: libc::statx = unsafe { std::mem::zeroed() };
    let mask = libc::STATX_BASIC_STATS | libc::STATX_MNT_ID;
    // SAFETY: `path` ends with NUL and `st` is writable.
    let r = unsafe { libc::statx(libc::AT_FDCWD, path.as_ptr(), 0, mask, &mut st) };
    (r == 0).then_some(st)
}

/// Fails unless `trash::delete` renames a file of `dir` into a Trash. The
/// crate copies a file to the home drive when a rename cannot work or the
/// Trash of the drive refuses it, and that must not happen here.
#[cfg(target_os = "linux")]
pub fn trash_ready(dir: &Path) -> Result<(), String> {
    if std::env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists() {
        return Err("a Flatpak app cannot reach the Trash of the desktop".into());
    }
    let var = |name| std::env::var_os(name).filter(|d| !d.is_empty());
    let data = var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|h| Path::new(&h).join(".local/share")))
        .ok_or("no home folder for the Trash")?;
    let mounts = std::fs::read_to_string("/proc/mounts")
        .map_err(|e| format!("cannot read /proc/mounts: {e}"))?;
    trash_ready_in(dir, &data.join("Trash"), &mount_points(&mounts))
}

/// The choice of the Trash folder is the one of the `trash` crate.
#[cfg(target_os = "linux")]
fn trash_ready_in(dir: &Path, home_trash: &Path, mounts: &[PathBuf]) -> Result<(), String> {
    let no = || format!("no Trash on the drive of {}", dir.display());
    let dir = dir.canonicalize().map_err(|_| no())?;
    // The nearest folder that exists with its symlinks resolved, then the rest.
    let home_trash = home_trash
        .ancestors()
        .find_map(|p| {
            Some(
                p.canonicalize()
                    .ok()?
                    .join(home_trash.strip_prefix(p).ok()?),
            )
        })
        .ok_or_else(no)?;
    let top = |p: &Path| {
        let over = mounts.iter().filter(|m| p.starts_with(m));
        over.max_by_key(|m| m.as_os_str().len()).cloned()
    };
    let drive = top(&dir).ok_or_else(no)?;
    let trash = if top(&home_trash).as_ref() == Some(&drive) {
        home_trash
    } else if drive.join(".Trash").symlink_metadata().is_ok() {
        // A shared Trash of the administrator has rules of its own.
        return Err(no());
    } else {
        // SAFETY: getuid has no preconditions.
        drive.join(format!(".Trash-{}", unsafe { libc::getuid() }))
    };
    let own = place(&dir).filter(|(_, writable)| *writable);
    let folders = [trash.join("files"), trash.join("info")];
    if own.is_some() && folders.iter().all(|f| place(f) == own) {
        Ok(())
    } else {
        Err(no())
    }
}

/// Windows can delete for good when a drive has no Recycle Bin, and that is
/// not tested yet.
#[cfg(not(target_os = "linux"))]
pub fn trash_ready(_dir: &Path) -> Result<(), String> {
    Err("automatic delete works only on Linux".into())
}

/// True when a program has `path` open. A write lease is granted only when
/// nobody has. An error means that the file system cannot tell, or that the
/// file is locked against a move.
#[cfg(target_os = "linux")]
pub fn in_use(path: &Path) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    /// Not in the `libc` crate for glibc.
    const F_SETSIG: libc::c_int = 10;
    let file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let locked = (libc::STATX_ATTR_IMMUTABLE | libc::STATX_ATTR_APPEND) as u64;
    if statx(path).is_none_or(|st| st.stx_attributes & locked != 0) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let fcntl = |cmd, arg: libc::c_int| {
        // SAFETY: the descriptor is open, and these commands take an int.
        match unsafe { libc::fcntl(file.as_raw_fd(), cmd, arg) } {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        }
    };
    // An open by another program during the lease sends a signal. The default
    // one, SIGIO, would end the process; SIGURG is ignored.
    fcntl(F_SETSIG, libc::SIGURG)?;
    match fcntl(libc::F_SETLEASE, libc::F_WRLCK) {
        Ok(()) => fcntl(libc::F_SETLEASE, libc::F_UNLCK).map(|()| false),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(true),
        Err(e) => Err(e),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn in_use(_path: &Path) -> std::io::Result<bool> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600;
    const GB: u64 = 1_000_000_000;

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(20_000 * DAY)
    }

    fn clip(name: &str, days: u64, bytes: u64) -> Clip {
        Clip {
            path: name.into(),
            bytes,
            modified: now() - Duration::from_secs(days * DAY),
            changed: now() - Duration::from_secs(days * DAY),
            starred: false,
        }
    }

    /// 0 is `None` here.
    fn limits(days: u32, gb: u32) -> Limits {
        Limits {
            days: (days > 0).then_some(days),
            gb: (gb > 0).then_some(gb),
        }
    }

    fn names(clips: &[Clip], limits: Limits) -> Vec<String> {
        names_at(clips, limits, now(), usize::MAX)
    }

    fn names_at(clips: &[Clip], limits: Limits, now: SystemTime, cap: usize) -> Vec<String> {
        let out = to_delete(clips, limits, now, cap);
        out.iter().map(|c| c.path.display().to_string()).collect()
    }

    #[test]
    fn age_only() {
        let clips = [clip("a", 5, GB), clip("b", 31, 1), clip("c", 40, 1)];
        assert_eq!(names(&clips, limits(30, 0)), ["c", "b"]);
        // Exactly the limit is not older than it.
        assert_eq!(names(&clips, limits(31, 0)), ["c"]);
        assert!(names(&clips, limits(40, 0)).is_empty());
    }

    #[test]
    fn size_only_deletes_the_oldest_until_it_fits() {
        let clips = [clip("a", 2, GB), clip("b", 3, GB), clip("c", 4, GB)];
        assert!(names(&clips, limits(0, 3)).is_empty());
        assert_eq!(names(&clips, limits(0, 2)), ["c"]);
        assert_eq!(names(&clips, limits(0, 1)), ["c", "b"]);
        let over = [clip("a", 2, GB), clip("b", 3, 1)];
        assert_eq!(names(&over, limits(0, 1)), ["b"]);
    }

    #[test]
    fn both_limits_work_together() {
        let clips = [clip("a", 2, 2 * GB), clip("b", 3, GB), clip("c", 40, GB)];
        // The age takes c, and the rest still is over 2 GB.
        assert_eq!(names(&clips, limits(30, 2)), ["c", "b"]);
        assert_eq!(names(&clips, limits(30, 3)), ["c"]);
        assert_eq!(names(&clips, limits(2, 100)), ["c", "b"]);
    }

    #[test]
    fn a_star_keeps_the_clip_and_its_size_does_not_count() {
        let mut star = clip("s", 400, 90 * GB);
        star.starred = true;
        let clips = [star, clip("a", 3, GB), clip("b", 2, GB)];
        assert!(names(&clips, limits(0, 2)).is_empty());
        assert_eq!(names(&clips, limits(0, 1)), ["a"]);
        assert_eq!(names(&clips, limits(1, 1)), ["a", "b"]);
    }

    #[test]
    fn the_last_24_hours_stay_but_count() {
        let mut edge = clip("edge", 1, GB);
        let new = clip("new", 0, 50 * GB);
        assert_eq!(names(&[new.clone(), edge.clone()], limits(0, 1)), ["edge"]);
        // Copied, restored or backed up a moment ago: only the ctime is new.
        let mut restored = clip("restored", 400, GB);
        restored.changed = now();
        let both = [restored.clone(), clip("b", 3, GB)];
        assert_eq!(names(&both, limits(1, 1)), ["b"]);
        restored.changed = now() + Duration::from_secs(9 * DAY);
        assert!(names(&[restored], limits(1, 1)).is_empty());
        edge.modified += Duration::from_secs(1);
        assert!(names(&[new, edge], limits(1, 1)).is_empty());
    }

    #[test]
    fn equal_times_go_in_name_order() {
        let clips = [clip("b", 9, GB), clip("c", 9, GB), clip("a", 9, GB)];
        assert_eq!(names(&clips, limits(0, 1)), ["a", "b"]);
    }

    #[test]
    fn a_wrong_clock_is_safe() {
        let clips = [clip("a", 40, GB), clip("b", 2, GB)];
        // The clock went back: every clip is from the future and stays.
        let past = SystemTime::UNIX_EPOCH;
        assert!(names_at(&clips, limits(1, 1), past, 50).is_empty());
        let mut future = clip("f", 0, 5 * GB);
        future.modified = now() + Duration::from_secs(900 * DAY);
        assert!(names(std::slice::from_ref(&future), limits(1, 1)).is_empty());
        // The clock jumped ahead: the cap holds.
        let far = now() + Duration::from_secs(9_000 * DAY);
        assert_eq!(names_at(&clips, limits(30, 0), far, 1), ["a"]);
    }

    #[test]
    fn zero_is_no_limit_and_huge_limits_do_not_overflow() {
        let clips = [clip("a", 4000, u64::MAX), clip("b", 3000, u64::MAX)];
        let zero = Limits {
            days: Some(0),
            gb: Some(0),
        };
        assert!(names(&clips, Limits::default()).is_empty());
        assert!(names(&clips, zero).is_empty());
        assert!(names(&clips, limits(u32::MAX, 0)).is_empty());
        assert_eq!(names(&clips, limits(0, u32::MAX)), ["a"]);
        assert!(names(&[], limits(1, 1)).is_empty());
    }

    #[test]
    fn the_cap_takes_the_oldest() {
        let clips: Vec<Clip> = (2..200).map(|d| clip(&format!("{d:03}"), d, GB)).collect();
        let out = names_at(&clips, limits(1, 1), now(), MAX_PER_RUN);
        assert_eq!(out.len(), MAX_PER_RUN);
        assert_eq!((out[0].as_str(), out[49].as_str()), ("199", "150"));
        assert!(names_at(&clips, limits(1, 1), now(), 0).is_empty());
    }

    #[test]
    fn stars_missing_or_unreadable_are_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let ui = tmp.path().join("ui.toml");
        assert!(read_stars(&ui).unwrap_err().starts_with("no star list"));
        std::fs::write(&ui, "theme = \"dark\"\nstarred = [\"a.mkv\"]\n").unwrap();
        assert_eq!(read_stars(&ui), Ok(["a.mkv".to_string()].into()));
        // Broken, cut short, empty, or no list of names.
        for bad in ["starred = [\"a.mkv\"", "starred = 5", "", "volume = 3"] {
            std::fs::write(&ui, bad).unwrap();
            assert!(read_stars(&ui).is_err(), "{bad:?}");
        }
        std::fs::write(&ui, "starred = []").unwrap();
        assert!(read_stars(&ui).is_ok());
        // The UI started over from a broken file: its stars are gone.
        std::fs::write(tmp.path().join("ui.toml.bak"), "x").unwrap();
        assert!(read_stars(&ui).is_err());
        assert!(read_stars(tmp.path()).is_err(), "a folder");
    }

    /// An old file in `dir`.
    #[cfg(target_os = "linux")]
    fn old_file(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, b"x").unwrap();
        let old = SystemTime::now() - Duration::from_secs(90 * DAY);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(old).unwrap();
        path
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn plan_takes_only_saved_clips_in_their_own_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("clips");
        let n = |s: u32| format!("Nyxov_2026-03-07_09-05-{s:02}.mp4");
        let clip = old_file(&dir, &n(1));
        let in_game = old_file(&dir.join("Cs2"), &n(2));
        old_file(&dir.join("Best of"), &n(3));
        old_file(&dir.join("Cs2/deep"), &n(4));
        old_file(&dir, &format!("Edit of {}", n(5)));
        old_file(&dir, "holiday.mp4");
        let recording = old_file(&dir, &n(6));
        old_file(&dir, &n(7));
        let stars = BTreeSet::from([n(7)]);
        // The files are new: their ctime cannot be set.
        let now = SystemTime::now() + Duration::from_secs(2 * DAY);
        let outside = tmp.path().join("outside");
        let target = old_file(&outside, &n(8));
        std::os::unix::fs::symlink(&target, dir.join(n(8))).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("Link")).unwrap();

        let run = |by_game: bool, limits: Limits| {
            let mut read = 0;
            let out = plan(&dir, by_game, limits, &stars, now, 50, &mut |c| {
                read += 1;
                (c.path != recording).then(|| "Cs2".to_string())
            });
            let mut paths: Vec<_> = out.unwrap().into_iter().map(|c| c.path).collect();
            paths.sort();
            (paths, read)
        };
        // Whether the temp folder has a Trash depends on the system.
        if trash_ready(&dir).is_ok() {
            let mut both = vec![clip.clone(), in_game];
            both.sort();
            assert_eq!(run(true, limits(30, 0)).0, both);
            assert_eq!(run(false, limits(30, 0)).0, [clip]);
        }
        assert_eq!(run(true, limits(900, 0)), (vec![], 0));
        assert_eq!(run(true, Limits::default()), (vec![], 0));

        let gone = tmp.path().join("unmounted");
        assert!(plan(&gone, true, limits(30, 0), &stars, now, 50, &mut |_| None).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_open_file_is_in_use() {
        let tmp = tempfile::tempdir().unwrap();
        let path = old_file(tmp.path(), "a.mp4");
        assert!(!in_use(&path).unwrap());
        let reader = std::fs::File::open(&path).unwrap();
        assert!(in_use(&path).unwrap());
        drop(reader);
        assert!(!in_use(&path).unwrap());
        assert!(in_use(&tmp.path().join("gone.mp4")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mounts_unescape() {
        let text = "/dev/a / ext4 rw 0 0\n/dev/b /mnt/My\\040SSD ext4 rw 0 0\n";
        assert_eq!(
            mount_points(text),
            [Path::new("/"), Path::new("/mnt/My SSD")]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_trash_must_take_a_rename() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let (drive, home) = (base.join("drive"), base.join("home"));
        let clips = drive.join("clips");
        let trash = home.join("Trash");
        std::fs::create_dir_all(&clips).unwrap();
        std::fs::create_dir(&home).unwrap();
        let one = [PathBuf::from("/")];
        let two = [PathBuf::from("/"), drive.clone()];
        let ready = |mounts: &[PathBuf]| trash_ready_in(&clips, &trash, mounts).is_ok();
        assert!(ready(&one), "the home Trash, not made yet");
        assert!(ready(&two), "the Trash of the drive, not made yet");
        assert!(!trash.exists() && !drive.join(format!(".Trash-{uid}")).exists());

        // A shared Trash on the drive.
        std::fs::create_dir(drive.join(".Trash")).unwrap();
        assert!(!ready(&two));
        std::fs::remove_dir(drive.join(".Trash")).unwrap();

        if uid != 0 {
            let mode = |p: &Path, m| {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
            };
            // The drive belongs to root, only the clip folder is ours.
            mode(&drive, 0o555);
            assert!(!ready(&two));
            assert!(ready(&one));
            mode(&drive, 0o755);
            mode(&clips, 0o555);
            assert!(!ready(&one), "a file cannot leave the folder");
            mode(&clips, 0o755);
            let own = drive.join(format!(".Trash-{uid}"));
            std::fs::create_dir(&own).unwrap();
            assert!(ready(&two));
            mode(&own, 0o000);
            assert!(!ready(&two));
            mode(&own, 0o755);
        }

        // The Trash, or its `files`, is a symlink to another mount.
        let shm = Path::new("/dev/shm");
        if place(shm).is_none() || place(shm).map(|p| p.0) == place(&base).map(|p| p.0) {
            return;
        }
        symlink(shm, &trash).unwrap();
        assert!(!ready(&one));
        std::fs::remove_file(&trash).unwrap();
        std::fs::create_dir(&trash).unwrap();
        assert!(ready(&one));
        symlink(shm, trash.join("files")).unwrap();
        assert!(!ready(&one));
        std::fs::remove_file(trash.join("files")).unwrap();
        symlink("/nowhere/at/all", trash.join("files")).unwrap();
        assert!(!ready(&one), "a dead symlink");
    }
}
