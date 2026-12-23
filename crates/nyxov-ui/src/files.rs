//! Clip file actions of the desktop: move to the Trash, restore, show in
//! the file manager. All of them block, so the caller runs them on the
//! background executor.

#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::os::fd::AsFd;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::library::Clip;
use crate::thumbs;

/// The user turned animations off or down in the system settings.
#[cfg(target_os = "linux")]
pub fn less_motion() -> bool {
    use zbus::zvariant::{OwnedValue, Value};
    let read = |space: &str, key: &str| -> Option<OwnedValue> {
        portal("org.freedesktop.portal.Settings", "ReadOne", &(space, key))
            .ok()?
            .body()
            .deserialize()
            .ok()
    };
    let off = |space, key, off: Value| read(space, key).is_some_and(|v| *v == off);
    off("org.freedesktop.appearance", "reduced-motion", Value::U32(1))
        // Before the shared setting GNOME had its own.
        || off("org.gnome.desktop.interface", "enable-animations", Value::Bool(false))
}

/// The user turned animations off or down in the system settings.
#[cfg(target_os = "windows")]
pub fn less_motion() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = windows::core::BOOL(1);
    // SAFETY: this action writes one BOOL to the pointer, and `on` is one.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_ok() && !on.as_bool()
}

/// Move the clip file to the Trash and delete its cached thumbnails (they
/// are made again when the clip comes back).
pub fn trash_clip(clip: &Clip, thumbs_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let r = nyxov_encode::retry_in_use(
        || trash::delete(&clip.path),
        // HRESULTs of a sharing violation or access denied, plain and
        // from the shell's copy engine (source side).
        |e| {
            matches!(e, trash::Error::Os { code, .. }
                if matches!(*code as u32, 0x8007_0020 | 0x8007_0005 | 0x8027_0027 | 0x8027_0021))
        },
    );
    #[cfg(target_os = "linux")]
    let r = if crate::update::in_flatpak() {
        trash_by_portal(&clip.path)
    } else {
        trash::delete(&clip.path).map_err(|e| e.to_string())
    };
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let r = trash::delete(&clip.path);
    r.map_err(|e| crate::i18n::tf("Cannot move the clip to the Trash: {0}.", &[&e]))?;
    let strip = thumbs::strip_paths(thumbs_dir, clip, crate::tokens::size::STRIP_COUNT);
    let one = [
        thumbs::cache_path(thumbs_dir, clip),
        thumbs::wave_path(thumbs_dir, clip),
    ];
    for cache in one.into_iter().chain(strip) {
        let _ = std::fs::remove_file(cache);
    }
    Ok(())
}

/// Call the desktop portal. One connection for the whole run: the portal
/// drops the requests of a caller that left.
#[cfg(target_os = "linux")]
pub(crate) fn portal<B>(interface: &str, method: &str, body: &B) -> zbus::Result<zbus::Message>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    static CONNECTION: std::sync::OnceLock<zbus::blocking::Connection> = std::sync::OnceLock::new();
    let connection = match CONNECTION.get() {
        Some(c) => c,
        None => {
            let new = zbus::blocking::Connection::session()?;
            CONNECTION.get_or_init(|| new)
        }
    };
    connection.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some(interface),
        method,
        body,
    )
}

/// A Flatpak app cannot reach the Trash of the desktop itself. The portal
/// takes only a file opened for writing.
#[cfg(target_os = "linux")]
fn trash_by_portal(path: &Path) -> Result<(), String> {
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let reply = portal(
        "org.freedesktop.portal.Trash",
        "TrashFile",
        &zbus::zvariant::Fd::from(file.as_fd()),
    )
    .map_err(|e| e.to_string())?;
    match reply.body().deserialize::<u32>() {
        Ok(1) => Ok(()),
        Ok(_) => Err("the Trash portal failed".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Rename `from` to `to` in one step. It fails when `to` exists, so a file
/// that appeared after the name check is never replaced.
#[cfg(target_os = "linux")]
pub fn rename_noreplace(from: &Path, to: &Path) -> Result<(), String> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string());
    let (src, dst) = (c(from)?, c(to)?);
    // SAFETY: both pointers are valid NUL-terminated strings that live
    // across the call.
    let r = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if r == 0 {
        return Ok(());
    }
    let mut e = std::io::Error::last_os_error();
    // NFS and many FUSE mounts have no RENAME_NOREPLACE: a hard link also
    // fails when `to` exists. No hard links either (exFAT): check, then
    // rename (a small race only there).
    if matches!(
        e.raw_os_error(),
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
    ) {
        e = match std::fs::hard_link(from, to) {
            Ok(()) => return std::fs::remove_file(from).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => e,
            Err(_) if to.exists() => std::io::Error::from_raw_os_error(libc::EEXIST),
            Err(_) => match std::fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e) => e,
            },
        };
    }
    if e.kind() == std::io::ErrorKind::AlreadyExists {
        Err(crate::i18n::t("A file with that name exists. Pick another name.").into())
    } else {
        Err(crate::i18n::tf("Cannot rename the file: {0}.", &[&e]))
    }
}

