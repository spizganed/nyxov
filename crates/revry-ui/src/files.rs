//! Clip file actions of the desktop: move to the Trash, restore, show in
//! the file manager. All of them block, so the caller runs them on the
//! background executor.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::library::Clip;
use crate::thumbs;

/// Move the clip file to the Trash and delete its cached thumbnails (they
/// are made again when the clip comes back).
pub fn trash_clip(clip: &Clip, thumbs_dir: &Path) -> Result<(), String> {
    trash::delete(&clip.path).map_err(|e| format!("Cannot move the clip to the Trash: {e}."))?;
    let strip = thumbs::strip_paths(thumbs_dir, clip, crate::tokens::size::STRIP_COUNT);
    for cache in std::iter::once(thumbs::cache_path(thumbs_dir, clip)).chain(strip) {
        let _ = std::fs::remove_file(cache);
    }
    Ok(())
}

/// Rename `from` to `to` in one step. It fails when `to` exists, so a file
/// that appeared after the name check is never replaced.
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
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EEXIST) {
        Err(crate::library::NAME_TAKEN.into())
    } else {
        Err(format!("Cannot rename the file: {e}."))
    }
}

/// Put the newest Trash entry of `original` back where it was.
pub fn restore_clip(original: &Path) -> Result<(), String> {
    let mut items: Vec<_> = trash::os_limited::list()
        .map_err(|e| format!("Cannot read the Trash: {e}."))?
        .into_iter()
        .filter(|item| item.original_path() == original)
        .collect();
    items.sort_by_key(|item| item.time_deleted);
    let newest = items
        .pop()
        .ok_or_else(|| "The clip is no longer in the Trash.".to_string())?;
    trash::os_limited::restore_all([newest])
        .map_err(|e| format!("Cannot restore the clip: {e}."))
}

/// Show the file in the file manager with the file selected. A file
/// manager without the D-Bus interface opens the folder.
pub fn show_in_file_manager(path: &Path) -> Result<(), String> {
    if show_items(path).is_ok() {
        return Ok(());
    }
    let dir = path.parent().unwrap_or(path);
    std::process::Command::new("xdg-open")
        .arg(dir)
        .spawn()
        .map(drop)
        .map_err(|e| format!("Cannot open the folder: {e}."))
}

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
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_encodes_spaces_and_non_ascii() {
        assert_eq!(
            file_uri(Path::new("/home/a b/Clip é.mkv")),
            "file:///home/a%20b/Clip%20%C3%A9.mkv"
        );
    }
}
