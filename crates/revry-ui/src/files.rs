//! Clip file actions of the desktop: move to the Trash, restore, show in
//! the file manager. All of them block, so the caller runs them on the
//! background executor.

#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::library::Clip;
use crate::thumbs;

/// Move the clip file to the Trash and delete its cached thumbnails (they
/// are made again when the clip comes back).
pub fn trash_clip(clip: &Clip, thumbs_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let r = retry_in_use(
        || trash::delete(&clip.path),
        // HRESULTs of a sharing violation or access denied, plain and
        // from the shell's copy engine (source side).
        |e| {
            matches!(e, trash::Error::Os { code, .. }
                if matches!(*code as u32, 0x8007_0020 | 0x8007_0005 | 0x8027_0027 | 0x8027_0021))
        },
    );
    #[cfg(not(target_os = "windows"))]
    let r = trash::delete(&clip.path);
    r.map_err(|e| crate::i18n::tf("Cannot move the clip to the Trash: {0}.", &[&e]))?;
    let strip = thumbs::strip_paths(thumbs_dir, clip, crate::tokens::size::STRIP_COUNT);
    for cache in std::iter::once(thumbs::cache_path(thumbs_dir, clip)).chain(strip) {
        let _ = std::fs::remove_file(cache);
    }
    Ok(())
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
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::EEXIST) {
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
    let r = retry_in_use(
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

/// Run `op` again for about a second while `in_use` says another handle
/// holds the file: the player threads close the clip a moment after the
/// stage closes.
#[cfg(target_os = "windows")]
fn retry_in_use<T, E>(
    mut op: impl FnMut() -> Result<T, E>,
    in_use: impl Fn(&E) -> bool,
) -> Result<T, E> {
    for _ in 0..10 {
        match op() {
            Err(e) if in_use(&e) => std::thread::sleep(std::time::Duration::from_millis(100)),
            r => return r,
        }
    }
    op()
}

/// Rename `from` to `to`, failing if `to` already exists.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn rename_noreplace(from: &Path, to: &Path) -> Result<(), String> {
    if to.exists() {
        return Err(crate::i18n::t("A file with that name exists. Pick another name.").into());
    }
    std::fs::rename(from, to).map_err(|e| crate::i18n::tf("Cannot rename the file: {0}.", &[&e]))
}

/// Put the newest Trash entry of `original` back where it was.
pub fn restore_clip(original: &Path) -> Result<(), String> {
    let mut items: Vec<_> = trash::os_limited::list()
        .map_err(|e| crate::i18n::tf("Cannot read the Trash: {0}.", &[&e]))?
        .into_iter()
        .filter(|item| item.original_path() == original)
        .collect();
    items.sort_by_key(|item| item.time_deleted);
    let newest = items
        .pop()
        .ok_or_else(|| crate::i18n::t("The clip is no longer in the Trash.").to_string())?;
    trash::os_limited::restore_all([newest])
        .map_err(|e| crate::i18n::tf("Cannot restore the clip: {0}.", &[&e]))
}

/// Show the file in the file manager with the file selected. A file
/// manager without the D-Bus interface opens the folder.
#[cfg(target_os = "linux")]
pub fn show_in_file_manager(path: &Path) -> Result<(), String> {
    if show_items(path).is_ok() {
        return Ok(());
    }
    let dir = path.parent().unwrap_or(path);
    std::process::Command::new("xdg-open")
        .arg(dir)
        .spawn()
        .map(drop)
        .map_err(|e| crate::i18n::tf("Cannot open the folder: {0}.", &[&e]))
}

/// Reveal the file in Windows Explorer, or open its parent folder.
#[cfg(target_os = "windows")]
pub fn show_in_file_manager(path: &Path) -> Result<(), String> {
    let mut select = std::ffi::OsString::from("/select,");
    select.push(path.as_os_str());
    if std::process::Command::new("explorer.exe")
        .arg(select)
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    let dir = path.parent().unwrap_or(path);
    std::process::Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .map(drop)
        .map_err(|e| crate::i18n::tf("Cannot open the folder: {0}.", &[&e]))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn show_in_file_manager(path: &Path) -> Result<(), String> {
    let dir = path.parent().unwrap_or(path);
    std::process::Command::new("open")
        .arg(dir)
        .spawn()
        .map(drop)
        .map_err(|e| crate::i18n::tf("Cannot open the folder: {0}.", &[&e]))
}

/// The `ffmpeg` program for GIF export: the copy next to Revry (the
/// Windows installer ships one), else `ffmpeg` from `PATH`.
fn ffmpeg_program() -> std::path::PathBuf {
    let name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| name.into())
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
    cmd.spawn()
        .map(drop)
        .map_err(|e| crate::i18n::tf("Cannot open the folder: {0}.", &[&e]))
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

/// Put a clip file onto the desktop clipboard as `text/uri-list` so apps
/// like Discord accept it directly on Ctrl+V.
#[cfg(target_os = "linux")]
pub fn copy_file_to_clipboard(path: &Path) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let payload = format!("{}\r\n", file_uri(path));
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

/// Put the file on the clipboard as `CF_HDROP`, so Explorer and Discord
/// paste the file.
#[cfg(target_os = "windows")]
pub fn copy_file_to_clipboard(path: &Path) -> Result<(), String> {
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
    let abs = std::path::absolute(path).map_err(|e| fail(&e))?;
    // The file list: one wide path, then an empty one.
    let mut list: Vec<u16> = abs.as_os_str().encode_wide().collect();
    list.extend([0, 0]);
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
pub fn copy_file_to_clipboard(_path: &Path) -> Result<(), String> {
    Err(crate::i18n::t("File clipboard copy is only supported on Linux.").to_string())
}

/// Export a clip (or its trimmed range) as a high-quality loopable GIF next to
/// `input` (15 fps, max width 640 px, two-pass palette) and try to copy it to
/// the clipboard. Returns `(output_path, copied)`.
pub fn export_gif(
    input: &Path,
    range: Option<(std::time::Duration, std::time::Duration)>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(std::path::PathBuf, bool), String> {
    use std::process::{Command, Stdio};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let abs_in = std::path::absolute(input).unwrap_or_else(|_| input.to_path_buf());
    let parent = abs_in.parent().unwrap_or_else(|| Path::new("."));
    let stem = abs_in
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    // Reserve the name with `create_new`, so ffmpeg's `-y` only replaces
    // our own empty file and never a file that appeared after the check.
    let out = (1..=999)
        .map(|n| match n {
            1 => parent.join(format!("{stem}.gif")),
            n => parent.join(format!("{stem}_{n}.gif")),
        })
        .find_map(|p| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
                .ok()
                .map(|_| p)
        })
        .ok_or_else(|| {
            crate::i18n::t("Cannot create the GIF file next to the clip.").to_string()
        })?;
    let mut cmd = Command::new(ffmpeg_program());
    cmd.arg("-y")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // ffmpeg.exe is a console program: no window may flash.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    if let Some((start, end)) = range {
        let dur = end.saturating_sub(start);
        if dur.as_secs_f64() > 0.05 {
            cmd.args(["-ss", &format!("{:.3}", start.as_secs_f64())]);
            cmd.args(["-t", &format!("{:.3}", dur.as_secs_f64())]);
        }
    }
    cmd.arg("-i").arg(&abs_in).args([
        "-vf",
        "fps=15,scale='min(640,iw)':-1:flags=lanczos,split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3",
        "-loop",
        "0",
    ])
    .arg(&out);
    let mut child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_file(&out);
        crate::i18n::tf("Cannot run ffmpeg for GIF export: {0}.", &[&e])
    })?;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&out);
            return Err(crate::i18n::t("GIF export cancelled.").to_string());
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&out);
                return Err(crate::i18n::tf("GIF export failed: {0}.", &[&e]));
            }
        }
    };
    if !status.success() {
        let _ = std::fs::remove_file(&out);
        return Err(crate::i18n::t("ffmpeg failed while exporting the GIF.").to_string());
    }
    let copied = copy_file_to_clipboard(&out).is_ok();
    Ok((out, copied))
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
