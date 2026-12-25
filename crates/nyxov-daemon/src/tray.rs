//! System tray (StatusNotifierItem through `ksni` on Linux).
//!
//! The tray runs on its own thread: the menu items are not `Send`.
//! Without a D-Bus session or a tray host it logs one line and stops.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nyxov_core::ipc::StatusInfo;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use nyxov_core::i18n::{current, set_language, t, tf, ui_icon_tint, ui_language};

use crate::Daemon;

/// The idle and the recording icon in one size.
type Pair = (u32, &'static [u8], &'static [u8]);

macro_rules! icons {
    ($($px:literal),*) => {
        [$((
            $px,
            include_bytes!(concat!("../../../assets/icons/tray/nyxov-tray-", $px, ".png")),
            include_bytes!(concat!("../../../assets/icons/tray/nyxov-tray-rec-", $px, ".png")),
        )),*]
    };
}
/// Windows shows 16 px times the display scale.
#[cfg(windows)]
const ICONS: [Pair; 8] = icons!(16, 20, 24, 28, 32, 40, 48, 64);
/// The desktop scales the picture down to its panel.
#[cfg(not(windows))]
const ICONS: [Pair; 1] = icons!(64);

/// The icons for `px` pixels: the same size, else the next bigger one.
fn icons_for(px: u32) -> Pair {
    let fits = ICONS.into_iter().find(|i| i.0 >= px);
    fits.unwrap_or(ICONS[ICONS.len() - 1])
}

/// Makes this thread see real pixels, so the menu is sharp too, and gives the
/// size of a tray icon.
#[cfg(windows)]
fn tray_px() -> u32 {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetSystemMetricsForDpi,
        SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON;
    // SAFETY: the calls take plain values. The thread has no window yet.
    let px = unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem())
    };
    u32::try_from(px).unwrap_or(16)
}

#[cfg(not(windows))]
fn tray_px() -> u32 {
    0
}

/// The status line of the menu.
pub fn status_line(s: &StatusInfo) -> String {
    let n = &s.buffer_seconds;
    if s.paused {
        tf("Paused: last {0} s kept", &[n])
    } else if s.halted {
        tf("Stopped (no screen share): last {0} s kept", &[n])
    } else if s.buffering {
        tf("Recording: last {0} s kept", &[n])
    } else {
        tf("Waiting: last {0} s kept", &[n])
    }
}

/// The full recording item of the menu.
pub fn record_line(s: &StatusInfo) -> String {
    if s.recording {
        let (m, sec) = (s.recording_seconds / 60, s.recording_seconds % 60);
        let elapsed = format!("{m}:{sec:02}");
        format!("■  {}", tf("Stop full recording ({0})", &[&elapsed]))
    } else {
        format!("◉  {}", t("Start full recording"))
    }
}

/// The RGBA pixels, width and height of a PNG.
fn decode_rgba(png_bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        _ => return None,
    };
    Some((rgba, info.width, info.height))
}

fn decode_icon(png_bytes: &[u8]) -> Option<Icon> {
    let (rgba, w, h) = decode_rgba(png_bytes)?;
    Icon::from_rgba(rgba, w, h).ok()
}

/// The buffering icon: the monochrome `R` mask in `tint` (`0xRRGGBB`, the
/// accent of the UI), or the stock red icon when the UI turned the tint off.
fn rec_icon((_, idle, rec): Pair, tint: Option<u32>) -> Option<Icon> {
    let Some(rgb) = tint else {
        return decode_icon(rec);
    };
    let (mut rgba, w, h) = decode_rgba(idle)?;
    let [_, r, g, b] = rgb.to_be_bytes();
    for px in rgba.as_chunks_mut::<4>().0 {
        px[..3].copy_from_slice(&[r, g, b]);
    }
    Icon::from_rgba(rgba, w, h).ok()
}

/// Start the tray thread.
pub fn spawn(daemon: &Arc<Daemon>) {
    let d = Arc::clone(daemon);
    let r = std::thread::Builder::new()
        .name("nyxov-tray".into())
        .spawn(move || run(&d));
    if let Err(e) = r {
        log::warn!("tray: thread: {e}");
    }
}

