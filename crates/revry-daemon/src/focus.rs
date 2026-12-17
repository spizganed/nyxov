//! The game of a clip: the focused window's app at save time, for
//! per-game clip folders (`organize_by_game`).

use std::path::Path;

use crate::allowlist;

/// Normalize an app or binary name for audio routing rules.
pub fn normalize_app_name(name: &str) -> String {
    let base = name
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    base.strip_suffix(".exe")
        .map(str::to_string)
        .unwrap_or(base)
}

/// First NUL-separated string of an X11 `WM_CLASS` property (instance name).
pub fn parse_wm_class(bytes: &[u8]) -> Option<String> {
    let first = bytes.split(|&b| b == 0).next()?;
    let name = normalize_app_name(&String::from_utf8_lossy(first));
    (!name.is_empty()).then_some(name)
}

/// The executable of `pid` under `proc_root` (normally `/proc`): the
/// first `cmdline` argument (a full path for most games, the Windows path
/// for Wine and Proton games), else `comm`. `/proc/<pid>/exe` is not
/// read: it needs ptrace access to the game.
pub fn proc_exe(proc_root: &Path, pid: u32) -> Option<String> {
    let dir = proc_root.join(pid.to_string());
    if let Ok(cmd) = std::fs::read(dir.join("cmdline"))
        && let Some(arg0) = cmd.split(|&b| b == 0).next().filter(|a| !a.is_empty())
    {
        return Some(String::from_utf8_lossy(arg0).into_owned());
    }
    let comm = std::fs::read_to_string(dir.join("comm")).ok()?;
    Some(comm.trim().to_string()).filter(|c| !c.is_empty())
}

/// First allowlist entry matching any running process name.
pub fn running_allowlist_app<'a>(
    apps: &[String],
    names: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    if apps.is_empty() {
        return None;
    }
    let names: Vec<&str> = names.into_iter().collect();
    apps.iter().find_map(|app| {
        names
            .iter()
            .any(|n| allowlist::name_matches(app, n))
            .then(|| normalize_app_name(app))
            .filter(|s| !s.is_empty())
    })
}

/// The game of the focused window at this moment, as a friendly name
/// (see [`game_name`]). One cheap query, made at save time:
/// - X11 and XWayland: `_NET_ACTIVE_WINDOW`, then `_NET_WM_PID` and the
///   process command line, else `WM_CLASS`. Under KWin Wayland this sees
///   XWayland windows, which covers Wine and Proton games. KWin has no
///   D-Bus call for the active window without a script, so a native
///   Wayland window gives `None`.
/// - Windows: the foreground window's process name from a Toolhelp
///   snapshot. No handle to the game process is opened.
///
/// Revry's own windows and the Windows shell give `None`.
pub fn focused_game() -> Option<String> {
    #[cfg(target_os = "linux")]
    let exe = std::env::var_os("DISPLAY")
        .filter(|v| !v.is_empty())
        .and_then(|_| X11Focus::connect())
        .and_then(|x| x.active_app());
    #[cfg(target_os = "windows")]
    let exe = win_active_exe().filter(|e| !e.eq_ignore_ascii_case("explorer.exe"));
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let exe: Option<String> = None;
    exe.as_deref().and_then(game_name)
}

/// A friendly game name for an executable path or name: the folder under
/// `steamapps/common/` for a Steam game, else the title-cased stem as for
/// the audio tracks (`eldenring.exe` gives `Eldenring`). `None` for an
/// empty name and for Revry itself.
pub fn game_name(exe: &str) -> Option<String> {
    let parts: Vec<&str> = exe.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let steam = parts.windows(4).find_map(|w| {
        (w[0].eq_ignore_ascii_case("steamapps") && w[1].eq_ignore_ascii_case("common"))
            .then(|| w[2].trim().to_string())
    });
    let name = steam
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| revry_audio::rules::clean_label(exe));
    let revry = name.to_ascii_lowercase().starts_with("revry");
    (!name.is_empty() && !revry).then_some(name)
}

