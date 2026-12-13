//! Start the daemon at login: an XDG autostart entry.
//!
//! `reconcile` makes the file match the `start_with_system` preference.
//! The UI calls it at each start and when the switch changes, so a moved
//! or renamed AppImage gets a fresh entry.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

/// File name of the entry, below `<config home>/autostart`.
const FILE_NAME: &str = "dev.revry.Revry.Daemon.desktop";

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
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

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

#[cfg(test)]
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