/// The Wayland activation token of the tray event that runs now, so the UI
/// may take the focus. Only valid inside a tray or menu event handler.
fn activation_token() -> Option<String> {
    #[cfg(target_os = "linux")]
    return ksni::current_xdg_activation_token();
    #[cfg(not(target_os = "linux"))]
    None
}

/// The UI binary next to this one, else the name for a `PATH` lookup.
fn ui_program() -> std::path::PathBuf {
    #[cfg(windows)]
    const UI_BIN: &str = "nyxov-ui.exe";
    #[cfg(not(windows))]
    const UI_BIN: &str = "nyxov-ui";

    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(UI_BIN)))
        .filter(|p| p.exists());
    sibling.unwrap_or_else(|| UI_BIN.into())
}

fn spawn_ui(token: Option<String>) {
    let program = ui_program();
    let unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    log::info!(
        "startup: tray spawns nyxov-ui at unix {unix_ms} ms (activation token: {})",
        token.is_some()
    );
    let what = program.display().to_string();
    let mut cmd = Command::new(&program);
    // Never the used token of the app that started this daemon.
    cmd.env_remove("XDG_ACTIVATION_TOKEN");
    #[cfg(target_os = "linux")]
    nyxov_core::egl_vendor::clean(&mut cmd);
    if let Some(token) = token {
        cmd.env("XDG_ACTIVATION_TOKEN", token);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            let r = std::thread::Builder::new()
                .name("nyxov-reap".into())
                .spawn(move || {
                    drop(child.wait());
                    prefetch(&program);
                });
            if let Err(e) = r {
                log::warn!("tray: cannot wait for {what}: {e}");
            }
        }
        Err(e) => log::warn!("tray: cannot start {what}: {e}"),
    }
}

/// Read the UI binary into the OS page cache, so the next open does not page
/// it in from disk. Runs at the start and when the UI exits to the tray.
/// Holds no memory after.
/// Real reads: Linux cuts one `POSIX_FADV_WILLNEED` call to a small part.
fn prefetch(program: &Path) {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(program) else {
        return;
    };
    let t = Instant::now();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    while let Ok(n) = file.read(&mut buf) {
        if n == 0 {
            break;
        }
        total += n as u64;
        std::thread::sleep(Duration::from_millis(2));
    }
    log::info!(
        "tray: prefetched {total} bytes in {} ms",
        t.elapsed().as_millis()
    );
}

/// Start `cmd` and wait for it on a detached thread, so the ended child
/// does not stay as a zombie.
fn spawn_reaped(mut cmd: Command, what: &str) {
    match cmd.spawn() {
        Ok(mut child) => {
            let r = std::thread::Builder::new()
                .name("nyxov-reap".into())
                .spawn(move || drop(child.wait()));
            if let Err(e) = r {
                log::warn!("tray: cannot wait for {what}: {e}");
            }
        }
        Err(e) => log::warn!("tray: cannot start {what}: {e}"),
    }
}

fn open_folder(dir: &Path) {
    if let Err(e) = std::fs::create_dir_all(dir) {
        log::warn!("tray: cannot create {}: {e}", dir.display());
        return;
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("explorer.exe");
        cmd.arg(dir);
        spawn_reaped(cmd, "explorer.exe");
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(dir);
        #[cfg(target_os = "linux")]
        nyxov_core::egl_vendor::clean(&mut cmd);
        spawn_reaped(cmd, "xdg-open");
    }
}

/// The longest wait for a menu event. On Windows the loop must see the stop
/// of the daemon in time, or the icon stays behind.
const WAIT: Duration = Duration::from_millis(if cfg!(windows) { 200 } else { 1_000 });

type Events = crossbeam_channel::Receiver<(MenuEvent, Option<String>)>;

/// The next menu event within `wait`.
#[cfg(not(windows))]
fn next_event(events: &Events, wait: Duration) -> Option<(MenuEvent, Option<String>)> {
    events.recv_timeout(wait).ok()
}