/// Rename `from` to `to` in one step. Without `MOVEFILE_REPLACE_EXISTING`
/// the call fails when `to` exists.
#[cfg(target_os = "windows")]
pub fn rename_noreplace(from: &Path, to: &Path) -> Result<(), String> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::HSTRING;
    let (from, to) = (HSTRING::from(from), HSTRING::from(to));
    let r = nyxov_encode::retry_in_use(
        || {
            // SAFETY: both HSTRINGs are valid NUL-terminated wide strings
            // that live across the call.
            unsafe { MoveFileExW(&from, &to, MOVE_FILE_FLAGS(0)) }
                // The HRESULT wraps the Win32 code in its low 16 bits.
                .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
        },
        // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION
        |e| matches!(e.raw_os_error(), Some(5 | 32)),
    );
    match r {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(crate::i18n::t("A file with that name exists. Pick another name.").into())
        }
        Err(e) => Err(crate::i18n::tf("Cannot rename the file: {0}.", &[&e])),
    }
}

/// Rename `from` to `to`, failing if `to` already exists.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn rename_noreplace(from: &Path, to: &Path) -> Result<(), String> {
    if to.exists() {
        return Err(crate::i18n::t("A file with that name exists. Pick another name.").into());
    }
    std::fs::rename(from, to).map_err(|e| crate::i18n::tf("Cannot rename the file: {0}.", &[&e]))
}

/// Why a clip did not come back from the Trash.
#[derive(Debug)]
pub enum RestoreError {
    /// It is not in the Trash any more: no other try can work.
    Gone,
    Failed(String),
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Gone => crate::i18n::t("The clip is no longer in the Trash."),
            Self::Failed(e) => e,
        })
    }
}

/// Put the newest Trash entry of `original` back where it was. The Trash
/// keeps the real folder: no symlink, no short (8.3) name, the case on disk.
pub fn restore_clip(original: &Path) -> Result<(), RestoreError> {
    let folder = |p: &Path| p.parent().and_then(|d| d.canonicalize().ok());
    let real = folder(original);
    let mut items: Vec<_> = trash::os_limited::list()
        .map_err(|e| RestoreError::Failed(crate::i18n::tf("Cannot read the Trash: {0}.", &[&e])))?
        .into_iter()
        .filter(|item| {
            let path = item.original_path();
            path == original
                || path.file_name() == original.file_name()
                    && real.is_some()
                    && folder(&path) == real
        })
        .collect();
    items.sort_by_key(|item| item.time_deleted);
    let newest = items.pop().ok_or(RestoreError::Gone)?;
    trash::os_limited::restore_all([newest])
        .map_err(|e| RestoreError::Failed(crate::i18n::tf("Cannot restore the clip: {0}.", &[&e])))
}

