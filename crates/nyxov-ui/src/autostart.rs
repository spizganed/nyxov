//! Start the daemon at login: an XDG autostart entry.
//!
//! `reconcile` makes the file match the `start_with_system` preference.
//! The UI calls it at each start and when the switch changes, so a moved
//! or renamed AppImage gets a fresh entry.
//!
//! An AppImage also gets its own launcher (`install_launcher`), which the
//! portal needs to accept the app ID, and a `nyxov` command (`link_cli`).

#[cfg(not(target_os = "windows"))]
use nyxov_core::launcher::{data_home, quote, refresh_kde_apps};
#[cfg(not(target_os = "windows"))]
use std::ffi::OsStr;
#[cfg(not(target_os = "windows"))]
use std::io;
#[cfg(not(target_os = "windows"))]
use std::path::{Path, PathBuf};

#[cfg(not(target_os = "windows"))]
/// File name of the entry, below `<config home>/autostart`.
const FILE_NAME: &str = "io.github.spizganed.Nyxov.Daemon.desktop";

#[cfg(not(target_os = "windows"))]
/// Drop-in for the unit that systemd's xdg-autostart-generator makes of the
/// entry, below `<config home>`.
const DROP_IN: &str =
    "systemd/user/app-io.github.spizganed.Nyxov.Daemon@autostart.service.d/nyxov.conf";

#[cfg(not(target_os = "windows"))]
/// A stop sends SIGTERM to the whole unit by default. The AppImage runtime
/// then unmounts the image, and the daemon dies of SIGBUS on code it has
/// not read yet. So stop the daemon alone; the runtime then unmounts the
/// image and exits by itself (`mixed` would SIGKILL it and leave a dead
/// mount).
const DROP_IN_TEXT: &str = "# Written by Nyxov: stop the daemon before the AppImage runtime.\n\
                            [Service]\nKillMode=process\n";

#[cfg(not(target_os = "windows"))]
/// The `Exec` value: `"$APPIMAGE" daemon` for an AppImage, else the `nyxov`
/// CLI next to `nyxov-ui` (`cli`), else `nyxov` from `PATH`.
pub fn exec_line(appimage: Option<&OsStr>, cli: Option<&Path>) -> String {
    let program = match (appimage, cli) {
        (Some(image), _) => quote(&image.to_string_lossy()),
        (None, Some(cli)) => quote(&cli.to_string_lossy()),
        (None, None) => "nyxov".to_string(),
    };
    format!("{program} daemon")
}

#[cfg(not(target_os = "windows"))]
fn entry(exec: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Nyxov replay buffer\n\
         Exec={exec}\n\
         Icon=nyxov\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-enabled=true\n\
         X-KDE-autostart-phase=2\n"
    )
}

#[cfg(not(target_os = "windows"))]
/// Make the entry and its unit drop-in below `config_home` match `enabled`.
/// True when it wrote the drop-in.
pub fn reconcile(config_home: &Path, enabled: bool, exec: &str) -> io::Result<bool> {
    let entry = enabled.then(|| entry(exec));
    let path = config_home.join("autostart").join(FILE_NAME);
    sync_file(&path, entry.as_deref())?;
    sync_file(&config_home.join(DROP_IN), enabled.then_some(DROP_IN_TEXT))
}

#[cfg(not(target_os = "windows"))]
/// Write `want` to `path`, or remove it for `None`. A file that is already
/// right stays untouched. True when it wrote the file.
fn sync_file(path: &Path, want: Option<&str>) -> io::Result<bool> {
    let Some(want) = want else {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(false),
        };
    };
    if std::fs::read_to_string(path).is_ok_and(|have| have == want) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, want)?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

#[cfg(target_os = "linux")]
/// Ask the desktop to start the daemon at login, or to stop doing that.
fn request_background(autostart: bool) -> zbus::Result<()> {
    use zbus::zvariant::Value;
    let options = std::collections::HashMap::from([
        ("autostart", Value::from(autostart)),
        ("commandline", Value::from(vec!["nyxov", "daemon"])),
    ]);
    crate::files::portal(
        "org.freedesktop.portal.Background",
        "RequestBackground",
        &("", options),
    )
    .map(drop)
}