/// `name` as a folder name that is valid on Windows and Linux: characters
/// that Windows forbids become spaces, leading dots and trailing dots and
/// spaces go, a reserved device name (`CON`, `COM1`, ...) gets a `_`, and
/// the length is capped. An empty result is `Desktop`.
pub fn folder_name(name: &str) -> String {
    const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let joined: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(64)
        .collect();
    let mut out = joined
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .trim()
        .to_string();
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = |p: &str| {
        stem.strip_prefix(p)
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    if RESERVED.contains(&stem.as_str()) || device("COM") || device("LPT") {
        out.insert(stem.len(), '_');
    }
    if out.is_empty() {
        "Desktop".into()
    } else {
        out
    }
}

/// The exe file name of the foreground window's process.
#[cfg(target_os = "windows")]
fn win_active_exe() -> Option<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    struct Snap(HANDLE);
    impl Drop for Snap {
        fn drop(&mut self) {
            // SAFETY: valid snapshot handle from CreateToolhelp32Snapshot.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    // SAFETY: GetForegroundWindow has no preconditions.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    // SAFETY: hwnd is non-null and pid points to a stack u32.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }

    // SAFETY: TH32CS_SNAPPROCESS with pid 0 snapshots all processes without OpenProcess.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
    let snap = Snap(handle);
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: entry.dwSize is initialized and snap.0 is valid.
    if unsafe { Process32FirstW(snap.0, &mut entry) }.is_ok() {
        loop {
            if entry.th32ProcessID == pid {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
                return (!exe.is_empty()).then_some(exe);
            }
            // SAFETY: snap.0 and entry are valid.
            if unsafe { Process32NextW(snap.0, &mut entry) }.is_err() {
                break;
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
struct X11Focus {
    conn: x11rb::rust_connection::RustConnection,
    root: u32,
    net_active_window: u32,
    net_wm_pid: u32,
}

#[cfg(target_os = "linux")]
impl X11Focus {
    fn connect() -> Option<Self> {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::ConnectionExt;

        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        let net_active_window = conn
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let net_wm_pid = conn
            .intern_atom(false, b"_NET_WM_PID")
            .ok()?
            .reply()
            .ok()?
            .atom;
        Some(Self {
            conn,
            root,
            net_active_window,
            net_wm_pid,
        })
    }

    /// The executable (or `WM_CLASS` instance) of the active window.
    fn active_app(&self) -> Option<String> {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};

        let reply = self
            .conn
            .get_property(
                false,
                self.root,
                self.net_active_window,
                AtomEnum::WINDOW,
                0,
                1,
            )
            .ok()?
            .reply()
            .ok()?;
        let win = reply
            .value32()
            .and_then(|mut it| it.next())
            .filter(|&w| w != 0)?;
        if let Ok(cookie) =
            self.conn
                .get_property(false, win, self.net_wm_pid, AtomEnum::CARDINAL, 0, 1)
            && let Ok(pid_reply) = cookie.reply()
            && let Some(pid) = pid_reply.value32().and_then(|mut it| it.next())
            && let Some(exe) = proc_exe(Path::new("/proc"), pid)
        {
            return Some(exe);
        }
        if let Ok(cookie) =
            self.conn
                .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)
            && let Ok(class_reply) = cookie.reply()
        {
            return parse_wm_class(&class_reply.value);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_paths_and_exe() {
        assert_eq!(normalize_app_name("CS2"), "cs2");
        assert_eq!(normalize_app_name("/usr/bin/cs2"), "cs2");
        assert_eq!(
            normalize_app_name(r"C:\Games\EldenRing\EldenRing.EXE"),
            "eldenring"
        );
        assert_eq!(normalize_app_name("  "), "");
    }

    #[test]
    fn parses_wm_class_instance() {
        assert_eq!(
            parse_wm_class(b"cs2\0Counter-Strike 2\0"),
            Some("cs2".into())
        );
        assert_eq!(parse_wm_class(b"\0Class\0"), None);
        assert_eq!(parse_wm_class(b""), None);
    }

    #[test]
    fn reads_proc_exe_for_native_and_wine() {
        let tmp = tempfile::tempdir().unwrap();
        let native = tmp.path().join("100");
        std::fs::create_dir(&native).unwrap();
        std::fs::write(native.join("comm"), "cs2\n").unwrap();
        std::fs::write(native.join("cmdline"), b"/opt/cs2/cs2\0-vulkan\0").unwrap();
        assert_eq!(proc_exe(tmp.path(), 100), Some("/opt/cs2/cs2".into()));

        let wine = tmp.path().join("200");
        std::fs::create_dir(&wine).unwrap();
        std::fs::write(wine.join("comm"), "wine64-preload\n").unwrap();
        std::fs::write(
            wine.join("cmdline"),
            b"C:\\Games\\EldenRing\\eldenring.exe\0",
        )
        .unwrap();
        assert_eq!(
            proc_exe(tmp.path(), 200).as_deref().and_then(game_name),
            Some("Eldenring".into())
        );
        // No command line (a kernel thread or a zombie): `comm`.
        let bare = tmp.path().join("300");
        std::fs::create_dir(&bare).unwrap();
        std::fs::write(bare.join("comm"), "hl2_linux\n").unwrap();
        std::fs::write(bare.join("cmdline"), b"").unwrap();
        assert_eq!(proc_exe(tmp.path(), 300), Some("hl2_linux".into()));
        assert_eq!(proc_exe(tmp.path(), 400), None);
    }

    #[test]
    fn exe_maps_to_a_game_name() {
        // A Steam game: the folder under steamapps/common, on Linux and
        // as a Proton (Windows) path.
        assert_eq!(
            game_name(
                "/home/u/.local/share/Steam/steamapps/common/Counter-Strike Global Offensive/game/bin/linuxsteamrt64/cs2"
            ),
            Some("Counter-Strike Global Offensive".into())
        );
        assert_eq!(
            game_name(r"Z:\home\u\.steam\steam\SteamApps\common\ELDEN RING\Game\eldenring.exe"),
            Some("ELDEN RING".into())
        );
        assert_eq!(
            game_name(
                r"C:\Program Files (x86)\Steam\steamapps\common\dota 2 beta\game\bin\win64\dota2.exe"
            ),
            Some("dota 2 beta".into())
        );
        // Else the stem, title-cased like the audio track labels.
        assert_eq!(game_name("eldenring.exe"), Some("Eldenring".into()));
        assert_eq!(game_name("/usr/bin/firefox"), Some("Firefox".into()));
        assert_eq!(game_name("RocketLeague.exe"), Some("RocketLeague".into()));
        assert_eq!(game_name("cs2"), Some("cs2".into()));
        // A path that only ends in steamapps/common is no game folder.
        assert_eq!(game_name("/data/steamapps/common/x"), Some("X".into()));
        assert_eq!(game_name("/usr/bin/revry-ui"), None);
        assert_eq!(game_name(""), None);
    }

    #[test]
    fn folder_names_are_valid_everywhere() {
        assert_eq!(folder_name("ELDEN RING"), "ELDEN RING");
        assert_eq!(
            folder_name("Half-Life 2: Episode One"),
            "Half-Life 2 Episode One"
        );
        assert_eq!(folder_name(r#"a<b>c"d/e\f|g?h*i"#), "a b c d e f g h i");
        assert_eq!(folder_name("Tab\there\n"), "Tab here");
        assert_eq!(folder_name("Game..."), "Game");
        assert_eq!(folder_name("Game. . "), "Game");
        assert_eq!(folder_name(".hidden"), "hidden");
        assert_eq!(folder_name(".."), "Desktop");
        assert_eq!(folder_name(""), "Desktop");
        assert_eq!(folder_name("???"), "Desktop");
        assert_eq!(folder_name("con"), "con_");
        assert_eq!(folder_name("NUL.txt"), "NUL_.txt");
        assert_eq!(folder_name("COM1"), "COM1_");
        assert_eq!(folder_name("lpt9"), "lpt9_");
        assert_eq!(folder_name("COM10"), "COM10");
        assert_eq!(folder_name("Console"), "Console");
        assert_eq!(folder_name(&"x".repeat(200)).len(), 64);
        assert_eq!(folder_name("Pokémon"), "Pokémon");
    }

    #[test]
    fn picks_running_allowlist_app() {
        let apps = vec!["dota2".into(), "EldenRing.exe".into()];
        assert_eq!(
            running_allowlist_app(&apps, ["bash", "eldenring.exe"]),
            Some("eldenring".into())
        );
        assert_eq!(running_allowlist_app(&apps, ["bash", "steam"]), None);
        assert_eq!(running_allowlist_app(&[], ["cs2"]), None);
    }
}
