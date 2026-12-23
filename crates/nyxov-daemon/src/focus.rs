//! The game of a clip: the app that had the focus for most of the clip's
//! time (a once-per-second [`FocusRing`], with the per-app audio of the
//! clip as the tie-break), for the clip folder (`organize_by_game`) and
//! the `game` tag.

use nyxov_audio::rules::clip_subjects;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::allowlist;
pub use nyxov_core::config::folder_name;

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

/// Asks for the focused window. It keeps what the next question needs, so
/// one question per second costs next to nothing during a game:
/// - Hyprland and sway: their IPC socket (the focused window and its
///   pid), so native Wayland windows count. Tried first.
/// - X11 and XWayland: `_NET_ACTIVE_WINDOW`, then `_NET_WM_PID` and the
///   process command line, else `WM_CLASS`. Under KWin Wayland this sees
///   XWayland windows, which covers Wine and Proton games. KWin has no
///   D-Bus call for the active window without a script, so a native
///   Wayland window gives `None`.
/// - Windows: the foreground window's process name from a Toolhelp
///   snapshot. No handle to the game process is opened.
///
/// Nyxov's own windows and the Windows shell give `None`.
#[derive(Default)]
pub struct Sampler {
    #[cfg(target_os = "linux")]
    x11: Option<X11Focus>,
    /// The last process and its name.
    #[cfg(target_os = "windows")]
    last: Option<(u32, String)>,
}

impl Sampler {
    /// The game of the focused window at this moment, as a friendly name
    /// (see [`game_name`]).
    pub fn game(&mut self) -> Option<String> {
        #[cfg(target_os = "linux")]
        let exe = compositor_active_app().or_else(|| self.x11_app());
        #[cfg(target_os = "windows")]
        let exe = self
            .win_app()
            .filter(|e| !e.eq_ignore_ascii_case("explorer.exe"));
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        let exe: Option<String> = None;
        exe.as_deref().and_then(game_name)
    }

