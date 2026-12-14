//! Start the daemon at login: an XDG autostart entry.
//!
//! `reconcile` makes the file match the `start_with_system` preference.
//! The UI calls it at each start and when the switch changes, so a moved
//! or renamed AppImage gets a fresh entry.

#[cfg(not(target_os = "windows"))]
use std::ffi::OsStr;
#[cfg(not(target_os = "windows"))]
use std::io;
#[cfg(not(target_os = "windows"))]
use std::path::{Path, PathBuf};

#[cfg(not(target_os = "windows"))]
/// File name of the entry, below `<config home>/autostart`.
const FILE_NAME: &str = "dev.revry.Revry.Daemon.desktop";

#[cfg(not(target_os = "windows"))]
/// Quote one argument of an `Exec` key (Desktop Entry spec).
fn quote(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            // The string escape rule applies first, so `\` needs 4.
            '\\' => out.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            // A raw line break would end the key and start a new one.
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(not(target_os = "windows"))]
/// The `Exec` value: `"$APPIMAGE" daemon` for an AppImage, else the `revry`
/// CLI next to `revry-ui` (`cli`), else `revry` from `PATH`.
pub fn exec_line(appimage: Option<&OsStr>, cli: Option<&Path>) -> String {
    let program = match (appimage, cli) {
        (Some(image), _) => quote(&image.to_string_lossy()),
        (None, Some(cli)) => quote(&cli.to_string_lossy()),
        (None, None) => "revry".to_string(),
    };
    format!("{program} daemon")
}

#[cfg(not(target_os = "windows"))]
fn entry(exec: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Revry replay buffer\n\
         Exec={exec}\n\
         Icon=revry\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-enabled=true\n\
         X-KDE-autostart-phase=2\n"
    )
}

#[cfg(not(target_os = "windows"))]
/// Make the entry below `config_home` match `enabled`. A file that is
/// already right stays untouched.
pub fn reconcile(config_home: &Path, enabled: bool, exec: &str) -> io::Result<()> {
    let path = config_home.join("autostart").join(FILE_NAME);
    if !enabled {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let want = entry(exec);
    if std::fs::read_to_string(&path).is_ok_and(|have| have == want) {
        return Ok(());
    }
    std::fs::create_dir_all(path.parent().unwrap_or(config_home))?;
    let tmp = path.with_extension("desktop.tmp");
    std::fs::write(&tmp, want)?;
    std::fs::rename(&tmp, &path)
}

#[cfg(not(target_os = "windows"))]
/// `reconcile` with the real environment. Logs a failure.
pub fn apply(enabled: bool) {
    // Flatpak needs the Background portal for this. Not done yet.
    if std::env::var_os("FLATPAK_ID").is_some() {
        return;
    }
    // `config.toml` is `<config home>/revry/config.toml`.
    let config = revry_core::config::config_path();
    let Some(home) = config.parent().and_then(Path::parent) else {
        return;
    };
    let cli: Option<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("revry")))
        .filter(|path| path.exists());
    let exec = exec_line(std::env::var_os("APPIMAGE").as_deref(), cli.as_deref());
    if let Err(e) = reconcile(home, enabled, &exec) {
        log::warn!("autostart entry: {e}");
    }
}

#[cfg(target_os = "windows")]
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
#[cfg(target_os = "windows")]
const VALUE_NAME: &str = "Revry";

#[cfg(target_os = "windows")]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `revry-daemon.exe` itself: a GUI-subsystem binary, so no console window
/// opens at login (`revry.exe daemon` is a console program).
#[cfg(target_os = "windows")]
fn daemon_command() -> String {
    format!("\"{}\"", crate::daemon::daemon_program().display())
}

