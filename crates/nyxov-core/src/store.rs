//! The Microsoft Store package (MSIX). Windows redirects what a packaged app
//! writes below `AppData`, and `AF_UNIX` sockets do not work there.

use std::path::PathBuf;
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
use windows::core::PWSTR;

/// The family name of the package that this process belongs to. `None`
/// outside a package.
fn family() -> Option<String> {
    let mut len = 0;
    // SAFETY: a length of 0 with no buffer only asks for the length.
    if unsafe { GetCurrentPackageFamilyName(&mut len, None) } != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }
    let mut name = vec![0u16; len as usize];
    // SAFETY: `name` has room for the `len` units that Windows asked for.
    let res = unsafe { GetCurrentPackageFamilyName(&mut len, Some(PWSTR(name.as_mut_ptr()))) };
    let end = name.iter().position(|c| *c == 0)?;
    (res == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&name[..end]))
}

/// The own folder of the package, which Windows does not redirect. `None`
/// outside a package.
pub fn folder() -> Option<PathBuf> {
    static FOLDER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| {
            let base = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty())?;
            let packages = PathBuf::from(base).join("Packages");
            Some(packages.join(family()?).join("LocalState"))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_plain_program_is_in_no_package() {
        assert_eq!(super::folder(), None);
    }
}