/// Spawn `cmd` and wait for it on a detached thread, so it never lingers as a
/// zombie.
fn spawn_reaped(cmd: &mut std::process::Command) -> std::io::Result<()> {
    let mut child = cmd.spawn()?;
    let _ = std::thread::Builder::new()
        .name("nyxov-ui-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Show the file in the file manager with the file selected. A file
/// manager without the D-Bus interface opens the folder.
#[cfg(target_os = "linux")]
pub fn show_in_file_manager(path: &Path) -> Result<(), String> {
    // A Flatpak may not talk to the file manager itself.
    let shown = if crate::update::in_flatpak() {
        show_by_portal(path)
    } else {
        show_items(path)
    };
    if shown.is_ok() {
        return Ok(());
    }
    let dir = path.parent().unwrap_or(path);
    spawn_reaped(std::process::Command::new("xdg-open").arg(dir))
        .map_err(|e| crate::i18n::tf("Cannot open the folder: {0}.", &[&e]))
}

/// Reveal the file in Windows Explorer, or open its parent folder.
#[cfg(target_os = "windows")]
pub fn show_in_file_manager(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // Explorer splits at a comma, so only the path is in quotes. A Windows
    // path has no quote in it.
    let mut select = std::ffi::OsString::from("/select,\"");
    select.push(path.as_os_str());
    select.push("\"");
    if spawn_reaped(std::process::Command::new("explorer.exe").raw_arg(select)).is_ok() {
        return Ok(());
    }
    let dir = path.parent().unwrap_or(path);
    spawn_reaped(std::process::Command::new("explorer.exe").arg(dir))
        .map_err(|e| crate::i18n::tf("Cannot open the folder: {0}.", &[&e]))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn show_in_file_manager(path: &Path) -> Result<(), String> {
    let dir = path.parent().unwrap_or(path);
    spawn_reaped(std::process::Command::new("open").arg(dir))
        .map_err(|e| crate::i18n::tf("Cannot open the folder: {0}.", &[&e]))
}

/// `path` without the `\\?\` of `canonicalize` (Windows). A network share is
/// `\\?\UNC\server\share` there.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn without_verbatim(path: &str) -> Option<PathBuf> {
    if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\\{share}").into());
    }
    path.strip_prefix(r"\\?\").map(PathBuf::from)
}

/// Open `dir` in the system file manager, creating it first if missing.
pub fn open_folder(dir: &Path) -> Result<(), String> {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(dir);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("explorer.exe");
        c.arg(dir);
        c
    };
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(dir);
        c
    };
    spawn_reaped(&mut cmd).map_err(|e| crate::i18n::tf("Cannot open the folder: {0}.", &[&e]))
}

/// The portal opens the folder of the file.
#[cfg(target_os = "linux")]
fn show_by_portal(path: &Path) -> zbus::Result<()> {
    let file = std::fs::File::open(path).map_err(|e| zbus::Error::InputOutput(e.into()))?;
    let options = std::collections::HashMap::<&str, zbus::zvariant::Value>::new();
    portal(
        "org.freedesktop.portal.OpenURI",
        "OpenDirectory",
        &("", zbus::zvariant::Fd::from(file.as_fd()), options),
    )?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn show_items(path: &Path) -> zbus::Result<()> {
    let connection = zbus::blocking::Connection::session()?;
    connection.call_method(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        Some("org.freedesktop.FileManager1"),
        "ShowItems",
        &(vec![file_uri(path)], ""),
    )?;
    Ok(())
}

/// `file://` URI of an absolute path, with percent-encoding.
pub fn file_uri(path: &Path) -> String {
    #[cfg(target_os = "linux")]
    let bytes = path.as_os_str().as_bytes();
    #[cfg(not(target_os = "linux"))]
    let owned = path.to_string_lossy();
    #[cfg(not(target_os = "linux"))]
    let bytes = owned.as_bytes();
    let mut uri = String::from("file://");
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// Put clip files onto the desktop clipboard as `text/uri-list` so apps
/// like Discord accept them directly on Ctrl+V.
#[cfg(target_os = "linux")]
pub fn copy_files_to_clipboard(paths: &[PathBuf]) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let payload: String = paths
        .iter()
        .map(|p| format!("{}\r\n", file_uri(p)))
        .collect();
    let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let tools: &[(&str, &[&str])] = if on_wayland {
        &[
            ("wl-copy", &["-t", "text/uri-list"]),
            ("xclip", &["-selection", "clipboard", "-t", "text/uri-list"]),
        ]
    } else {
        &[
            ("xclip", &["-selection", "clipboard", "-t", "text/uri-list"]),
            ("wl-copy", &["-t", "text/uri-list"]),
        ]
    };
    for (prog, args) in tools {
        let Ok(mut child) = Command::new(prog)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(payload.as_bytes());
        }
        // Both `wl-copy` and `xclip` fork to serve the clipboard once stdin
        // closes, so waiting reaps the parent cleanly and reports errors.
        match child.wait() {
            Ok(s) if s.success() => return Ok(()),
            _ => continue,
        }
    }
    Err(
        crate::i18n::t("Install wl-clipboard (Wayland) or xclip (X11) to copy clip files.")
            .to_string(),
    )
}

