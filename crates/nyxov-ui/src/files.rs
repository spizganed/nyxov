//! Clip file actions of the desktop: move to the Trash, restore, show in
//! the file manager. All of them block, so the caller runs them on the
//! background executor.

pub use nyxov_core::files::{RestoreError, rename_noreplace, restore_clip};
#[cfg(target_os = "linux")]
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

use crate::library::Clip;
use crate::thumbs;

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
        &(vec![nyxov_core::clipboard::file_uri(path)], ""),
    )?;
    Ok(())
}

/// Put clip files onto the desktop clipboard, so apps like Discord accept
/// them directly on Ctrl+V.
pub fn copy_files_to_clipboard(paths: &[PathBuf]) -> Result<(), String> {
    use nyxov_core::clipboard::{CopyError, copy_files};
    let copied = copy_files(paths);
    #[cfg(target_os = "linux")]
    if matches!(copied, Err(CopyError::NoTool))
        && crate::clip_serve::serve(nyxov_core::clipboard::uri_list(paths))
    {
        return Ok(());
    }
    copied.map_err(|e| match e {
        CopyError::NoTool => {
            crate::i18n::t("Install wl-clipboard (Wayland) or xclip (X11) to copy clip files.")
                .to_string()
        }
        CopyError::Failed(e) => {
            crate::i18n::tf("Cannot copy the clip to the clipboard: {0}.", &[&e])
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
