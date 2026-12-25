//! Files on the clipboard of the desktop.

#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Why no file got onto the clipboard.
#[derive(Debug)]
pub enum CopyError {
    /// Linux: neither `wl-copy` nor `xclip` works.
    NoTool,
    Failed(String),
}

impl std::fmt::Display for CopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoTool => "install wl-clipboard (Wayland) or xclip (X11)",
            Self::Failed(e) => e,
        })
    }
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

/// The files as `text/uri-list`.
#[cfg(target_os = "linux")]
pub fn uri_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| format!("{}\r\n", file_uri(p)))
        .collect()
}

/// Put clip files onto the desktop clipboard as `text/uri-list` so apps
/// like Discord accept them directly on Ctrl+V.
#[cfg(target_os = "linux")]
pub fn copy_files(paths: &[PathBuf]) -> Result<(), CopyError> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let payload = uri_list(paths);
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
    Err(CopyError::NoTool)
}

/// Put the files on the clipboard as `CF_HDROP`, so Explorer and Discord
/// paste them.
#[cfg(target_os = "windows")]
pub fn copy_files(paths: &[PathBuf]) -> Result<(), CopyError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_HDROP;
    use windows::Win32::UI::Shell::DROPFILES;

    let fail = |e: &dyn std::fmt::Display| CopyError::Failed(e.to_string());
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
pub fn copy_files(_paths: &[PathBuf]) -> Result<(), CopyError> {
    Err(CopyError::Failed("not supported on this system".into()))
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
