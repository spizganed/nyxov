//! Install the desktop launcher (`io.github.spizganed.Nyxov.desktop`) and icon
//! so xdg-desktop-portal accepts the app ID on Wayland.

#[cfg(not(target_os = "windows"))]
use std::io;
#[cfg(not(target_os = "windows"))]
use std::path::{Path, PathBuf};

#[cfg(not(target_os = "windows"))]
/// File in a tarball extract next to the binaries (same marker as the updater).
pub const TARBALL_MARK: &str = "nyxov-daemon.service";
#[cfg(not(target_os = "windows"))]
/// Launcher path below `$XDG_DATA_HOME`.
pub const DESKTOP_FILE: &str = "applications/io.github.spizganed.Nyxov.desktop";

#[cfg(not(target_os = "windows"))]
/// Quote one argument of an `Exec` key (Desktop Entry spec).
pub fn quote(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            // The string escape rule applies first, so `\` needs 4, and the
            // backslash of the others 2.
            '\\' => out.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                out.push_str("\\\\");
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
/// `s` as a plain string value (Desktop Entry spec): `\`, line breaks and
/// tabs are escaped, so a path cannot end the key and start another.
fn string_value(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

#[cfg(not(target_os = "windows"))]
/// `$XDG_DATA_HOME`, else `~/.local/share`.
pub fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")))
}

#[cfg(not(target_os = "windows"))]
/// The app's own desktop entry. The portal accepts the app ID
/// `io.github.spizganed.Nyxov` only when this file exists, and without the app
/// ID GlobalShortcuts refuses the save key.
fn entry(exec: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Nyxov\n\
         Comment=Instant replay clips with hardware encoding\n\
         Exec={}\n\
         TryExec={}\n\
         Icon=nyxov\n\
         Terminal=false\n\
         Categories=AudioVideo;Video;Recorder;\n",
        quote(exec),
        string_value(exec)
    )
}

#[cfg(not(target_os = "windows"))]
fn write_desktop(data_home: &Path, exec: &str) -> io::Result<bool> {
    let path = data_home.join(DESKTOP_FILE);
    let want = entry(exec);
    if std::fs::read_to_string(&path).is_ok_and(|have| have == want) {
        return Ok(false);
    }
    std::fs::create_dir_all(path.parent().unwrap_or(data_home))?;
    let tmp = path.with_extension("desktop.tmp");
    std::fs::write(&tmp, want)?;
    std::fs::rename(&tmp, &path)?;
    Ok(true)
}

#[cfg(not(target_os = "windows"))]
/// True when the menu entry starts the program of a tarball that is still
/// there. An AppImage leaves this entry alone, as it does with the `nyxov`
/// command.
pub fn tarball_entry(data_home: &Path) -> bool {
    std::fs::read_to_string(data_home.join(DESKTOP_FILE)).is_ok_and(|text| {
        text.lines()
            .filter_map(|l| l.strip_prefix("TryExec="))
            .map(|p| PathBuf::from(p.replace("\\\\", "\\")))
            .any(|p| {
                p.ends_with("nyxov") && p.with_file_name(TARBALL_MARK).is_file() && p.is_file()
            })
    })
}

/// The sizes of the app icon. The small ones are drawn with thicker lines.
pub const ICON_SIZES: [u32; 7] = [16, 32, 48, 64, 128, 256, 512];

#[cfg(not(target_os = "windows"))]
/// The place of the app icon with `px` pixels below `$XDG_DATA_HOME` and
/// below the `usr/share` of an AppImage.
pub fn icon_path(px: u32) -> String {
    format!("icons/hicolor/{px}x{px}/apps/nyxov.png")
}