/// Put the files on the clipboard as `CF_HDROP`, so Explorer and Discord
/// paste them.
#[cfg(target_os = "windows")]
pub fn copy_files_to_clipboard(paths: &[PathBuf]) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_HDROP;
    use windows::Win32::UI::Shell::DROPFILES;

    let fail = |e: &dyn std::fmt::Display| {
        crate::i18n::tf("Cannot copy the clip to the clipboard: {0}.", &[e])
    };
    // The file list: wide paths, then an empty one.
    let mut list: Vec<u16> = Vec::new();
    for path in paths {
        let abs = std::path::absolute(path).map_err(|e| fail(&e))?;
        list.extend(abs.as_os_str().encode_wide().chain([0]));
    }
    list.push(0);
    let header = std::mem::size_of::<DROPFILES>();
    // SAFETY: the block holds the header and the list. After a successful
    // SetClipboardData the system owns it; else it is freed here.
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, header + list.len() * 2).map_err(|e| fail(&e))?;
        let ptr = GlobalLock(mem).cast::<u8>();
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(fail(&std::io::Error::last_os_error()));
        }
        ptr.cast::<DROPFILES>().write_unaligned(DROPFILES {
            pFiles: header as u32,
            fWide: true.into(),
            ..Default::default()
        });
        std::ptr::copy_nonoverlapping(list.as_ptr().cast::<u8>(), ptr.add(header), list.len() * 2);
        let _ = GlobalUnlock(mem);
        // Another app may hold the clipboard for a moment.
        let mut open = OpenClipboard(None);
        for _ in 0..10 {
            if open.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            open = OpenClipboard(None);
        }
        let set = open
            .and_then(|()| {
                let set = EmptyClipboard()
                    .and_then(|()| SetClipboardData(u32::from(CF_HDROP.0), Some(HANDLE(mem.0))));
                let _ = CloseClipboard();
                set
            })
            .map(drop);
        if let Err(e) = set {
            let _ = GlobalFree(Some(mem));
            return Err(fail(&e));
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn copy_files_to_clipboard(_paths: &[PathBuf]) -> Result<(), String> {
    Err(crate::i18n::t("File clipboard copy is only supported on Linux.").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prints what the desktop of this computer says.
    #[test]
    #[ignore = "asks the real desktop"]
    fn less_motion_of_this_desktop() {
        println!("less motion: {}", super::less_motion());
    }

    #[test]
    fn a_network_share_keeps_its_two_backslashes() {
        let plain = |p| without_verbatim(p).map(|p| p.display().to_string());
        assert_eq!(
            plain(r"\\?\UNC\nas\clips\a.mp4").as_deref(),
            Some(r"\\nas\clips\a.mp4")
        );
        assert_eq!(plain(r"\\?\C:\a.mp4").as_deref(), Some(r"C:\a.mp4"));
        assert_eq!(plain(r"C:\a.mp4"), None);
    }

    #[test]
    fn uri_encodes_spaces_and_non_ascii() {
        assert_eq!(
            file_uri(Path::new("/home/a b/Clip é.mkv")),
            "file:///home/a%20b/Clip%20%C3%A9.mkv"
        );
    }

    /// The Trash lists the real folder, the library the one of the config.
    #[cfg(target_os = "linux")]
    #[test]
    fn restore_finds_a_clip_of_a_symlinked_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (real, link) = (tmp.path().join("real"), tmp.path().join("link"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let clip = link.join("nyxov restore test.mkv");
        std::fs::write(&clip, b"clip").unwrap();
        trash::delete(&clip).unwrap();
        assert!(!clip.exists());
        restore_clip(&clip).unwrap();
        assert_eq!(std::fs::read(&clip).unwrap(), b"clip");
        assert!(matches!(restore_clip(&clip), Err(RestoreError::Gone)));
    }
}