#[cfg(not(target_os = "windows"))]
/// `reconcile` with the real environment. Logs a failure and returns it
/// (from the portal of a Flatpak it is only in the log).
pub fn apply(enabled: bool) -> Result<(), String> {
    // A Flatpak cannot write the entry: the Background portal does it.
    #[cfg(target_os = "linux")]
    if crate::update::in_flatpak() {
        // Off the UI thread: the portal can take a moment to start.
        let _ = std::thread::Builder::new()
            .name("nyxov-ui-portal".into())
            .spawn(move || {
                if let Err(e) = request_background(enabled) {
                    log::warn!("autostart through the portal: {e}");
                }
            });
        return Ok(());
    }
    // `config.toml` is `<config home>/nyxov/config.toml`.
    let config = nyxov_core::config::config_path();
    let Some(home) = config.parent().and_then(Path::parent) else {
        return Ok(());
    };
    let cli: Option<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("nyxov")))
        .filter(|path| path.exists());
    let exec = exec_line(std::env::var_os("APPIMAGE").as_deref(), cli.as_deref());
    match reconcile(home, enabled, &exec) {
        // systemd reads a new drop-in only at a reload (or the next login).
        Ok(true) if Path::new("/run/systemd/system").exists() => {
            let _ = std::thread::Builder::new()
                .name("nyxov-ui-reload".into())
                .spawn(|| {
                    let _ = std::process::Command::new("systemctl")
                        .args(["--user", "daemon-reload"])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                });
        }
        Ok(_) => {}
        Err(e) => {
            log::warn!("autostart entry: {e}");
            return Err(e.to_string());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
/// Write `io.github.spizganed.Nyxov.desktop` and the icon below `data_home` for the
/// AppImage at `appimage`. The icon comes from the mounted image `appdir`.
/// Files that are already right stay untouched. True when the desktop
/// file was written.
pub fn install_launcher(data_home: &Path, appimage: &str, appdir: &Path) -> io::Result<bool> {
    nyxov_core::launcher::install(
        data_home,
        appimage,
        &appdir
            .join("usr/share")
            .join(nyxov_core::launcher::ICON_DEST),
    )
}

#[cfg(not(target_os = "windows"))]
/// Link `nyxov` in `bin_dir` to the AppImage, so `nyxov clip` (a desktop
/// key binding) and `nyxov doctor` work. Another install stays: a `nyxov`
/// that is no link, or a link to the program of an unpacked tarball.
pub fn link_cli(bin_dir: &Path, appimage: &str) -> io::Result<()> {
    let link = bin_dir.join("nyxov");
    match std::fs::symlink_metadata(&link) {
        Ok(m) if !m.file_type().is_symlink() => return Ok(()),
        Ok(_) if std::fs::read_link(&link)? == Path::new(appimage) => return Ok(()),
        Ok(_) if link.canonicalize().is_ok_and(|to| to.ends_with("nyxov")) => return Ok(()),
        Ok(_) => std::fs::remove_file(&link)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::create_dir_all(bin_dir)?;
    std::os::unix::fs::symlink(appimage, &link)
}

#[cfg(not(target_os = "windows"))]
/// Remove a file. A missing file is fine.
fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(not(target_os = "windows"))]
/// Remove what an AppImage wrote: the autostart entry with its drop-in
/// (below `config_home`), the launcher and icon (below `data_home`) and
/// the `nyxov` link in `bin_dir` when it points at `appimage`. Tries
/// every file and returns the first error.
pub fn remove_files(
    config_home: &Path,
    data_home: &Path,
    bin_dir: &Path,
    appimage: &Path,
) -> io::Result<()> {
    let link = bin_dir.join("nyxov");
    let ours = std::fs::read_link(&link).is_ok_and(|to| to == appimage);
    [
        reconcile(config_home, false, "").map(drop),
        remove(&data_home.join("applications/io.github.spizganed.Nyxov.desktop")),
        remove(&data_home.join("icons/hicolor/256x256/apps/nyxov.png")),
        if ours { remove(&link) } else { Ok(()) },
    ]
    .into_iter()
    .collect()
}

#[cfg(not(target_os = "windows"))]
/// Remove what 0.1.0 (named Revry) wrote: autostart entry, unit drop-in and
/// its folder, launcher, icon, and the `revry` link when it points at an
/// AppImage. The new files come from `reconcile` and `install_launcher`.
/// Tries every file and returns the first error.
pub fn remove_legacy(config_home: &Path, data_home: &Path, bin_dir: &Path) -> io::Result<()> {
    let dir = config_home.join("systemd/user/app-dev.revry.Revry.Daemon@autostart.service.d");
    let link = bin_dir.join("revry");
    let ours =
        std::fs::read_link(&link).is_ok_and(|to| to.to_string_lossy().ends_with(".AppImage"));
    [
        remove(&config_home.join("autostart/dev.revry.Revry.Daemon.desktop")),
        remove(&dir.join("revry.conf")),
        match std::fs::remove_dir(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            // A drop-in of the user stays, with its folder.
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
            r => r,
        },
        remove(&data_home.join("applications/dev.revry.Revry.desktop")),
        remove(&data_home.join("icons/hicolor/256x256/apps/revry.png")),
        if ours { remove(&link) } else { Ok(()) },
    ]
    .into_iter()
    .collect()
}

#[cfg(not(target_os = "windows"))]
/// `remove_legacy` with the real environment. Logs a failure.
pub fn apply_legacy() {
    let config = nyxov_core::config::config_path();
    let (Some(config_home), Some(data_home), Some(home)) = (
        config.parent().and_then(Path::parent),
        data_home(),
        std::env::var_os("HOME"),
    ) else {
        return;
    };
    let bin_dir = Path::new(&home).join(".local/bin");
    if let Err(e) = remove_legacy(config_home, &data_home, &bin_dir) {
        log::warn!("old Revry files: {e}");
    }
}

#[cfg(not(target_os = "windows"))]
/// Uninstall the AppImage at `appimage` with the real environment: stop
/// the daemon, remove its files and the image itself. Clips and
/// `config.toml` stay. The caller quits after it.
pub fn uninstall(appimage: &Path) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let config = nyxov_core::config::config_path();
    let (Some(config_home), Some(data_home), Some(home)) = (
        config.parent().and_then(Path::parent),
        data_home(),
        std::env::var_os("HOME"),
    ) else {
        return Err("no home folder".into());
    };
    // A clean exit: systemd restarts neither this nor the transient unit.
    let _ = crate::daemon::request(
        &nyxov_core::ipc::socket_path(),
        &nyxov_core::ipc::Request::Shutdown,
    );
    let systemctl = |args: &[&str]| {
        let _ = Command::new("systemctl")
            .arg("--user")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    };
    systemctl(&[
        "stop",
        "app-io.github.spizganed.Nyxov.Daemon@autostart.service",
    ]);
    let bin_dir = Path::new(&home).join(".local/bin");
    let files = remove_files(config_home, &data_home, &bin_dir, appimage);
    #[cfg(target_os = "linux")]
    nyxov_core::nvidia_profile::remove();
    systemctl(&["daemon-reload"]);
    files
        .and_then(|()| remove(appimage))
        .map_err(|e| e.to_string())
}

#[cfg(not(target_os = "windows"))]
/// Install the launcher with the real environment for an AppImage or a
/// tarball install. Logs a failure. Call it before the window opens: on
/// Wayland the compositor takes the window icon from the desktop file of
/// the app ID when the window appears.
pub fn apply_launcher() {
    let (Some(image), Some(appdir)) = (std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR"))
    else {
        nyxov_core::launcher::apply_tarball();
        return;
    };
    let Some(data_home) = data_home() else {
        return;
    };
    let image = image.to_string_lossy();
    match install_launcher(&data_home, &image, Path::new(&appdir)) {
        // KDE reads desktop files from its own cache, which it rebuilds a
        // moment after a change: too late for the window about to open.
        Ok(true) => refresh_kde_apps(),
        Ok(false) => {}
        Err(e) => log::warn!("AppImage launcher: {e}"),
    }
}

#[cfg(not(target_os = "windows"))]
/// AppImage only: link `nyxov` in `~/.local/bin` (`link_cli`). Logs a
/// failure. Needs no window, so it runs after the first frame.
pub fn apply_cli_link() {
    let (Some(image), Some(home)) = (std::env::var_os("APPIMAGE"), std::env::var_os("HOME")) else {
        return;
    };
    // `~/.local/bin`: the XDG folder for user programs.
    if let Err(e) = link_cli(
        &Path::new(&home).join(".local/bin"),
        &image.to_string_lossy(),
    ) {
        log::warn!("AppImage nyxov command: {e}");
    }
}

#[cfg(target_os = "windows")]
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
#[cfg(target_os = "windows")]
const VALUE_NAME: &str = "Nyxov";
/// The 0.1.0 value, removed by `disable_legacy`.
#[cfg(target_os = "windows")]
const LEGACY_VALUE_NAME: &str = "Revry";

#[cfg(target_os = "windows")]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `nyxov-daemon.exe` itself: a GUI-subsystem binary, so no console window
/// opens at login (`nyxov.exe daemon` is a console program).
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
    delete_value(VALUE_NAME)
}

/// Remove the 0.1.0 Run value. A missing value is fine.
#[cfg(target_os = "windows")]
pub fn disable_legacy() -> std::io::Result<()> {
    delete_value(LEGACY_VALUE_NAME)
}

#[cfg(target_os = "windows")]
fn delete_value(value: &str) -> std::io::Result<()> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    };
    use windows::core::PCWSTR;

    let subkey = wide(RUN_KEY);
    let name = wide(value);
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
/// Remove the 0.1.0 Run value. Logs a failure.
pub fn apply_legacy() {
    if let Err(e) = disable_legacy() {
        log::warn!("old Revry autostart value: {e}");
    }
}