    #[cfg(target_os = "linux")]
    fn x11_app(&mut self) -> Option<String> {
        if self.x11.is_none() {
            std::env::var_os("DISPLAY").filter(|v| !v.is_empty())?;
            self.x11 = X11Focus::connect();
        }
        match self.x11.as_ref()?.active_app() {
            Ok(app) => app,
            // The X server is gone or restarts: connect again next time.
            Err(_) => {
                self.x11 = None;
                None
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn win_app(&mut self) -> Option<String> {
        let pid = win_active_pid()?;
        if self.last.as_ref().is_none_or(|(p, _)| *p != pid) {
            self.last = win_exe(pid).map(|e| (pid, e));
        }
        self.last.as_ref().map(|(_, exe)| exe.clone())
    }
}

/// Most seconds of the game focus ring beyond the buffer length.
const RING_MARGIN: u64 = 60;

/// The app (a [`game_name`], `None` for no known app) that had the focus
/// at each second, for about the last buffer length. Bounded: the oldest
/// sample goes when it is full.
pub struct FocusRing {
    samples: VecDeque<(Instant, Option<Arc<str>>)>,
    cap: usize,
}

impl FocusRing {
    /// A ring for `span` of history plus a margin.
    pub fn new(span: Duration) -> Self {
        let cap = usize::try_from(span.as_secs() + RING_MARGIN).unwrap_or(usize::MAX);
        Self {
            samples: VecDeque::new(),
            cap,
        }
    }

    pub fn push(&mut self, at: Instant, app: Option<&str>) {
        let app = app.map(|a| match self.samples.back() {
            Some((_, Some(prev))) if **prev == *a => Arc::clone(prev),
            _ => Arc::from(a),
        });
        if self.samples.len() >= self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back((at, app));
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Samples per app in `[from, to]`, most first. Unknown apps are not
    /// counted.
    pub fn counts(&self, from: Instant, to: Instant) -> Vec<(String, u64)> {
        let mut out: Vec<(String, u64)> = Vec::new();
        for (_, app) in self.samples.iter().filter(|(t, _)| (from..=to).contains(t)) {
            let Some(app) = app else { continue };
            match out.iter_mut().find(|(a, _)| **a == **app) {
                Some((_, n)) => *n += 1,
                None => out.push((app.to_string(), 1)),
            }
        }
        out.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        out
    }
}

/// Lowercase letters and digits of a name, so `Elden Ring` and
/// `eldenring` are one app.
fn app_key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The app of a clip. `focus` is the focus samples per app in the clip's
/// time range, `audio` the audio per app track (any unit, bigger is
/// louder). The app with the most focus samples wins. With no samples,
/// or a tie at the top, the tied apps (without samples the ones of
/// [`clip_subjects`]) compete on audio, and a tie there is no winner. Nyxov itself never
/// wins.
pub fn clip_winner(focus: &[(String, u64)], audio: &[(String, u64)]) -> Option<String> {
    let ok = |a: &str| !a.is_empty() && !app_key(a).starts_with("nyxov");
    let focus: Vec<&(String, u64)> = focus.iter().filter(|(a, n)| ok(a) && *n > 0).collect();
    let top = focus.iter().map(|(_, n)| *n).max();
    let tied: Vec<&str> = focus
        .iter()
        .filter(|(_, n)| Some(*n) == top)
        .map(|(a, _)| a.as_str())
        .collect();
    if let [only] = tied[..] {
        return Some(only.to_string());
    }
    let loud = |a: &str| -> u64 {
        audio
            .iter()
            .filter(|(t, _)| app_key(t) == app_key(a))
            .map(|(_, n)| *n)
            .sum()
    };
    let pool: Vec<&str> = if tied.is_empty() {
        let heard = audio.iter().filter(|(a, n)| ok(a) && *n > 0);
        clip_subjects(heard.map(|(a, _)| a.as_str()).collect())
    } else {
        tied
    };
    let best = pool.iter().map(|a| loud(a)).max().filter(|&n| n > 0)?;
    let mut winners = pool.iter().filter(|a| loud(a) == best);
    let first = winners.next()?;
    // Two titles of one app are one winner.
    winners
        .all(|a| app_key(a) == app_key(first))
        .then(|| (*first).to_string())
}

/// A friendly game name for an executable path or name: the folder under
/// `steamapps/common/` for a Steam game, else the title-cased stem as for
/// the audio tracks (`eldenring.exe` gives `Eldenring`). `None` for an
/// empty name and for Nyxov itself.
pub fn game_name(exe: &str) -> Option<String> {
    let parts: Vec<&str> = exe.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let steam = parts.windows(4).find_map(|w| {
        (w[0].eq_ignore_ascii_case("steamapps") && w[1].eq_ignore_ascii_case("common"))
            .then(|| w[2].trim().to_string())
    });
    let name = steam
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| nyxov_audio::rules::clean_label(exe));
    let nyxov = name.to_ascii_lowercase().starts_with("nyxov");
    (!name.is_empty() && !nyxov).then_some(name)
}

/// The process of the foreground window.
#[cfg(target_os = "windows")]
fn win_active_pid() -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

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
    (pid != 0).then_some(pid)
}

/// The exe file name of process `pid`.
#[cfg(target_os = "windows")]
fn win_exe(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    struct Snap(HANDLE);
    impl Drop for Snap {
        fn drop(&mut self) {
            // SAFETY: valid snapshot handle from CreateToolhelp32Snapshot.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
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

/// A focused window as a compositor reports it.
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
struct Win {
    pid: Option<u32>,
    class: Option<String>,
}

#[cfg(target_os = "linux")]
impl Win {
    /// The executable of the window's process, else its class.
    fn app(&self) -> Option<String> {
        self.pid
            .filter(|&p| p > 0)
            .and_then(|p| proc_exe(Path::new("/proc"), p))
            .or_else(|| {
                self.class
                    .as_deref()
                    .and_then(|c| parse_wm_class(c.as_bytes()))
            })
    }
}

/// `hyprctl -j activewindow` JSON. `{}` (no window) gives `None`.
#[cfg(target_os = "linux")]
fn parse_hyprland(json: &str) -> Option<Win> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let pid = v["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
    let class = v["class"].as_str().map(str::to_string);
    (pid.is_some() || class.is_some()).then_some(Win { pid, class })
}

/// The focused leaf of a sway `get_tree` answer.
#[cfg(target_os = "linux")]
fn parse_sway(tree: &serde_json::Value) -> Option<Win> {
    if tree["focused"].as_bool() == Some(true) && tree["pid"].is_u64() {
        let class = tree["app_id"]
            .as_str()
            .or_else(|| tree["window_properties"]["class"].as_str())
            .map(str::to_string);
        let pid = tree["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
        return Some(Win { pid, class });
    }
    ["nodes", "floating_nodes"]
        .iter()
        .filter_map(|k| tree[*k].as_array())
        .flatten()
        .find_map(parse_sway)
}

/// The active app from Hyprland or sway over their IPC socket, when one
/// runs. A socket read only: no handle to any other process.
#[cfg(target_os = "linux")]
fn compositor_active_app() -> Option<String> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let timeout = Some(Duration::from_millis(500));
    let connect = |path: std::path::PathBuf| -> Option<UnixStream> {
        let s = UnixStream::connect(path).ok()?;
        s.set_read_timeout(timeout).ok()?;
        s.set_write_timeout(timeout).ok()?;
        Some(s)
    };
    if let (Some(sig), Some(run)) = (
        std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE"),
        std::env::var_os("XDG_RUNTIME_DIR"),
    ) {
        let mut s = connect(Path::new(&run).join("hypr").join(sig).join(".socket.sock"))?;
        s.write_all(b"j/activewindow").ok()?;
        let mut out = String::new();
        s.read_to_string(&mut out).ok()?;
        return parse_hyprland(&out)?.app();
    }
    let sock = std::env::var_os("SWAYSOCK")?;
    let mut s = connect(sock.into())?;
    // i3 IPC: "i3-ipc", payload length, message type (4 = GET_TREE).
    let mut msg = b"i3-ipc".to_vec();
    msg.extend(0u32.to_ne_bytes());
    msg.extend(4u32.to_ne_bytes());
    s.write_all(&msg).ok()?;
    let mut head = [0u8; 14];
    s.read_exact(&mut head).ok()?;
    let len = u32::from_ne_bytes(head[6..10].try_into().ok()?) as usize;
    if &head[..6] != b"i3-ipc" || len > 16 << 20 {
        return None;
    }
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    parse_sway(&serde_json::from_slice(&body).ok()?)?.app()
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

    /// The executable (or `WM_CLASS` instance) of the active window. An
    /// error: the connection does not work.
    fn active_app(&self) -> Result<Option<String>, x11rb::errors::ReplyError> {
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
            )?
            .reply()?;
        let Some(win) = reply
            .value32()
            .and_then(|mut it| it.next())
            .filter(|&w| w != 0)
        else {
            return Ok(None);
        };
        if let Ok(cookie) =
            self.conn
                .get_property(false, win, self.net_wm_pid, AtomEnum::CARDINAL, 0, 1)
            && let Ok(pid_reply) = cookie.reply()
            && let Some(pid) = pid_reply.value32().and_then(|mut it| it.next())
            && let Some(exe) = proc_exe(Path::new("/proc"), pid)
        {
            return Ok(Some(exe));
        }
        if let Ok(cookie) =
            self.conn
                .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)
            && let Ok(class_reply) = cookie.reply()
        {
            return Ok(parse_wm_class(&class_reply.value));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(v: &[(&str, u64)]) -> Vec<(String, u64)> {
        v.iter().map(|(a, n)| ((*a).to_string(), *n)).collect()
    }

    #[test]
    fn winner_is_the_most_focused_app() {
        let w = clip_winner(&c(&[("Cs2", 20), ("Firefox", 10)]), &c(&[("Firefox", 99)]));
        assert_eq!(w.as_deref(), Some("Cs2"));
    }

    #[test]
    fn winner_ignores_nyxov_and_empty() {
        let w = clip_winner(&c(&[("Nyxov", 50), ("", 40), ("Cs2", 2)]), &[]);
        assert_eq!(w.as_deref(), Some("Cs2"));
        assert_eq!(
            clip_winner(&c(&[("Nyxov", 5)]), &c(&[("Nyxov UI", 9)])),
            None
        );
    }

    #[test]
    fn tie_goes_to_audio_among_the_tied_apps() {
        let focus = c(&[("Cs2", 5), ("Firefox", 5), ("Code", 1)]);
        let audio = c(&[("Code", 900), ("Firefox", 10), ("Cs2", 30), ("Mic", 1)]);
        assert_eq!(clip_winner(&focus, &audio).as_deref(), Some("Cs2"));
        // Names match without case and spaces.
        let audio = c(&[("cs 2", 30)]);
        assert_eq!(clip_winner(&focus, &audio).as_deref(), Some("Cs2"));
    }

    #[test]
    fn no_focus_uses_audio_and_a_tie_is_none() {
        let audio = c(&[("Eldenring", 40), ("Spotify", 10)]);
        assert_eq!(clip_winner(&[], &audio).as_deref(), Some("Eldenring"));
        // Music in the background is louder than the game, or alone.
        let audio = c(&[("Eldenring", 4), ("Spotify", 90)]);
        assert_eq!(clip_winner(&[], &audio).as_deref(), Some("Eldenring"));
        assert_eq!(clip_winner(&[], &c(&[("Spotifast", 90)])), None);
        assert_eq!(clip_winner(&[], &c(&[("A", 5), ("B", 5)])), None);
        assert_eq!(clip_winner(&[], &[]), None);
        assert_eq!(clip_winner(&c(&[("A", 3), ("B", 3)]), &[]), None);
    }

    #[test]
    fn ring_is_bounded_and_counts_a_range() {
        let t0 = Instant::now();
        let mut r = FocusRing::new(Duration::from_secs(10));
        assert!(r.is_empty());
        for i in 0..1000u64 {
            r.push(t0 + Duration::from_secs(i), (i % 4 != 0).then_some("Cs2"));
        }
        assert_eq!(r.len(), 70);
        let n = r.counts(t0 + Duration::from_secs(990), t0 + Duration::from_secs(999));
        assert_eq!(n, vec![("Cs2".to_string(), 8)]);
        assert!(r.counts(t0, t0 + Duration::from_secs(5)).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_compositor_answers() {
        let h = parse_hyprland(r#"{"class":"steam_app_730","pid":4242,"title":"x"}"#).unwrap();
        assert_eq!(h.pid, Some(4242));
        assert_eq!(h.class.as_deref(), Some("steam_app_730"));
        assert!(parse_hyprland("{}").is_none());
        assert!(parse_hyprland("").is_none());
        let tree: serde_json::Value = serde_json::from_str(
            r#"{"focused":false,"nodes":[{"focused":false,"nodes":[
                {"focused":true,"pid":77,"app_id":"foot","nodes":[]}]}]}"#,
        )
        .unwrap();
        let w = parse_sway(&tree).unwrap();
        assert_eq!((w.pid, w.class.as_deref()), (Some(77), Some("foot")));
        let x11: serde_json::Value =
            serde_json::from_str(r#"{"focused":true,"pid":9,"window_properties":{"class":"Cs2"}}"#)
                .unwrap();
        assert_eq!(parse_sway(&x11).unwrap().class.as_deref(), Some("Cs2"));
        assert!(parse_sway(&serde_json::json!({"focused":false,"nodes":[]})).is_none());
    }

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
        assert_eq!(game_name("/usr/bin/nyxov-ui"), None);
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