/// The next menu event within `wait`. The messages of the icon arrive at
/// this thread and make the events, so it sleeps until there is one.
#[cfg(windows)]
fn next_event(events: &Events, wait: Duration) -> Option<(MenuEvent, Option<String>)> {
    use windows::Win32::UI::WindowsAndMessaging::{
        MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
    };
    if let Ok(e) = events.try_recv() {
        return Some(e);
    }
    let ms = wait.as_millis() as u32;
    // SAFETY: no handles, only the message queue of this thread.
    unsafe { MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
    pump_win32_messages();
    events.try_recv().ok()
}

fn ui_mtime() -> Option<std::time::SystemTime> {
    std::fs::metadata(nyxov_core::config::ui_path())
        .and_then(|m| m.modified())
        .ok()
}

fn run(daemon: &Arc<Daemon>) {
    set_language(ui_language());
    let mut ui_stamp = ui_mtime();
    let mut lang = current();
    let mut tint = ui_icon_tint();
    let ui = MenuItem::new(tf("↗  {0}", &[&t("Open Nyxov")]), true, None);
    let status = MenuItem::new(t("Starting"), false, None);
    let save = MenuItem::new(tf("●  {0}", &[&t("Save clip")]), true, None);
    let pause = MenuItem::new(tf("‖  {0}", &[&t("Stop recording")]), true, None);
    let record = MenuItem::new(format!("◉  {}", t("Start full recording")), true, None);
    let folder = MenuItem::new(tf("›  {0}", &[&t("Open clip folder")]), true, None);
    let quit = MenuItem::new(tf("✕  {0}", &[&t("Quit")]), true, None);
    let menu = Menu::new();
    let sep = PredefinedMenuItem::separator();
    let sep2 = PredefinedMenuItem::separator();
    if let Err(e) = menu.append_items(&[
        &ui, &status, &sep, &save, &pause, &record, &sep2, &folder, &quit,
    ]) {
        log::warn!("tray: menu: {e}");
        return;
    }
    let icons = icons_for(tray_px());
    let (idle, mut rec) = (decode_icon(icons.1), rec_icon(icons, tint));
    let mut builder = TrayIconBuilder::new()
        .with_id("nyxov")
        .with_title("Nyxov")
        .with_tooltip(t("Nyxov replay buffer"))
        .with_menu(Box::new(menu))
        // A left click opens the app; the menu is on the right click.
        .with_menu_on_left_click(false);
    if let Some(i) = idle.clone() {
        builder = builder.with_icon(i);
    }
    // Runs on the thread of the tray library, so a click does not wait for
    // the loop below. Linux reports the left click on release only; Windows
    // reports the press and the release.
    TrayIconEvent::set_event_handler(Some(|ev| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = ev
        {
            spawn_ui(activation_token());
        }
    }));
    // The token exists only inside the handler, so it travels with the event.
    let (menu_tx, events) = crossbeam_channel::unbounded();
    MenuEvent::set_event_handler(Some(Arc::new(move |ev| {
        let _ = menu_tx.send((ev, activation_token()));
    })));
    let tray = match builder.build() {
        Ok(t) => t,
        Err(e) => {
            log::warn!("tray: not available ({e}); use `nyxov status` and `nyxov clip`");
            return;
        }
    };
    #[cfg(windows)]
    TRAY_WINDOW.store(tray.window_handle() as isize, Ordering::Relaxed);
    log::info!("tray: ready");
    std::thread::spawn(|| prefetch(&ui_program()));
    let mut last: Option<StatusInfo> = None;
    let mut next_update = Instant::now();
    while !daemon.stop_flag().load(Ordering::Relaxed) {
        let wait = next_update.saturating_duration_since(Instant::now());
        if let Some((ev, token)) = next_event(&events, wait.min(WAIT)) {
            let id = ev.id();
            if id == save.id() {
                let d = Arc::clone(daemon);
                std::thread::spawn(move || {
                    if let Err(e) = d.clip() {
                        log::warn!("tray clip: {e}");
                        d.cue_error(&e);
                    }
                });
            } else if id == pause.id() {
                let d = Arc::clone(daemon);
                std::thread::spawn(move || d.toggle_paused());
                next_update = Instant::now();
            } else if id == record.id() {
                let d = Arc::clone(daemon);
                std::thread::spawn(move || {
                    if let Err(e) = d.toggle_recording() {
                        log::warn!("tray record: {e}");
                        d.warn_not_recording(e);
                    }
                });
                next_update = Instant::now();
            } else if id == ui.id() {
                spawn_ui(token);
            } else if id == folder.id() {
                open_folder(&daemon.save_dir());
            } else if id == quit.id() {
                close_ui();
                daemon.request_stop();
            }
        }
        if Instant::now() >= next_update {
            next_update = Instant::now() + Duration::from_secs(1);
            let s = daemon.status();
            let stamp = ui_mtime();
            if stamp != ui_stamp {
                ui_stamp = stamp;
                set_language(ui_language());
                let new_tint = ui_icon_tint();
                if new_tint != tint {
                    tint = new_tint;
                    rec = rec_icon(icons, tint);
                    // Draw the icon again below.
                    last = None;
                }
            }
            if current() != lang {
                lang = current();
                ui.set_text(tf("↗  {0}", &[&t("Open Nyxov")]));
                save.set_text(tf("●  {0}", &[&t("Save clip")]));
                folder.set_text(tf("›  {0}", &[&t("Open clip folder")]));
                quit.set_text(tf("✕  {0}", &[&t("Quit")]));
                last = None;
            }
            if last.as_ref() != Some(&s) {
                status.set_text(status_line(&s));
                record.set_text(record_line(&s));
                pause.set_text(if s.paused || s.halted {
                    tf("▶  {0}", &[&t("Start recording")])
                } else {
                    tf("‖  {0}", &[&t("Stop recording")])
                });
                if last.as_ref().is_none_or(|l| l.buffering != s.buffering) {
                    let icon = if s.buffering { &rec } else { &idle };
                    let _ = tray.set_icon(icon.clone());
                }
                let tip = health_tooltip(&s);
                let _ = tray.set_tooltip(Some(tip));
                last = Some(s);
            }
        }
    }
    #[cfg(windows)]
    TRAY_WINDOW.store(0, Ordering::Relaxed);
}