#[cfg(target_os = "windows")]
pub fn enable() -> std::io::Result<()> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_SZ, RegCloseKey, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    let subkey = wide(RUN_KEY);
    let name = wide(VALUE_NAME);
    let cmd = wide(&daemon_command());
    let mut key = HKEY::default();
    // SAFETY: `subkey` is NUL-terminated and `key` is a valid out-pointer.
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_WRITE,
            &mut key,
        )
    }
    .ok()
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    // SAFETY: `cmd` is NUL-terminated UTF-16; slice length is in bytes.
    let bytes = unsafe { std::slice::from_raw_parts(cmd.as_ptr().cast::<u8>(), cmd.len() * 2) };
    let res = unsafe { RegSetValueExW(key, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes)) };
    // SAFETY: `key` was opened by `RegOpenKeyExW`.
    unsafe {
        let _ = RegCloseKey(key);
    }
    res.ok().map_err(|e| std::io::Error::other(e.to_string()))
}

#[cfg(target_os = "windows")]
pub fn disable() -> std::io::Result<()> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    };
    use windows::core::PCWSTR;

    let subkey = wide(RUN_KEY);
    let name = wide(VALUE_NAME);
    let mut key = HKEY::default();
    // SAFETY: `subkey` is NUL-terminated and `key` is a valid out-pointer.
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_WRITE,
            &mut key,
        )
    }
    .ok()
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    // SAFETY: `name` is NUL-terminated UTF-16 and `key` is open.
    let res = unsafe { RegDeleteValueW(key, PCWSTR(name.as_ptr())) };
    // SAFETY: `key` was opened by `RegOpenKeyExW`.
    unsafe {
        let _ = RegCloseKey(key);
    }
    if res == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    res.ok().map_err(|e| std::io::Error::other(e.to_string()))
}

#[cfg(target_os = "windows")]
pub fn is_enabled() -> bool {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    let subkey = wide(RUN_KEY);
    let name = wide(VALUE_NAME);
    let mut key = HKEY::default();
    // SAFETY: `subkey` is NUL-terminated and `key` is a valid out-pointer.
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut key,
        )
    }
    .is_err()
    {
        return false;
    }
    // SAFETY: `name` is NUL-terminated UTF-16 and `key` is open.
    let res = unsafe { RegQueryValueExW(key, PCWSTR(name.as_ptr()), None, None, None, None) };
    // SAFETY: `key` was opened by `RegOpenKeyExW`.
    unsafe {
        let _ = RegCloseKey(key);
    }
    res.is_ok()
}

#[cfg(target_os = "windows")]
pub fn apply(enabled: bool) {
    let res = if enabled { enable() } else { disable() };
    if let Err(e) = res {
        log::warn!("autostart entry: {e}");
    }
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;

    #[test]
    fn exec_for_an_appimage_with_spaces() {
        let image = OsStr::new("/home/me/My Apps/Revry $1.AppImage");
        assert_eq!(
            exec_line(Some(image), Some(Path::new("/x/revry"))),
            "\"/home/me/My Apps/Revry \\$1.AppImage\" daemon"
        );
    }

    #[test]
    fn exec_without_an_appimage() {
        assert_eq!(
            exec_line(None, Some(Path::new("/usr/bin/revry"))),
            "\"/usr/bin/revry\" daemon"
        );
        assert_eq!(exec_line(None, None), "revry daemon");
    }

    #[test]
    fn quote_escapes_reserved_characters() {
        assert_eq!(quote(r#"a"b\c%d"#), r#""a\"b\\\\c%%d""#);
        assert_eq!(quote("a\nExec=x\rb"), r#""a\nExec=x\rb""#);
    }

    #[test]
    fn reconcile_writes_rewrites_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("autostart").join(FILE_NAME);
        reconcile(dir.path(), true, "\"/a\" daemon").unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("Exec=\"/a\" daemon\n"), "{text}");
        assert!(text.contains("NoDisplay=true") && text.contains("Icon=revry"));
        reconcile(dir.path(), true, "\"/b\" daemon").unwrap();
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("Exec=\"/b\" daemon")
        );
        reconcile(dir.path(), false, "").unwrap();
        assert!(!file.exists());
        // Removing a missing file is fine.
        reconcile(dir.path(), false, "").unwrap();
    }
}