#[cfg(not(target_os = "windows"))]
/// Copies the app icon in each size that `src` has. An icon of an older
/// version is replaced.
fn install_icons(data_home: &Path, src: impl Fn(u32) -> PathBuf) -> io::Result<()> {
    for px in ICON_SIZES {
        let Ok(new) = std::fs::read(src(px)) else {
            continue;
        };
        let icon = data_home.join(icon_path(px));
        if std::fs::read(&icon).is_ok_and(|old| old == new) {
            continue;
        }
        std::fs::create_dir_all(icon.parent().unwrap_or(data_home))?;
        std::fs::write(&icon, new)?;
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
/// For an AppImage, with the `usr/share` of the mounted image: write
/// `io.github.spizganed.Nyxov.desktop` and the icons below `data_home`. Files
/// that are already right and the entry of a tarball stay untouched. True
/// when the desktop file was written.
pub fn install(data_home: &Path, exec: &str, share: &Path) -> io::Result<bool> {
    if tarball_entry(data_home) {
        return Ok(false);
    }
    install_icons(data_home, |px| share.join(icon_path(px)))?;
    write_desktop(data_home, exec)
}

#[cfg(not(target_os = "windows"))]
/// For a tarball layout (`nyxov-daemon.service` and `nyxov` in `exe_dir`),
/// write `io.github.spizganed.Nyxov.desktop` with the absolute `nyxov` path and
/// copy the icons of `icons/hicolor`. Returns `Ok(false)` when `exe_dir` is
/// not a tarball or the desktop file already matches.
pub fn install_tarball(data_home: &Path, exe_dir: &Path) -> io::Result<bool> {
    let nyxov = exe_dir.join("nyxov");
    if !exe_dir.join(TARBALL_MARK).is_file() || !nyxov.is_file() {
        return Ok(false);
    }
    let icons = exe_dir.join("icons/hicolor");
    install_icons(data_home, |px| icons.join(format!("{px}x{px}.png")))?;
    write_desktop(data_home, &nyxov.to_string_lossy())
}

#[cfg(not(target_os = "windows"))]
/// Rebuild the KDE app cache now. Does nothing outside KDE.
pub fn refresh_kde_apps() {
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("KDE"));
    if !kde {
        return;
    }
    for tool in ["kbuildsycoca6", "kbuildsycoca5"] {
        let ran = std::process::Command::new(tool)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if ran.is_ok() {
            return;
        }
    }
}

#[cfg(not(target_os = "windows"))]
/// Install the launcher for a tarball install using the real environment.
/// Does nothing for AppImage, Flatpak, or non-tarball installs. Logs a
/// failure. Returns `true` when the desktop file was written.
pub fn apply_tarball() -> bool {
    if std::env::var_os("APPIMAGE").is_some_and(|v| !v.is_empty())
        || std::env::var_os("FLATPAK_ID").is_some()
        || Path::new("/.flatpak-info").exists()
    {
        return false;
    }
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    else {
        return false;
    };
    let Some(data_home) = data_home() else {
        return false;
    };
    match install_tarball(&data_home, &exe_dir) {
        Ok(written) => {
            if written {
                refresh_kde_apps();
            }
            written
        }
        Err(e) => {
            log::warn!("tarball launcher: {e}");
            false
        }
    }
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;

    #[test]
    fn an_appimage_leaves_the_entry_of_a_tarball() {
        let data = tempfile::tempdir().unwrap();
        let app = tempfile::tempdir().unwrap();
        let icon = app.path().join("share");
        for px in ["16", "256"] {
            let dir = icon.join(format!("icons/hicolor/{px}x{px}/apps"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("nyxov.png"), px).unwrap();
        }
        for f in [TARBALL_MARK, "nyxov"] {
            std::fs::write(app.path().join(f), b"x").unwrap();
        }
        let image = "/a/Nyxov.AppImage";
        let entry = || std::fs::read_to_string(data.path().join(DESKTOP_FILE)).unwrap();
        assert!(install(data.path(), image, &icon).unwrap());
        assert!(entry().contains(image));
        let small = data.path().join(icon_path(16));
        assert_eq!(std::fs::read(&small).unwrap(), b"16");
        assert!(
            !data.path().join(icon_path(48)).exists(),
            "not in this image"
        );
        std::fs::write(&small, b"old").unwrap();
        install(data.path(), image, &icon).unwrap();
        assert_eq!(std::fs::read(&small).unwrap(), b"16", "a new version");
        assert!(install_tarball(data.path(), app.path()).unwrap());
        assert!(!install(data.path(), image, &icon).unwrap());
        assert!(!entry().contains(image));
        // The tarball is gone: the AppImage takes the dead entry.
        std::fs::remove_file(app.path().join("nyxov")).unwrap();
        assert!(install(data.path(), image, &icon).unwrap());
        assert!(entry().contains(image));
    }

    #[test]
    fn install_tarball_writes_entry_with_abs_exec_and_icon() {
        let data = tempfile::tempdir().unwrap();
        let exe_dir = tempfile::tempdir().unwrap();
        std::fs::write(exe_dir.path().join(TARBALL_MARK), b"[Unit]\n").unwrap();
        let nyxov = exe_dir.path().join("nyxov");
        std::fs::write(&nyxov, b"bin").unwrap();
        let icon_src = exe_dir.path().join("icons/hicolor/256x256.png");
        std::fs::create_dir_all(icon_src.parent().unwrap()).unwrap();
        std::fs::write(&icon_src, b"png").unwrap();

        assert!(install_tarball(data.path(), exe_dir.path()).unwrap());
        // Already right: nothing to write.
        assert!(!install_tarball(data.path(), exe_dir.path()).unwrap());

        let text = std::fs::read_to_string(data.path().join(DESKTOP_FILE)).unwrap();
        let nyxov_s = nyxov.to_string_lossy();
        assert!(
            text.contains(&format!("Exec={}\n", quote(&nyxov_s))),
            "{text}"
        );
        assert!(text.contains(&format!("TryExec={nyxov_s}\n")), "{text}");
        assert_eq!(
            std::fs::read(data.path().join(icon_path(256))).unwrap(),
            b"png"
        );
    }

    #[test]
    fn try_exec_cannot_start_another_key() {
        // Read back: string escapes first, then the quoting of `Exec`.
        assert_eq!(quote("/a$b\"c"), r#""/a\\$b\\"c""#);
        let text = entry("/a\nExec=x\\b");
        assert!(text.contains("TryExec=/a\\nExec=x\\\\b\n"), "{text}");
        assert_eq!(text.matches("\nExec=").count(), 1, "{text}");
    }

    #[test]
    fn install_tarball_skips_when_marker_or_binary_missing() {
        let data = tempfile::tempdir().unwrap();
        let exe_dir = tempfile::tempdir().unwrap();
        std::fs::write(exe_dir.path().join("nyxov"), b"bin").unwrap();
        // No nyxov-daemon.service.
        assert!(!install_tarball(data.path(), exe_dir.path()).unwrap());
        assert!(!data.path().join(DESKTOP_FILE).exists());

        std::fs::write(exe_dir.path().join(TARBALL_MARK), b"[Unit]\n").unwrap();
        std::fs::remove_file(exe_dir.path().join("nyxov")).unwrap();
        // No nyxov binary.
        assert!(!install_tarball(data.path(), exe_dir.path()).unwrap());
        assert!(!data.path().join(DESKTOP_FILE).exists());
    }

    #[test]
    fn install_tarball_writes_entry_without_icon() {
        let data = tempfile::tempdir().unwrap();
        let exe_dir = tempfile::tempdir().unwrap();
        std::fs::write(exe_dir.path().join(TARBALL_MARK), b"[Unit]\n").unwrap();
        std::fs::write(exe_dir.path().join("nyxov"), b"bin").unwrap();

        assert!(install_tarball(data.path(), exe_dir.path()).unwrap());
        assert!(data.path().join(DESKTOP_FILE).exists());
        assert!(!data.path().join(icon_path(256)).exists());
    }
}