/// The handle of the window behind the tray icon, 0 without an icon.
#[cfg(windows)]
static TRAY_WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Show a notification on the tray icon. Windows 10 and 11 show it as a
/// toast. Silent: the cues have their own sounds. Callable from any thread;
/// without a tray icon it gives a log line.
#[cfg(windows)]
pub(crate) fn balloon(title: &str, body: &str, warning: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::{
        NIF_INFO, NIIF_INFO, NIIF_NOSOUND, NIIF_WARNING, NIM_MODIFY, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };

    let window = TRAY_WINDOW.load(Ordering::Relaxed);
    let icon = if warning { NIIF_WARNING } else { NIIF_INFO };
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: HWND(window as *mut _),
        uFlags: NIF_INFO,
        dwInfoFlags: icon | NIIF_NOSOUND,
        ..Default::default()
    };
    put_wide(&mut data.szInfoTitle, title);
    put_wide(&mut data.szInfo, body);
    // `tray-icon` counts its icon ids up from 1 and does not tell them. The
    // window has one icon, and the shell refuses each other id.
    let shown = window != 0
        && (1..=4).any(|id| {
            data.uID = id;
            // SAFETY: `data` is a filled struct with its size that outlives
            // the call, and the shell copies it. The window handle only names
            // the icon: after the tray thread destroyed it the call fails.
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool()
        });
    if !shown {
        log::warn!("notification not shown: {title}: {body}");
    }
}

/// Write `text` to the zeroed `dst` as UTF-16, cut at a whole character so
/// that the last unit stays 0.
#[cfg(any(windows, test))]
fn put_wide(dst: &mut [u16], text: &str) {
    let mut n = 0;
    for c in text.chars() {
        if n + c.len_utf16() >= dst.len() {
            break;
        }
        n += c.encode_utf16(&mut dst[n..]).len();
    }
}