#[cfg(target_os = "windows")]
/// `TaskId` of the startup task in `packaging/windows/AppxManifest.xml`.
const STARTUP_TASK: &str = "NyxovRecorder";

#[cfg(target_os = "windows")]
/// The Store package cannot use the Run key: Windows gives it a private copy
/// of the registry.
fn apply_startup_task(enabled: bool) -> Result<(), String> {
    use windows::ApplicationModel::{StartupTask, StartupTaskState};
    let state = || {
        let task = StartupTask::GetAsync(&STARTUP_TASK.into())?.join()?;
        if enabled {
            return task.RequestEnableAsync()?.join();
        }
        task.Disable()?;
        Ok(StartupTaskState::Disabled)
    };
    // Off the window's thread: the wait would block its messages.
    let state: windows::core::Result<_> =
        std::thread::scope(|s| s.spawn(state).join()).map_err(|_| "startup task".to_string())?;
    match state.map_err(|e| e.to_string())? {
        StartupTaskState::DisabledByUser | StartupTaskState::DisabledByPolicy if enabled => {
            Err(nyxov_core::i18n::t("Turn on Nyxov in Windows Settings > Apps > Startup.").into())
        }
        _ => Ok(()),
    }
}

#[cfg(target_os = "windows")]
/// Set or remove the Run value, or switch the startup task of the Store
/// package. Logs a failure and returns it.
pub fn apply(enabled: bool) -> Result<(), String> {
    let res = if nyxov_core::store::folder().is_some() {
        apply_startup_task(enabled)
    } else {
        let res = if enabled { enable() } else { disable() };
        res.map_err(|e| e.to_string())
    };
    res.map_err(|e| {
        log::warn!("autostart entry: {e}");
        e
    })
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;

    #[test]
    fn exec_for_an_appimage_with_spaces() {
        let image = OsStr::new("/home/me/My Apps/Nyxov $1.AppImage");
        assert_eq!(
            exec_line(Some(image), Some(Path::new("/x/nyxov"))),
            "\"/home/me/My Apps/Nyxov \\\\$1.AppImage\" daemon"
        );
    }

    #[test]
    fn exec_without_an_appimage() {
        assert_eq!(
            exec_line(None, Some(Path::new("/usr/bin/nyxov"))),
            "\"/usr/bin/nyxov\" daemon"
        );
        assert_eq!(exec_line(None, None), "nyxov daemon");
    }

    #[test]
    fn quote_escapes_reserved_characters() {
        assert_eq!(quote(r#"a"b\c%d"#), r#""a\\"b\\\\c%%d""#);
        assert_eq!(quote("a\nExec=x\rb"), r#""a\nExec=x\rb""#);
    }

    #[test]
    fn reconcile_writes_rewrites_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("autostart").join(FILE_NAME);
        // The first write of the drop-in asks for a reload, a rewrite of
        // the entry alone does not.
        assert!(reconcile(dir.path(), true, "\"/a\" daemon").unwrap());
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("Exec=\"/a\" daemon\n"), "{text}");
        assert!(text.contains("NoDisplay=true") && text.contains("Icon=nyxov"));
        assert!(!reconcile(dir.path(), true, "\"/b\" daemon").unwrap());
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("Exec=\"/b\" daemon")
        );
        let drop_in = dir.path().join(DROP_IN);
        assert!(
            std::fs::read_to_string(&drop_in)
                .unwrap()
                .contains("[Service]\nKillMode=process\n")
        );
        assert!(!reconcile(dir.path(), false, "").unwrap());
        assert!(!file.exists() && !drop_in.exists());
        // Removing a missing file is fine.
        reconcile(dir.path(), false, "").unwrap();
        assert!(reconcile(dir.path(), true, "\"/b\" daemon").unwrap());
    }

    #[test]
    fn install_launcher_writes_the_entry_and_the_icon() {
        let data = tempfile::tempdir().unwrap();
        let appdir = tempfile::tempdir().unwrap();
        let icon = "usr/share/icons/hicolor/256x256/apps/nyxov.png";
        std::fs::create_dir_all(appdir.path().join(icon).parent().unwrap()).unwrap();
        std::fs::write(appdir.path().join(icon), b"png").unwrap();
        assert!(install_launcher(data.path(), "/a b/Nyxov.AppImage", appdir.path()).unwrap());
        // The same file again: nothing to write.
        assert!(!install_launcher(data.path(), "/a b/Nyxov.AppImage", appdir.path()).unwrap());
        let text = std::fs::read_to_string(
            data.path()
                .join("applications/io.github.spizganed.Nyxov.desktop"),
        )
        .unwrap();
        assert!(text.contains("Exec=\"/a b/Nyxov.AppImage\"\n"), "{text}");
        assert!(text.contains("TryExec=/a b/Nyxov.AppImage\n"), "{text}");
        let copied = data.path().join("icons/hicolor/256x256/apps/nyxov.png");
        assert_eq!(std::fs::read(copied).unwrap(), b"png");
    }

    #[test]
    fn remove_files_takes_what_the_appimage_wrote() {
        let (config, data, bin) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let appdir = tempfile::tempdir().unwrap();
        let icon = "usr/share/icons/hicolor/256x256/apps/nyxov.png";
        std::fs::create_dir_all(appdir.path().join(icon).parent().unwrap()).unwrap();
        std::fs::write(appdir.path().join(icon), b"png").unwrap();
        let image = Path::new("/a/Nyxov.AppImage");
        reconcile(config.path(), true, "\"/a/Nyxov.AppImage\" daemon").unwrap();
        install_launcher(data.path(), "/a/Nyxov.AppImage", appdir.path()).unwrap();
        link_cli(bin.path(), "/a/Nyxov.AppImage").unwrap();
        remove_files(config.path(), data.path(), bin.path(), image).unwrap();
        assert!(!config.path().join("autostart").join(FILE_NAME).exists());
        assert!(!config.path().join(DROP_IN).exists());
        assert!(
            !data
                .path()
                .join("applications/io.github.spizganed.Nyxov.desktop")
                .exists()
        );
        assert!(
            !data
                .path()
                .join("icons/hicolor/256x256/apps/nyxov.png")
                .exists()
        );
        assert!(std::fs::symlink_metadata(bin.path().join("nyxov")).is_err());
        // Nothing left to remove is fine, and a foreign `nyxov` stays.
        std::fs::write(bin.path().join("nyxov"), b"bin").unwrap();
        remove_files(config.path(), data.path(), bin.path(), image).unwrap();
        assert_eq!(std::fs::read(bin.path().join("nyxov")).unwrap(), b"bin");
    }

    #[test]
    fn link_cli_points_at_the_image_and_keeps_other_installs() {
        let bin = tempfile::tempdir().unwrap();
        let link = bin.path().join("nyxov");
        link_cli(bin.path(), "/a/Nyxov.AppImage").unwrap();
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("/a/Nyxov.AppImage")
        );
        // A moved AppImage moves the link.
        link_cli(bin.path(), "/b/Nyxov.AppImage").unwrap();
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("/b/Nyxov.AppImage")
        );
        // A link to the program of a tarball install stays.
        let tarball = tempfile::tempdir().unwrap();
        let program = tarball.path().join("nyxov");
        std::fs::write(&program, b"bin").unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&program, &link).unwrap();
        link_cli(bin.path(), "/a/Nyxov.AppImage").unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), program);
        // That install is gone: the AppImage takes the dead link.
        std::fs::remove_file(&program).unwrap();
        link_cli(bin.path(), "/a/Nyxov.AppImage").unwrap();
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("/a/Nyxov.AppImage")
        );
        // A real file stays.
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, b"bin").unwrap();
        link_cli(bin.path(), "/a/Nyxov.AppImage").unwrap();
        assert_eq!(std::fs::read(&link).unwrap(), b"bin");
    }

    #[test]
    fn remove_legacy_takes_the_old_files_and_keeps_foreign_ones() {
        let (config, data, bin) = (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        );
        let put = |root: &Path, rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        };
        let drop_in = "systemd/user/app-dev.revry.Revry.Daemon@autostart.service.d";
        put(config.path(), "autostart/dev.revry.Revry.Daemon.desktop");
        put(config.path(), &format!("{drop_in}/revry.conf"));
        put(data.path(), "applications/dev.revry.Revry.desktop");
        put(data.path(), "icons/hicolor/256x256/apps/revry.png");
        std::os::unix::fs::symlink("/a/Revry.AppImage", bin.path().join("revry")).unwrap();
        remove_legacy(config.path(), data.path(), bin.path()).unwrap();
        assert!(!config.path().join(drop_in).exists());
        assert!(
            !config
                .path()
                .join("autostart/dev.revry.Revry.Daemon.desktop")
                .exists()
        );
        assert!(
            !data
                .path()
                .join("applications/dev.revry.Revry.desktop")
                .exists()
        );
        assert!(std::fs::symlink_metadata(bin.path().join("revry")).is_err());
        // Done twice is fine; a foreign `revry` and a foreign drop-in stay.
        std::fs::write(bin.path().join("revry"), b"bin").unwrap();
        put(config.path(), &format!("{drop_in}/mine.conf"));
        remove_legacy(config.path(), data.path(), bin.path()).unwrap();
        assert!(bin.path().join("revry").exists());
        assert!(config.path().join(drop_in).join("mine.conf").exists());
    }
}
