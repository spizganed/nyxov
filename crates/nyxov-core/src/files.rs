//! Rename a clip and bring it back from the Trash, for the window and the
//! terminal app.

#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Run `op` again for about a second while `in_use` says another handle
/// holds the file: the player and the loader of the app close the clip a
/// moment later.
#[cfg(target_os = "windows")]
pub fn retry_in_use<T, E>(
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

/// Windows cannot make a file named like a device (`CON`, `com1.mkv`),
/// ending in a dot, or with `< > " | ? *` or a control character.
pub fn windows_forbids(name: &str) -> bool {
    const DEVICES: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    name.ends_with('.')
        || name.contains(|c: char| "<>\"|?*".contains(c) || c < ' ')
        || DEVICES.iter().any(|d| d.eq_ignore_ascii_case(stem))
}

/// The path that a rename of `path` to the file stem `name` makes. The
/// folder and the extension stay. An error says what to change.
pub fn rename_target(path: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(crate::i18n::t("Enter a name.").into());
    }
    // On Windows `\` and `C:` leave the folder and `name:x` writes an
    // alternate data stream.
    let bad: &[char] = if cfg!(windows) {
        &['/', '\\', ':', '\0']
    } else {
        &['/', '\0']
    };
    if name.contains(bad) {
        return Err(crate::i18n::t("A name cannot contain a slash or a colon.").into());
    }
    if name.starts_with('.') {
        return Err(crate::i18n::t("A name cannot start with a dot.").into());
    }
    if cfg!(windows) && windows_forbids(name) {
        return Err(crate::i18n::t("Windows does not allow that name.").into());
    }
    let mut file = name.to_string();
    if let Some(ext) = path.extension() {
        file.push('.');
        file.push_str(&ext.to_string_lossy());
    }
    if file.len() > 255 {
        return Err(crate::i18n::t("That name is too long.").into());
    }
    let target = path.with_file_name(file);
    // On Windows "Clip" names the file "clip": a case-only rename is fine.
    let same_file = || {
        path.canonicalize()
            .is_ok_and(|p| target.canonicalize().is_ok_and(|t| t == p))
    };
    if target != path && target.symlink_metadata().is_ok() && !same_file() {
        return Err(crate::i18n::t("A file with that name exists. Pick another name.").into());
    }
    Ok(target)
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