/// Ask any running `nyxov-ui` instance owned by the current user to close.
fn close_ui() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `getuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        for pid in find_ui_pids(Path::new("/proc"), uid, std::process::id()) {
            // SAFETY: `pid` is a positive PID owned by the current user.
            let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
            if rc == 0 {
                log::info!("tray: sent SIGTERM to nyxov-ui (pid {pid})");
            }
        }
    }
    #[cfg(target_os = "windows")]
    close_ui_windows();
}

/// Find PIDs of `nyxov-ui` processes owned by `my_uid` (excluding `my_pid`).
#[cfg(target_os = "linux")]
fn find_ui_pids(proc_root: &Path, my_uid: u32, my_pid: u32) -> Vec<i32> {
    use std::os::unix::fs::MetadataExt;

    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut pids = Vec::new();
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        let dir = e.path();
        let Ok(meta) = std::fs::metadata(&dir) else {
            continue;
        };
        if meta.uid() != my_uid {
            continue;
        }
        let is_comm =
            std::fs::read_to_string(dir.join("comm")).is_ok_and(|c| c.trim_end() == "nyxov-ui");
        let is_cmd = !is_comm
            && std::fs::read(dir.join("cmdline")).is_ok_and(|cmd| {
                cmd.split(|&b| b == 0)
                    .next()
                    .filter(|a| !a.is_empty())
                    .is_some_and(|a| {
                        let s = String::from_utf8_lossy(a);
                        s.rsplit('/').next() == Some("nyxov-ui")
                    })
            });
        // Avoid reading `/proc/<pid>/exe`: it invokes kernel `ptrace_may_access`
        // on every non-matching process (including protected games).
        if (is_comm || is_cmd)
            && let Ok(pid) = i32::try_from(pid)
        {
            pids.push(pid);
        }
    }
    pids
}

#[cfg(target_os = "windows")]
fn close_ui_windows() {
    use std::collections::HashSet;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, PostThreadMessageW, WM_QUIT,
    };
    use windows::core::BOOL;

    struct Snap(HANDLE);
    impl Drop for Snap {
        fn drop(&mut self) {
            // SAFETY: valid snapshot handle from CreateToolhelp32Snapshot.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    // SAFETY: TH32CS_SNAPPROCESS with pid 0 snapshots all processes.
    let Ok(handle) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return;
    };
    let snap = Snap(handle);
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut pids = HashSet::new();
    // SAFETY: entry.dwSize is initialized and snap.0 is a valid snapshot handle.
    if unsafe { Process32FirstW(snap.0, &mut entry) }.is_ok() {
        loop {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case("nyxov-ui.exe") {
                pids.insert(entry.th32ProcessID);
            }
            // SAFETY: snap.0 is valid and entry holds the previous result.
            if unsafe { Process32NextW(snap.0, &mut entry) }.is_err() {
                break;
            }
        }
    }
    if pids.is_empty() {
        return;
    }

    struct Search {
        pids: HashSet<u32>,
        tids: HashSet<u32>,
    }

    unsafe extern "system" fn on_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam points to `Search` for the duration of EnumWindows.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        // SAFETY: hwnd is a valid window handle from EnumWindows.
        let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if tid != 0 && search.pids.contains(&pid) {
            search.tids.insert(tid);
        }
        BOOL(1)
    }

    let mut search = Search {
        pids,
        tids: HashSet::new(),
    };
    // SAFETY: `search` outlives the synchronous EnumWindows call.
    let _ = unsafe { EnumWindows(Some(on_window), LPARAM(&mut search as *mut _ as isize)) };
    for tid in search.tids {
        // SAFETY: PostThreadMessageW with WM_QUIT exits the UI message loop cleanly
        // without triggering the window close-action dialog.
        let _ = unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

#[cfg(target_os = "windows")]
fn pump_win32_messages() {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    let mut msg = MSG::default();
    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn health_tooltip(s: &StatusInfo) -> String {
    if s.halted {
        t("Nyxov · Stopped (click Start recording)").to_string()
    } else if s.paused {
        t("Nyxov · Recording stopped").to_string()
    } else if s.buffering {
        if s.cpu_encode() {
            tf("Nyxov · Recording ({0}s) — warning", &[&s.buffer_seconds])
        } else if s.hotkey_hint.is_some() {
            tf(
                "Nyxov · Recording ({0}s) — hotkey warning",
                &[&s.buffer_seconds],
            )
        } else {
            tf("Nyxov · Recording ({0}s)", &[&s.buffer_seconds])
        }
    } else {
        t("Nyxov · Waiting for capture").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_text() {
        let mut s = StatusInfo {
            buffering: true,
            paused: false,
            halted: false,
            buffer_seconds: 42,
            capped: false,
            retained_seconds: 0,
            drops: 0,
            hotkey_hint: None,
            recording: false,
            recording_seconds: 0,
            recording_path: None,
            direct_capture: Default::default(),
        };
        assert_eq!(status_line(&s), "Recording: last 42 s kept");
        assert_eq!(record_line(&s), "◉  Start full recording");
        s.recording = true;
        s.recording_seconds = 3725;
        assert_eq!(record_line(&s), "■  Stop full recording (62:05)");
        s.drops = 3;
        assert_eq!(status_line(&s), "Recording: last 42 s kept");
        s.paused = true;
        s.buffering = false;
        s.drops = 0;
        assert!(status_line(&s).starts_with("Paused"));
        s.paused = false;
        s.halted = true;
        assert!(status_line(&s).starts_with("Stopped"));
        s.halted = false;
        s.buffering = true;
        s.hotkey_hint = Some("Bind nyxov clip".into());
        assert!(health_tooltip(&s).ends_with("hotkey warning"));
        s.hotkey_hint =
            Some("No GPU encoder opened, so Nyxov records on the CPU (libx264).".into());
        assert!(s.cpu_encode());
        assert!(health_tooltip(&s).ends_with("— warning"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn find_ui_pids_matches_only_nyxov_ui() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(tmp.path()).unwrap().uid();

        let ui_comm = tmp.path().join("101");
        std::fs::create_dir(&ui_comm).unwrap();
        std::fs::write(ui_comm.join("comm"), "nyxov-ui\n").unwrap();

        let ui_cmd = tmp.path().join("102");
        std::fs::create_dir(&ui_cmd).unwrap();
        std::fs::write(ui_cmd.join("comm"), "main\n").unwrap();
        std::fs::write(ui_cmd.join("cmdline"), b"/usr/bin/nyxov-ui\0--open\0").unwrap();

        let other = tmp.path().join("103");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("comm"), "nyxov-daemon\n").unwrap();

        let mut pids = find_ui_pids(tmp.path(), uid, 102);
        pids.sort();
        assert_eq!(pids, vec![101]);

        let mut all = find_ui_pids(tmp.path(), uid, 999);
        all.sort();
        assert_eq!(all, vec![101, 102]);

        assert!(find_ui_pids(tmp.path(), uid.wrapping_add(1), 999).is_empty());
    }

    #[test]
    fn put_wide_cuts_long_text_and_keeps_the_end_mark() {
        let put = |text: &str| {
            let mut dst = [0u16; 4];
            put_wide(&mut dst, text);
            dst
        };
        let (a, b, c) = (b'a'.into(), b'b'.into(), b'c'.into());
        assert_eq!(put("ab"), [a, b, 0, 0]);
        assert_eq!(put("abcd"), [a, b, c, 0]);
        // No half of a surrogate pair.
        assert_eq!(put("ab\u{1F3AE}"), [a, b, 0, 0]);
    }

    #[test]
    fn icons_decode() {
        for icons in ICONS {
            for png in [icons.1, icons.2] {
                let (_, w, h) = decode_rgba(png).unwrap();
                assert_eq!((w, h), (icons.0, icons.0));
            }
            assert!(rec_icon(icons, Some(0x10B981)).is_some());
            assert!(rec_icon(icons, None).is_some());
        }
        let last = ICONS[ICONS.len() - 1].0;
        assert_eq!(icons_for(last).0, last);
        assert_eq!(icons_for(500).0, last, "the biggest one");
        assert!(icons_for(17).0 >= 17);
    }
}
