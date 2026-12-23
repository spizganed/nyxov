//! Global hotkeys: save a clip or only its last seconds, pause or resume the
//! buffer, start or stop a full recording, mark a moment in it.
//!
//! One backend runs for a session and binds all keys:
//! - Wayland: the `GlobalShortcuts` portal binds `save-clip`,
//!   `toggle-buffer`, `toggle-recording`, `save-last` and `marker` with the
//!   configured keys as the preferred triggers.
//! - X11: `XGrabKey` on the root window.
//! - evdev (opt-in, `hotkey.evdev = true`): reads `/dev/input/event*`.
//!   The user must be in the `input` group. It starts only when the
//!   portal or X11 backend fails (or the session has none), so one key
//!   press never gives two clips.
//!
//! Each backend fails soft: it logs one line and points to `nyxov clip`
//! for a compositor bind.

use std::sync::{Arc, Mutex};

use nyxov_core::i18n::{t, tf};
use nyxov_core::ipc::{HotkeyBackend, HotkeyInfo};

/// The bound key state. A backend writes it when it binds.
pub type SharedInfo = Arc<Mutex<HotkeyInfo>>;

/// The labels of every bound key, set by `start`. `set_info` checks them
/// all for a GNOME clash.
#[cfg(target_os = "linux")]
static BOUND_KEYS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Mark `hotkey` as bound. On GNOME, warn if a GNOME key binding uses
/// the save key or another bound key: GNOME then takes the key before
/// the backend sees it.
fn set_info(info: &SharedInfo, backend: HotkeyBackend, trigger: Option<String>, hotkey: &Hotkey) {
    #[cfg(target_os = "linux")]
    let hint = {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let keys = BOUND_KEYS
            .get()
            .cloned()
            .unwrap_or_else(|| vec![hotkey.label()]);
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let hints: Vec<String> = if nyxov_core::gnome::is_gnome(&desktop) {
            nyxov_core::gnome::installed_conflicts(&refs)
                .into_iter()
                .zip(&keys)
                .filter_map(|(by, key)| by.map(|by| clash_hint(key, &by)))
                .collect()
        } else {
            Vec::new()
        };
        (!hints.is_empty()).then(|| hints.join(" "))
    };
    #[cfg(not(target_os = "linux"))]
    let hint: Option<String> = {
        let _ = hotkey;
        None
    };
    if let Some(h) = &hint {
        log::warn!("hotkey: {h}");
    }
    let mut info = info.lock().unwrap_or_else(|e| e.into_inner());
    (info.backend, info.trigger, info.hint) = (backend, trigger, hint);
}

/// The warning for a key that the GNOME binding `by` (`schema key`)
/// also uses.
#[cfg(any(target_os = "linux", test))]
fn clash_hint(key: &str, by: &str) -> String {
    let name = by.rsplit(' ').next().unwrap_or(by);
    tf(
        "GNOME also uses {0} for {1}. Pick another key in Settings, or remove it in GNOME Settings > Keyboard.",
        &[&key, &name],
    )
}

#[cfg(target_os = "linux")]
/// Mark the save key as not bound and tell the user how to bind it.
/// `backend` is the one that runs without a key (`None`: no backend).
fn set_unbound(info: &SharedInfo, backend: HotkeyBackend, hotkey: &Hotkey) {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let hint = bind_hint(&desktop, hotkey, portal_app_id(), hyprland_lua());
    let mut info = info.lock().unwrap_or_else(|e| e.into_inner());
    (info.backend, info.trigger) = (backend, None);
    info.hint = Some(tf("Save key not bound. {0}", &[&hint]));
}

/// Hyprland 0.57+ reads `hyprland.lua` when it exists.
#[cfg(target_os = "linux")]
fn hyprland_lua() -> bool {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config")));
    dir.is_some_and(|d| d.join("hypr/hyprland.lua").exists())
}

#[cfg(target_os = "linux")]
fn portal_app_id() -> &'static str {
    nyxov_capture::wayland::portal_app_id()
}

/// How the user binds the save key by hand on this desktop.
/// `desktop` is `XDG_CURRENT_DESKTOP`; `app_id` is the portal app id
/// (empty: the default). `lua`: the Hyprland config is `hyprland.lua`.
pub fn bind_hint(desktop: &str, hotkey: &Hotkey, app_id: &str, lua: bool) -> String {
    let lower = desktop.to_ascii_lowercase();
    let is = |name: &str| lower.split(':').any(|d| d == name);
    if is("sway") {
        let m = &hotkey.mods;
        let mut keys: Vec<&str> = Vec::new();
        for (on, name) in [
            (m.ctrl, "Ctrl"),
            (m.alt, "Alt"),
            (m.shift, "Shift"),
            (m.logo, "Mod4"),
        ] {
            if on {
                keys.push(name);
            }
        }
        let key = match hotkey.key.as_str() {
            "Space" => "space".to_string(),
            k if k.len() == 1 => k.to_ascii_lowercase(),
            _ => hotkey.xkb_name(),
        };
        keys.push(&key);
        tf(
            "Add to the sway config: bindsym {0} exec nyxov clip",
            &[&keys.join("+")],
        )
    } else if is("hyprland") {
        let m = &hotkey.mods;
        let mods: Vec<&str> = [
            (m.ctrl, "CTRL"),
            (m.alt, "ALT"),
            (m.shift, "SHIFT"),
            (m.logo, "SUPER"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        let id = if app_id.is_empty() {
            "io.github.spizganed.Nyxov"
        } else {
            app_id
        };
        if lua {
            return tf(
                "Add to hyprland.lua: hl.bind(\"{0}\", hl.dsp.global(\"{1}:save-clip\"))",
                &[
                    &mods
                        .iter()
                        .copied()
                        .chain([hotkey.xkb_name().as_str()])
                        .collect::<Vec<_>>()
                        .join(" + "),
                    &id,
                ],
            );
        }
        tf(
            "Add to hyprland.conf: bind = {0}, {1}, global, {2}:save-clip",
            &[&mods.join(" "), &hotkey.xkb_name(), &id],
        )
    } else if is("gnome") {
        t("Install gnome-control-center, or bind nyxov clip in Settings > Keyboard").into()
    } else {
        t("Bind nyxov clip in your desktop's shortcut settings").into()
    }
}

/// The callback a backend calls on a key press.
pub type Trigger = Arc<dyn Fn() + Send + Sync>;

/// The portal id of the save key. The hotkey state ([`HotkeyInfo`])
/// describes this key; of the others it has the portal triggers only.
pub const SAVE_CLIP: &str = "save-clip";
pub const TOGGLE_BUFFER: &str = "toggle-buffer";
pub const TOGGLE_RECORDING: &str = "toggle-recording";
pub const SAVE_LAST: &str = "save-last";
pub const MARKER: &str = "marker";

/// One bound key: its portal id, the key, and what it does.
#[derive(Clone)]
pub struct Binding {
    pub id: &'static str,
    pub hotkey: Hotkey,
    pub trigger: Trigger,
}

/// The shortcut description that the desktop shows for `id`.
#[cfg(target_os = "linux")]
fn description(id: &str) -> &'static str {
    match id {
        TOGGLE_BUFFER => t("Pause or resume the Nyxov replay buffer"),
        TOGGLE_RECORDING => t("Start or stop a Nyxov full recording"),
        SAVE_LAST => t("Save the last seconds as a Nyxov clip"),
        MARKER => t("Mark a moment in a Nyxov full recording"),
        _ => t("Save a Nyxov clip"),
    }
}

/// Called when a backend ends without a working hotkey.
#[cfg(target_os = "linux")]
type Fallback = Box<dyn FnOnce() + Send>;

const FALLBACK_HINT: &str = "bind `nyxov clip` in your compositor config instead";

pub use nyxov_core::hotkey::{Hotkey, Mods};

/// Handle to open the desktop GlobalShortcuts configuration UI on demand.
#[derive(Clone, Default)]
pub struct ConfigureHandle {
    #[cfg(target_os = "linux")]
    portal: Arc<Mutex<Option<Arc<portal::PortalSession>>>>,
    #[cfg(target_os = "windows")]
    win: Arc<Mutex<Option<win::WinHotkey>>>,
}

impl ConfigureHandle {
    /// Ask the desktop portal to show its native shortcut picker for Nyxov.
    pub fn configure(&self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            portal::configure(&self.portal)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err("global shortcuts portal is not supported on this platform".to_string())
        }
    }
}

/// Start the hotkey backends for this session. Returns at once; each
/// backend runs on its own thread. `keys` holds the portal id, the
/// configured key and the action of each binding; the first is the save
/// key. An empty key leaves its binding out. A bad save key binds
/// nothing; another bad key is left out with a log line.
pub fn start(
    keys: Vec<(&'static str, String, Trigger)>,
    evdev: bool,
    info: SharedInfo,
    configure: ConfigureHandle,
) {
    let mut keys = keys.into_iter();
    let Some((_, spec, trigger)) = keys.next() else {
        return;
    };
    let hotkey = match Hotkey::parse(&spec) {
        Ok(h) => h,
        Err(e) => {
            log::warn!("hotkey: {e}; {FALLBACK_HINT}");
            *info.lock().unwrap_or_else(|e| e.into_inner()) = HotkeyInfo {
                backend: HotkeyBackend::None,
                trigger: None,
                hint: Some(tf(
                    "Save key not bound ({0}). Pick another key in Settings.",
                    &[&e],
                )),
                ..Default::default()
            };
            return;
        }
    };
    let mut binds = vec![Binding {
        id: SAVE_CLIP,
        hotkey,
        trigger,
    }];
    for (id, spec, trigger) in keys.filter(|(_, spec, _)| !spec.trim().is_empty()) {
        match Hotkey::parse(&spec) {
            Ok(hotkey) if binds.iter().any(|b| b.hotkey == hotkey) => {
                log::warn!(
                    "hotkey: {id}: {} is already bound; left out",
                    hotkey.label()
                );
            }
            Ok(hotkey) => binds.push(Binding {
                id,
                hotkey,
                trigger,
            }),
            Err(e) => log::warn!("hotkey: {id}: {e}; left out"),
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = BOUND_KEYS.set(binds.iter().map(|b| b.hotkey.label()).collect());
        let env = |n: &str| std::env::var_os(n).is_some_and(|v| !v.is_empty());
        let fallback: Fallback = if evdev {
            let (b, i) = (binds.clone(), Arc::clone(&info));
            Box::new(move || evdev::spawn(b, i))
        } else {
            Box::new(|| {})
        };
        // The portal cannot bind a mouse button. Without access to the
        // devices it still binds the other keys.
        let mouse = binds[0].hotkey.is_mouse();
        if evdev && env("WAYLAND_DISPLAY") && mouse && evdev::can_read(&binds[0].hotkey) {
            fallback();
        } else if env("WAYLAND_DISPLAY") {
            portal::spawn(binds, info, configure.portal, fallback);
        } else if env("DISPLAY") {
            x11::spawn(binds, info, fallback);
        } else {
            log::info!("hotkey: no Wayland or X11 session; {FALLBACK_HINT}");
            set_unbound(&info, HotkeyBackend::None, &binds[0].hotkey);
            fallback();
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = evdev;
        win::spawn(binds, info, configure.win);
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (binds, evdev, info, configure);
        log::info!("hotkey: no backend on this platform; {FALLBACK_HINT}");
    }
}

#[cfg(target_os = "windows")]
mod win {
    use std::mem::size_of;
    use std::sync::{Arc, Mutex, mpsc};

    use nyxov_core::hotkey::MouseBtn;
    use nyxov_core::i18n::tf;
    use nyxov_core::ipc::{HotkeyBackend, HotkeyInfo};
    use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
        MOD_WIN, RegisterHotKey, UnregisterHotKey, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
        RIDEV_INPUTSINK, RIM_TYPEMOUSE, RegisterRawInputDevices,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetMessageW, HWND_MESSAGE, MSG, PM_NOREMOVE, PeekMessageW,
        PostThreadMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY, WM_INPUT, WM_QUIT,
    };
    use windows::core::w;

    use super::{Binding, Mods, SharedInfo, set_info};

    /// Retries while another process holds the key: 3 s in total.
    const REGISTER_TRIES: u32 = 12;
    const REGISTER_RETRY: std::time::Duration = std::time::Duration::from_millis(250);
    const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
    const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;

    pub(super) struct WinHotkey {
        thread_id: u32,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for WinHotkey {
        fn drop(&mut self) {
            if let Some(h) = self.handle.take() {
                // After its end, Windows can give the id to another thread.
                if !h.is_finished() {
                    // SAFETY: thread_id is from GetCurrentThreadId on our live message-loop thread.
                    unsafe {
                        let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                    }
                }
                let _ = h.join();
            }
        }
    }

    fn win32_mods(m: Mods) -> HOT_KEY_MODIFIERS {
        let mut out = MOD_NOREPEAT;
        if m.alt {
            out |= MOD_ALT;
        }
        if m.ctrl {
            out |= MOD_CONTROL;
        }
        if m.shift {
            out |= MOD_SHIFT;
        }
        if m.logo {
            out |= MOD_WIN;
        }
        out
    }

    fn current_mods() -> Mods {
        // SAFETY: GetAsyncKeyState has no preconditions; high bit means pressed.
        let down = |vk: u16| unsafe { (GetAsyncKeyState(i32::from(vk)) as u16 & 0x8000) != 0 };
        Mods {
            ctrl: down(VK_CONTROL.0),
            alt: down(VK_MENU.0),
            shift: down(VK_SHIFT.0),
            logo: down(VK_LWIN.0) || down(VK_RWIN.0),
        }
    }

    /// Create a hidden message-only window and register for raw mouse input
    /// (no hooks, anti-cheat friendly).
    unsafe fn register_raw_mouse() -> Result<HWND, String> {
        let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("module: {e}"))?;
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("nyxov-raw-input"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance.into()),
                None,
            )
        }
        .map_err(|e| format!("CreateWindowExW: {e}"))?;
        let dev = RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_MOUSE,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        if let Err(e) =
            unsafe { RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32) }
        {
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(format!("RegisterRawInputDevices: {e}"));
        }
        Ok(hwnd)
    }

    fn read_raw_mouse_flags(lparam: LPARAM) -> Option<u16> {
        let mut size = 0u32;
        let hdr_size = size_of::<RAWINPUTHEADER>() as u32;
        // SAFETY: querying required buffer size for a WM_INPUT handle.
        let r = unsafe {
            GetRawInputData(
                HRAWINPUT(lparam.0 as *mut _),
                RID_INPUT,
                None,
                &mut size,
                hdr_size,
            )
        };
        if r == u32::MAX || size == 0 || size as usize > size_of::<RAWINPUT>() * 2 {
            return None;
        }
        let mut raw = RAWINPUT::default();
        let mut copied = size_of::<RAWINPUT>() as u32;
        // SAFETY: raw is properly aligned and large enough for RAWINPUT.
        let r = unsafe {
            GetRawInputData(
                HRAWINPUT(lparam.0 as *mut _),
                RID_INPUT,
                Some((&mut raw as *mut RAWINPUT).cast()),
                &mut copied,
                hdr_size,
            )
        };
        if r == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
            return None;
        }
        // SAFETY: dwType == RIM_TYPEMOUSE means data.mouse is the active union field.
        Some(unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags })
    }

    /// The hotkey id of `binds[i]` is `i + 1`. `binds[0]` is the save key.
    pub(super) fn spawn(
        binds: Vec<Binding>,
        info: SharedInfo,
        slot: Arc<Mutex<Option<WinHotkey>>>,
    ) {
        let save = binds[0].hotkey.clone();
        if save.win_vk().is_none() && save.mouse_button().is_none() {
            log::warn!("hotkey: unsupported Windows key {}", save.key);
            *info.lock().unwrap_or_else(|e| e.into_inner()) = HotkeyInfo {
                backend: HotkeyBackend::None,
                trigger: None,
                hint: Some(tf(
                    "Save key not bound: {0} is not supported. Pick another key in Settings.",
                    &[&save.key],
                )),
                ..Default::default()
            };
        }
        let (tx, rx) = mpsc::sync_channel::<u32>(1);

        let Ok(handle) = std::thread::Builder::new()
            .name("nyxov-hotkey-win".into())
            .spawn(move || {
                // The queue must exist before anyone posts to this thread.
                // The caller does not wait for the keys: a taken one costs
                // some seconds.
                let mut msg = MSG::default();
                // SAFETY: `msg` is a valid MSG; no preconditions otherwise.
                let tid = unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                    GetCurrentThreadId()
                };
                let _ = tx.send(tid);
                // On a restart the old daemon may hold the key a moment longer.
                let busy = windows::core::HRESULT::from_win32(ERROR_HOTKEY_ALREADY_REGISTERED.0);
                let mut ids = Vec::new();
                let mut mouse_binds: Vec<(MouseBtn, Mods, usize)> = Vec::new();
                for (i, b) in binds.iter().enumerate() {
                    if let Some(btn) = b.hotkey.mouse_button() {
                        mouse_binds.push((btn, b.hotkey.mods, i));
                        continue;
                    }
                    let Some(vk) = b.hotkey.win_vk() else {
                        if i > 0 {
                            log::warn!("hotkey: {}: unsupported Windows key", b.id);
                        }
                        continue;
                    };
                    let id = i as i32 + 1;
                    let mut tries = 0;
                    let registered = loop {
                        // SAFETY: registering a hotkey on this dedicated thread's message queue.
                        match unsafe { RegisterHotKey(None, id, win32_mods(b.hotkey.mods), vk) } {
                            Err(e) if e.code() == busy && tries < REGISTER_TRIES => {
                                tries += 1;
                                std::thread::sleep(REGISTER_RETRY);
                                // SAFETY: `msg` is a valid MSG.
                                let quit = unsafe {
                                    PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_NOREMOVE)
                                };
                                if quit.as_bool() {
                                    return;
                                }
                            }
                            r => break r,
                        }
                    };
                    match registered {
                        Ok(()) => {
                            ids.push(id);
                            if i == 0 {
                                set_info(&info, HotkeyBackend::Windows, Some(save.label()), &save);
                            }
                        }
                        Err(e) => {
                            let msg = format!("RegisterHotKey({}) failed: {e}", b.hotkey.label());
                            log::warn!("hotkey: {msg}");
                            if i == 0 {
                                // Another app holds the key (after the retries).
                                let taken = e.code() == busy;
                                let hint = if taken {
                                    tf(
                                        "Another app uses {0} (maybe NVIDIA Instant Replay). Pick another key or turn it off there.",
                                        &[&save.label()],
                                    )
                                } else {
                                    tf(
                                        "Save key not bound ({0}). Pick another key in Settings.",
                                        &[&msg],
                                    )
                                };
                                *info.lock().unwrap_or_else(|e| e.into_inner()) = HotkeyInfo {
                                    backend: HotkeyBackend::None,
                                    trigger: None,
                                    hint: Some(hint),
                                    busy: taken,
                                    ..Default::default()
                                };
                            }
                        }
                    }
                }
                let raw_hwnd = if mouse_binds.is_empty() {
                    None
                } else {
                    match unsafe { register_raw_mouse() } {
                        Ok(hwnd) => {
                            if save.mouse_button().is_some() {
                                set_info(&info, HotkeyBackend::Windows, Some(save.label()), &save);
                            }
                            Some(hwnd)
                        }
                        Err(e) => {
                            log::warn!("hotkey: raw mouse input failed: {e}");
                            if save.mouse_button().is_some() {
                                *info.lock().unwrap_or_else(|e| e.into_inner()) = HotkeyInfo {
                                    backend: HotkeyBackend::None,
                                    trigger: None,
                                    hint: Some(tf(
                                        "Save key not bound ({0}). Pick another key in Settings.",
                                        &[&e],
                                    )),
                                    ..Default::default()
                                };
                            }
                            mouse_binds.clear();
                            None
                        }
                    }
                };
                if ids.is_empty() && raw_hwnd.is_none() {
                    return;
                }
                loop {
                    // SAFETY: msg is a valid stack MSG; NULL hwnd receives thread and owned window messages.
                    let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if ret.0 <= 0 {
                        break;
                    }
                    match msg.message {
                        WM_HOTKEY => {
                            if let Some(b) = msg.wParam.0.checked_sub(1).and_then(|i| binds.get(i))
                            {
                                (b.trigger)();
                            }
                        }
                        WM_INPUT => {
                            if let Some(flags) = read_raw_mouse_flags(msg.lParam) {
                                let held = current_mods();
                                for (btn, want, idx) in &mouse_binds {
                                    if (flags & btn.win_raw_down_flag()) != 0
                                        && held == *want
                                        && let Some(b) = binds.get(*idx)
                                    {
                                        (b.trigger)();
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(hwnd) = raw_hwnd {
                    // SAFETY: hwnd was created on this thread and is destroyed once at exit.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                for id in ids {
                    // SAFETY: unregistering a hotkey registered on this thread.
                    unsafe {
                        let _ = UnregisterHotKey(None, id);
                    }
                }
            })
        else {
            log::warn!("hotkey: failed to spawn Windows hotkey thread");
            return;
        };

        if let Ok(thread_id) = rx.recv() {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(WinHotkey {
                thread_id,
                handle: Some(handle),
            });
        }
    }
}

#[cfg(target_os = "linux")]
mod portal {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use ashpd::desktop::global_shortcuts::{
        BindShortcutsOptions, ConfigureShortcutsOptions, GlobalShortcuts, NewShortcut, Shortcut,
    };
    use ashpd::desktop::{CreateSessionOptions, Session};
    use futures_util::StreamExt;
    use futures_util::future::{Either, select};

    use super::{
        Binding, FALLBACK_HINT, Fallback, Hotkey, MARKER, SAVE_CLIP, SAVE_LAST, SharedInfo,
        TOGGLE_BUFFER, TOGGLE_RECORDING, description, set_info, set_unbound,
    };
    use nyxov_core::ipc::HotkeyBackend;

    pub(super) struct PortalSession {
        portal: GlobalShortcuts,
        session: Session<GlobalShortcuts>,
    }

    pub(super) type SessionSlot = Arc<Mutex<Option<Arc<PortalSession>>>>;

    pub(super) fn configure(slot: &SessionSlot) -> Result<(), String> {
        let ps = slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "global shortcuts portal is not active".to_string())?;
        let rt =
            nyxov_capture::wayland::portal_runtime().map_err(|e| format!("portal runtime: {e}"))?;
        rt.block_on(ps.portal.configure_shortcuts(
            &ps.session,
            None,
            ConfigureShortcutsOptions::default(),
        ))
        .map_err(|e| format!("configure shortcuts failed: {e}"))
    }

    /// Delays before retrying initial `GlobalShortcuts` registration on startup
    /// (5 total attempts over 15s: 1s, 2s, 4s, 8s) so `xdg-desktop-portal` /
    /// `kglobalacceld` can finish initializing at login before falling back.
    pub(super) const STARTUP_RETRY_DELAYS: [Duration; 4] = [
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
    ];

    /// Next delay before retrying `GlobalShortcuts`, or `None` to give up and
    /// run the fallback backend.
    pub(super) fn next_retry_delay(
        ever_connected: bool,
        startup_failures: usize,
        reconnect_backoff: &mut Duration,
    ) -> Option<Duration> {
        if !ever_connected {
            return STARTUP_RETRY_DELAYS
                .get(startup_failures.saturating_sub(1))
                .copied();
        }
        let delay = *reconnect_backoff;
        *reconnect_backoff = (*reconnect_backoff * 2).min(Duration::from_secs(10));
        Some(delay)
    }

    pub fn spawn(binds: Vec<Binding>, info: SharedInfo, slot: SessionSlot, fallback: Fallback) {
        let hotkey = binds[0].hotkey.clone();
        if binds.iter().all(|b| b.hotkey.is_mouse()) {
            log::warn!(
                "hotkey portal: mouse buttons are not supported by GlobalShortcuts portal; {FALLBACK_HINT}"
            );
            set_unbound(&info, HotkeyBackend::None, &hotkey);
            fallback();
            return;
        }
        if hotkey.is_mouse() {
            // The other keys still work, but the user must know.
            set_unbound(&info, HotkeyBackend::None, &hotkey);
        }
        let r = std::thread::Builder::new()
            .name("nyxov-hotkey-portal".into())
            .spawn(move || {
                // ashpd shares one D-Bus connection with the capture code,
                // so use the same process-wide runtime.
                let rt = match nyxov_capture::wayland::portal_runtime() {
                    Ok(rt) => rt,
                    Err(e) => {
                        log::warn!("hotkey portal: runtime: {e}; {FALLBACK_HINT}");
                        set_unbound(&info, HotkeyBackend::None, &hotkey);
                        fallback();
                        return;
                    }
                };
                let mut ever_connected = false;
                let mut startup_failures: usize = 0;
                let mut backoff = Duration::from_secs(2);
                loop {
                    let mut connected = false;
                    let result = rt.block_on(run(&binds, &info, &slot, &mut connected));
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    set_unbound(&info, HotkeyBackend::None, &hotkey);
                    if connected {
                        ever_connected = true;
                        backoff = Duration::from_secs(2);
                    } else if !ever_connected {
                        startup_failures += 1;
                    }
                    // The user closed the dialog: do not show it again.
                    let refused = matches!(
                        result,
                        Err(ashpd::Error::Response(
                            ashpd::desktop::ResponseError::Cancelled
                        ))
                    );
                    let delay = next_retry_delay(ever_connected, startup_failures, &mut backoff)
                        .filter(|_| !refused);
                    match result {
                        Err(e) if delay.is_some() => {
                            log::warn!("hotkey portal: GlobalShortcuts failed: {e}");
                        }
                        Err(e) => {
                            log::warn!(
                                "hotkey portal: GlobalShortcuts failed: {e}; {FALLBACK_HINT}"
                            );
                        }
                        Ok(()) => log::warn!("hotkey portal: the shortcut stream ended"),
                    }
                    let Some(delay) = delay else {
                        fallback();
                        return;
                    };
                    if ever_connected {
                        log::info!("hotkey portal: reconnecting in {} s", delay.as_secs());
                    } else {
                        log::info!(
                            "hotkey portal: retrying startup registration ({}/{}) in {} s",
                            startup_failures + 1,
                            STARTUP_RETRY_DELAYS.len() + 1,
                            delay.as_secs()
                        );
                    }
                    std::thread::sleep(delay);
                }
            });
        if let Err(e) = r {
            log::warn!("hotkey portal: thread: {e}");
        }
    }

    pub(super) fn portal_bound_trigger(desc: &str) -> Option<String> {
        let trimmed = desc.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn apply_shortcuts(shortcuts: &[Shortcut], hotkey: &Hotkey, info: &SharedInfo) {
        for s in shortcuts {
            if s.id() == SAVE_CLIP {
                if let Some(t) = portal_bound_trigger(s.trigger_description()) {
                    log::info!("hotkey portal: {} bound to {t}", s.id());
                    set_info(info, HotkeyBackend::Portal, Some(t), hotkey);
                } else {
                    log::warn!("hotkey portal: {} has no trigger", s.id());
                    set_unbound(info, HotkeyBackend::Portal, hotkey);
                }
            } else {
                log::info!(
                    "hotkey portal: {} bound to {}",
                    s.id(),
                    s.trigger_description()
                );
                let trigger = portal_bound_trigger(s.trigger_description());
                let mut info = info.lock().unwrap_or_else(|e| e.into_inner());
                match s.id() {
                    TOGGLE_BUFFER => info.buffer_trigger = trigger,
                    TOGGLE_RECORDING => info.recording_trigger = trigger,
                    SAVE_LAST => info.save_last_trigger = trigger,
                    MARKER => info.marker_trigger = trigger,
                    _ => {}
                }
            }
        }
    }

    async fn run(
        binds: &[Binding],
        info: &SharedInfo,
        slot: &SessionSlot,
        connected: &mut bool,
    ) -> ashpd::Result<()> {
        let hotkey = &binds[0].hotkey;
        let portal = GlobalShortcuts::new().await?;
        let session = portal
            .create_session(CreateSessionOptions::default())
            .await?;
        let shortcuts: Vec<NewShortcut> = binds
            .iter()
            .filter_map(|b| {
                if b.hotkey.is_mouse() {
                    log::warn!(
                        "hotkey portal: {}: mouse button {} is not supported by GlobalShortcuts portal",
                        b.id,
                        b.hotkey.label()
                    );
                    return None;
                }
                Some(
                    NewShortcut::new(b.id, description(b.id))
                        .preferred_trigger(b.hotkey.portal_trigger().as_str()),
                )
            })
            .collect();
        if shortcuts.is_empty() {
            return Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Other));
        }
        let bound = portal
            .bind_shortcuts(&session, &shortcuts, None, BindShortcutsOptions::default())
            .await?
            .response()?;
        *connected = true;
        apply_shortcuts(bound.shortcuts(), hotkey, info);
        let ps = Arc::new(PortalSession { portal, session });
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&ps));
        let mut activated = std::pin::pin!(ps.portal.receive_activated().await?);
        let mut changed = std::pin::pin!(ps.portal.receive_shortcuts_changed().await?);
        loop {
            match select(activated.next(), changed.next()).await {
                Either::Left((Some(a), _)) => {
                    if let Some(b) = binds.iter().find(|b| b.id == a.shortcut_id()) {
                        (b.trigger)();
                    }
                }
                Either::Left((None, _)) => break,
                Either::Right((Some(c), _)) => {
                    apply_shortcuts(c.shortcuts(), hotkey, info);
                }
                Either::Right((None, _)) => break,
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xkb::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::{ButtonIndex, ConnectionExt, EventMask, GrabMode, ModMask};

    use super::{Binding, FALLBACK_HINT, Fallback, SharedInfo, set_info, set_unbound};
    use nyxov_core::ipc::HotkeyBackend;

    /// Turns the key events into one trigger for each physical press.
    #[derive(Default)]
    pub struct PressFilter {
        down: bool,
    }

    impl PressFilter {
        /// True for the first press after a release. With XKB detectable
        /// auto-repeat, a held key sends more presses and no release.
        pub fn press(&mut self) -> bool {
            !std::mem::replace(&mut self.down, true)
        }

        pub fn release(&mut self) {
            self.down = false;
        }
    }

    pub fn spawn(binds: Vec<Binding>, info: SharedInfo, fallback: Fallback) {
        let r = std::thread::Builder::new()
            .name("nyxov-hotkey-x11".into())
            .spawn(move || {
                if let Err(e) = run(&binds, &info) {
                    log::warn!("hotkey x11: {e}; {FALLBACK_HINT}");
                }
                set_unbound(&info, HotkeyBackend::None, &binds[0].hotkey);
                fallback();
            });
        if let Err(e) = r {
            log::warn!("hotkey x11: thread: {e}");
        }
    }

    /// The modifier mask of the hotkey modifiers.
    fn mod_mask(m: super::Mods) -> ModMask {
        let mut mods = ModMask::from(0u16);
        for (on, bit) in [
            (m.ctrl, ModMask::CONTROL),
            (m.alt, ModMask::M1),
            (m.shift, ModMask::SHIFT),
            (m.logo, ModMask::M4),
        ] {
            if on {
                mods |= bit;
            }
        }
        mods
    }

    fn run(binds: &[Binding], info: &SharedInfo) -> Result<(), Box<dyn std::error::Error>> {
        let (conn, screen) = x11rb::connect(None)?;
        // Without this, the server sends a KeyRelease and a KeyPress for
        // each auto-repeat, and a held key would save many clips.
        let flags = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
        let detectable = conn.xkb_use_extension(1, 0)?.reply()?.supported
            && conn
                .xkb_per_client_flags(
                    xkb::ID::USE_CORE_KBD.into(),
                    flags,
                    flags,
                    xkb::BoolCtrl::from(0u8),
                    xkb::BoolCtrl::from(0u8),
                    xkb::BoolCtrl::from(0u8),
                )?
                .reply()
                .is_ok_and(|r| r.supported & flags != 0u32.into());
        if !detectable {
            return Err("the X server has no XKB detectable auto-repeat".into());
        }
        let root = conn.setup().roots[screen].root;
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let map = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = usize::from(map.keysyms_per_keycode).max(1);
        // Grabbed keycodes and mouse buttons.
        enum Grab {
            Key(u8),
            Button(u8),
        }
        let mut grabbed: Vec<(Grab, ModMask, &Binding)> = Vec::new();
        for (i, b) in binds.iter().enumerate() {
            let mods = mod_mask(b.hotkey.mods);
            let grab = if let Some(btn) = b.hotkey.x11_button() {
                (|| -> Result<Grab, String> {
                    let button = ButtonIndex::from(btn);
                    for extra in [
                        ModMask::from(0u16),
                        ModMask::M2,
                        ModMask::LOCK,
                        ModMask::M2 | ModMask::LOCK,
                    ] {
                        conn.grab_button(
                            false,
                            root,
                            EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                            GrabMode::ASYNC,
                            GrabMode::ASYNC,
                            x11rb::NONE,
                            x11rb::NONE,
                            button,
                            mods | extra,
                        )
                        .map_err(|e| e.to_string())?
                        .check()
                        .map_err(|e| e.to_string())?;
                    }
                    Ok(Grab::Button(btn))
                })()
            } else {
                let sym = b.hotkey.x11_keysym();
                map.keysyms
                    .chunks(per)
                    .position(|syms| syms.contains(&sym))
                    .ok_or_else(|| "the key has no keycode in this keymap".to_string())
                    .and_then(|index| {
                        let keycode = min + index as u8;
                        // Grab with and without Num Lock (M2) and Caps Lock.
                        for extra in [
                            ModMask::from(0u16),
                            ModMask::M2,
                            ModMask::LOCK,
                            ModMask::M2 | ModMask::LOCK,
                        ] {
                            conn.grab_key(
                                false,
                                root,
                                mods | extra,
                                keycode,
                                GrabMode::ASYNC,
                                GrabMode::ASYNC,
                            )
                            .map_err(|e| e.to_string())?
                            .check()
                            .map_err(|e| e.to_string())?;
                        }
                        Ok(Grab::Key(keycode))
                    })
            };
            match grab {
                Ok(target) => {
                    log::info!("hotkey x11: grabbed {} ({})", b.hotkey.label(), b.id);
                    grabbed.push((target, mods, b));
                }
                // The save key must bind; another key is left out.
                Err(e) if i == 0 => return Err(e.into()),
                Err(e) => log::warn!("hotkey x11: {}: {e}; left out", b.id),
            }
        }
        let save = &binds[0].hotkey;
        set_info(info, HotkeyBackend::X11, Some(save.label()), save);
        let wanted = mod_mask(super::Mods {
            ctrl: true,
            alt: true,
            shift: true,
            logo: true,
        });
        let mut filters: Vec<PressFilter> =
            grabbed.iter().map(|_| PressFilter::default()).collect();
        loop {
            match conn.wait_for_event()? {
                Event::KeyPress(e) => {
                    let state = ModMask::from(u16::from(e.state)) & wanted;
                    for ((target, mods, b), f) in grabbed.iter().zip(&mut filters) {
                        if let Grab::Key(keycode) = target
                            && *keycode == e.detail
                            && *mods == state
                            && f.press()
                        {
                            (b.trigger)();
                        }
                    }
                }
                Event::KeyRelease(e) => {
                    for ((target, ..), f) in grabbed.iter().zip(&mut filters) {
                        if let Grab::Key(keycode) = target
                            && *keycode == e.detail
                        {
                            f.release();
                        }
                    }
                }
                Event::ButtonPress(e) => {
                    let state = ModMask::from(u16::from(e.state)) & wanted;
                    for ((target, mods, b), f) in grabbed.iter().zip(&mut filters) {
                        if let Grab::Button(btn) = target
                            && *btn == e.detail
                            && *mods == state
                            && f.press()
                        {
                            (b.trigger)();
                        }
                    }
                }
                Event::ButtonRelease(e) => {
                    for ((target, ..), f) in grabbed.iter().zip(&mut filters) {
                        if let Grab::Button(btn) = target
                            && *btn == e.detail
                        {
                            f.release();
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod evdev {
    use std::collections::HashSet;
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::Duration;

    use super::{Binding, FALLBACK_HINT, Mods, SharedInfo, Trigger, set_info, set_unbound};
    use nyxov_core::ipc::HotkeyBackend;

    /// The key code, modifiers and action of each binding.
    type Keys = Arc<Vec<(u16, Mods, Trigger)>>;

    const EV_KEY: u16 = 1;
    /// `struct input_event`: timeval, then type, code, value.
    const EVENT_SIZE: usize = std::mem::size_of::<libc::timeval>() + 8;
    /// How often `/dev/input` is scanned for new devices (replug, resume).
    const RESCAN: Duration = Duration::from_secs(2);
    /// Modifier key codes in pairs: left and right Ctrl, Alt, Shift, Super.
    /// Each has its own bit in [`Readers::mods`].
    const MOD_KEYS: [u16; 8] = [29, 97, 56, 100, 42, 54, 125, 126];

    const KEY_A: usize = 30;
    const KEY_Z: usize = 44;

    /// Whether a sysfs `capabilities/key` bitmask (hex words, most
    /// significant first, `long` bits each) has bit `bit` set.
    fn has_key_bit(caps: &str, bit: usize) -> bool {
        let bits = usize::BITS as usize;
        caps.split_whitespace()
            .rev()
            .nth(bit / bits)
            .and_then(|w| usize::from_str_radix(w, 16).ok())
            .is_some_and(|w| w >> (bit % bits) & 1 == 1)
    }

    /// A keyboard has the letter keys. Mice, pads and buttons do not.
    pub(super) fn is_keyboard(caps: &str) -> bool {
        has_key_bit(caps, KEY_A) && has_key_bit(caps, KEY_Z)
    }

    /// True if a device's `capabilities/key` mask exposes any of the bound
    /// mouse buttons (`BTN_MIDDLE` / `BTN_SIDE` / `BTN_EXTRA`).
    pub(super) fn has_bound_button(caps: &str, keys: &[(u16, Mods, Trigger)]) -> bool {
        keys.iter()
            .any(|(code, ..)| *code >= 272 && has_key_bit(caps, usize::from(*code)))
    }

    /// State of all device readers.
    #[derive(Default)]
    struct Readers {
        /// Devices with a running reader.
        open: HashSet<PathBuf>,
        /// One bit for each [`MOD_KEYS`] key held on any device, so a
        /// modifier on one keyboard and the key on another still match.
        mods: u8,
    }

    fn lock(r: &Mutex<Readers>) -> MutexGuard<'_, Readers> {
        r.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn spawn(binds: Vec<Binding>, info: SharedInfo) {
        let hotkey = binds[0].hotkey.clone();
        if hotkey.evdev_code().is_none() {
            log::warn!("hotkey evdev: no key code for {}", hotkey.key);
            return;
        }
        let keys: Keys = Arc::new(
            binds
                .iter()
                .filter_map(|b| {
                    let code = b.hotkey.evdev_code();
                    if code.is_none() {
                        log::warn!("hotkey evdev: {}: no key code; left out", b.id);
                    }
                    Some((code?, b.hotkey.mods, Arc::clone(&b.trigger)))
                })
                .collect(),
        );
        let r = std::thread::Builder::new()
            .name("nyxov-hotkey-evdev-scan".into())
            .spawn(move || {
                let readers = Arc::new(Mutex::new(Readers::default()));
                let mut bound = None;
                loop {
                    scan(&readers, &keys);
                    let n = lock(&readers).open.len();
                    if bound != Some(n > 0) {
                        bound = Some(n > 0);
                        if n > 0 {
                            log::info!("hotkey evdev: reading {n} devices");
                            set_info(&info, HotkeyBackend::Evdev, Some(hotkey.label()), &hotkey);
                        } else {
                            log::warn!(
                                "hotkey evdev: cannot open /dev/input/event* (join the `input` group); {FALLBACK_HINT}"
                            );
                            set_unbound(&info, HotkeyBackend::Evdev, &hotkey);
                        }
                    }
                    std::thread::sleep(RESCAN);
                }
            });
        if let Err(e) = r {
            log::warn!("hotkey evdev: thread: {e}");
        }
    }

    /// The user may open a mouse with the button of `hotkey` (group `input`).
    /// Every user may open a gamepad, that says nothing.
    pub fn can_read(hotkey: &super::Hotkey) -> bool {
        let Some(code) = hotkey.evdev_code().map(usize::from) else {
            return false;
        };
        std::fs::read_dir("/dev/input").is_ok_and(|dir| {
            dir.flatten().any(|e| {
                let name = e.file_name();
                let caps = std::path::Path::new("/sys/class/input").join(&name);
                std::fs::read_to_string(caps.join("device/capabilities/key"))
                    .is_ok_and(|c| has_key_bit(&c, code))
                    && std::fs::File::open(e.path()).is_ok()
            })
        })
    }

    /// Start a reader for each `/dev/input/event*` device that has none.
    fn scan(readers: &Arc<Mutex<Readers>>, keys: &Keys) {
        let Ok(dir) = std::fs::read_dir("/dev/input") else {
            return;
        };
        for path in dir.flatten().map(|e| e.path()) {
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| n.starts_with("event"))
            else {
                continue;
            };
            if lock(readers).open.contains(&path) {
                continue;
            }
            // An unreadable mask keeps the device: better to open it than
            // to lose the hotkey.
            let caps = format!("/sys/class/input/{name}/device/capabilities/key");
            if std::fs::read_to_string(caps)
                .is_ok_and(|c| !is_keyboard(&c) && !has_bound_button(&c, keys))
            {
                continue;
            }
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            lock(readers).open.insert(path.clone());
            let (r, k, p) = (Arc::clone(readers), Arc::clone(keys), path.clone());
            let spawned = std::thread::Builder::new()
                .name("nyxov-hotkey-evdev".into())
                .spawn(move || {
                    read_loop(file, &k, &r);
                    log::debug!("hotkey evdev: {} closed", p.display());
                    forget(&r, &p);
                });
            if spawned.is_err() {
                forget(readers, &path);
            }
        }
    }

    /// Drop a device that has no reader now. Its held modifiers are lost
    /// with it, so clear them all rather than keep one stuck.
    fn forget(readers: &Mutex<Readers>, path: &Path) {
        let mut g = lock(readers);
        g.open.remove(path);
        g.mods = 0;
    }

    /// Read key events until the device fails (unplug).
    fn read_loop(mut file: std::fs::File, keys: &Keys, readers: &Mutex<Readers>) {
        let mut buf = [0u8; EVENT_SIZE];
        while file.read_exact(&mut buf).is_ok() {
            let t = EVENT_SIZE - 8;
            let ty = u16::from_ne_bytes([buf[t], buf[t + 1]]);
            let c = u16::from_ne_bytes([buf[t + 2], buf[t + 3]]);
            let value = i32::from_ne_bytes([buf[t + 4], buf[t + 5], buf[t + 6], buf[t + 7]]);
            if ty != EV_KEY {
                continue;
            }
            // `on_key` changes only the modifier bits, the same for each
            // binding, so it can run once per binding.
            let hit = {
                let mods = &mut lock(readers).mods;
                keys.iter()
                    .find(|(code, want, _)| on_key(mods, c, value, *code, *want))
                    .map(|(.., t)| Arc::clone(t))
            };
            if let Some(t) = hit {
                t();
            }
        }
    }

    /// Apply one key event (`value` 0 up, 1 down, 2 repeat) to the
    /// modifier bits. True for a press of `key` with exactly `want` held.
    pub(super) fn on_key(mods: &mut u8, c: u16, value: i32, key: u16, want: Mods) -> bool {
        if let Some(i) = MOD_KEYS.iter().position(|&k| k == c) {
            if value == 0 {
                *mods &= !(1 << i);
            } else {
                *mods |= 1 << i;
            }
            return false;
        }
        let pair = |i: u8| (*mods & (0b11 << i)) != 0;
        let held = Mods {
            ctrl: pair(0),
            alt: pair(2),
            shift: pair(4),
            logo: pair(6),
        };
        c == key && value == 1 && held == want
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default() {
        let h = Hotkey::parse("Alt+F10").unwrap();
        assert!(h.mods.alt && !h.mods.ctrl && !h.mods.shift && !h.mods.logo);
        assert_eq!(h.key, "F10");
        assert_eq!(h.portal_trigger(), "ALT+F10");
        assert_eq!(h.x11_keysym(), 0xffc7);
        assert_eq!(h.evdev_code(), Some(68));
    }

    #[test]
    fn parses_the_toggle_defaults() {
        for key in ["Alt+F11", "Alt+F12"] {
            assert!(Hotkey::parse(key).is_ok(), "{key}");
        }
        let buffer = Hotkey::parse("Alt+F8").unwrap();
        assert_eq!(
            (
                buffer.portal_trigger(),
                buffer.x11_keysym(),
                buffer.evdev_code()
            ),
            ("ALT+F8".to_string(), 0xffc5, Some(66))
        );
        let recording = Hotkey::parse("Alt+F7").unwrap();
        assert_eq!(
            (
                recording.portal_trigger(),
                recording.x11_keysym(),
                recording.evdev_code()
            ),
            ("ALT+F7".to_string(), 0xffc4, Some(65))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn evdev_tells_bindings_apart_by_key() {
        let save = Hotkey::parse("Alt+F10").unwrap();
        let buffer = Hotkey::parse("Alt+F8").unwrap();
        let mut m = 0;
        let alt = 56;
        // A modifier event updates the bits the same way for each binding.
        for h in [&save, &buffer] {
            assert!(!evdev::on_key(
                &mut m,
                alt,
                1,
                h.evdev_code().unwrap(),
                h.mods
            ));
        }
        let f8 = buffer.evdev_code().unwrap();
        assert!(!evdev::on_key(
            &mut m,
            f8,
            1,
            save.evdev_code().unwrap(),
            save.mods
        ));
        assert!(evdev::on_key(&mut m, f8, 1, f8, buffer.mods));
    }

    #[test]
    fn parses_mixed_case_and_letters() {
        let h = Hotkey::parse("ctrl + SHIFT + s").unwrap();
        assert!(h.mods.ctrl && h.mods.shift);
        assert_eq!(h.key, "S");
        assert_eq!(h.portal_trigger(), "CTRL+SHIFT+s");
        assert_eq!(h.x11_keysym(), u32::from(b's'));
        assert_eq!(h.evdev_code(), Some(31));
        let h = Hotkey::parse("Super+Print").unwrap();
        assert!(h.mods.logo);
        assert_eq!(h.portal_trigger(), "LOGO+Print");
        assert_eq!(h.evdev_code(), Some(99));
    }

    #[test]
    fn key_codes() {
        let code = |s: &str| Hotkey::parse(s).unwrap().evdev_code();
        assert_eq!(code("F1"), Some(59));
        assert_eq!(code("F11"), Some(87));
        assert_eq!(code("F12"), Some(88));
        assert_eq!(code("F13"), Some(183));
        assert_eq!(code("1"), Some(2));
        assert_eq!(code("0"), Some(11));
        assert_eq!(code("Q"), Some(16));
        assert_eq!(code("M"), Some(50));
        assert_eq!(Hotkey::parse("F1").unwrap().x11_keysym(), 0xffbe);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn held_key_triggers_once() {
        let mut f = x11::PressFilter::default();
        assert!(f.press());
        assert!(!f.press());
        assert!(!f.press());
        f.release();
        assert!(f.press());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn evdev_opens_mouse_only_when_bound_button_is_present() {
        // 0x1f0000 in word 4 (bits 272..=276: LEFT, RIGHT, MIDDLE, SIDE, EXTRA).
        // Shift left from bit 256: 272 is bit 16 (1<<16 = 0x10000), 275 is 0x80000.
        let mouse_caps = "1f0000 0 0 0 0";
        let noop: Trigger = Arc::new(|| {});
        let side = Hotkey::parse("Mouse4").unwrap();
        let key_f10 = Hotkey::parse("F10").unwrap();
        assert!(evdev::has_bound_button(
            mouse_caps,
            &[(
                side.evdev_code().unwrap(),
                Mods::default(),
                Arc::clone(&noop)
            )]
        ));
        assert!(!evdev::has_bound_button(
            mouse_caps,
            &[(
                key_f10.evdev_code().unwrap(),
                Mods::default(),
                Arc::clone(&noop)
            )]
        ));
        // Keyboard without mouse buttons should not match a mouse binding.
        assert!(!evdev::has_bound_button(
            "ffffffffffff",
            &[(side.evdev_code().unwrap(), Mods::default(), noop)]
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn evdev_triggers_mouse_side_buttons_with_modifiers() {
        let h = Hotkey::parse("Ctrl+Mouse5").unwrap();
        let code = h.evdev_code().unwrap();
        assert_eq!(code, 276);
        let mut m = 0;
        assert!(!evdev::on_key(&mut m, code, 1, code, h.mods));
        assert!(!evdev::on_key(&mut m, 29, 1, code, h.mods)); // left Ctrl
        assert!(evdev::on_key(&mut m, code, 1, code, h.mods));
        assert!(!evdev::on_key(&mut m, code, 2, code, h.mods)); // repeat ignored
        assert!(!evdev::on_key(&mut m, code, 0, code, h.mods));
    }

    #[cfg(target_os = "linux")]
    #[cfg(target_os = "linux")]
    #[test]
    fn evdev_keyboard_mask_needs_the_letter_keys() {
        // The last word holds the lowest keys; A..Z are bits 30 to 44.
        assert!(evdev::is_keyboard("ffffffffffff"));
        assert!(evdev::is_keyboard("0 0 0 1f0000 ffffffffffff"));
        // A mouse: only buttons (bit 272 and up) and no letters.
        assert!(!evdev::is_keyboard("1f0000 0 0 0 0"));
        // A letter range cut short, an empty mask and a bad one.
        assert!(!evdev::is_keyboard("3fffffff"));
        assert!(!evdev::is_keyboard(""));
        assert!(!evdev::is_keyboard("zz"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn evdev_tracks_left_and_right_modifiers_apart() {
        let h = Hotkey::parse("Ctrl+F10").unwrap();
        let key = h.evdev_code().unwrap();
        let mut m = 0;
        let mut ev = |c: u16, value: i32| evdev::on_key(&mut m, c, value, key, h.mods);
        assert!(!ev(key, 1));
        assert!(!ev(29, 1)); // left Ctrl down
        assert!(!ev(97, 1)); // right Ctrl down
        assert!(!ev(97, 0)); // right Ctrl up: left still held
        assert!(ev(key, 1));
        assert!(!ev(key, 2)); // auto-repeat
        assert!(!ev(key, 0));
        assert!(!ev(42, 1)); // Shift too: no match
        assert!(!ev(key, 1));
        assert!(!ev(42, 0));
        assert!(!ev(29, 0));
        assert!(!ev(key, 1));
    }

    #[test]
    fn clash_hint_names_the_gnome_action() {
        assert_eq!(
            super::clash_hint(
                "Alt+F10",
                "org.gnome.desktop.wm.keybindings toggle-maximized"
            ),
            "GNOME also uses Alt+F10 for toggle-maximized. Pick another key in \
             Settings, or remove it in GNOME Settings > Keyboard."
        );
    }

    #[test]
    fn label_is_the_key_text() {
        assert_eq!(Hotkey::parse("alt+f10").unwrap().label(), "Alt+F10");
        assert_eq!(
            Hotkey::parse("shift+ctrl+s").unwrap().label(),
            "Ctrl+Shift+S"
        );
    }

    #[test]
    fn rejects_bad() {
        assert!(Hotkey::parse("").is_err());
        assert!(Hotkey::parse("Alt+").is_err());
        assert!(Hotkey::parse("Hyper+F1").is_err());
        assert!(Hotkey::parse("Alt+F25").is_err());
        assert!(Hotkey::parse("Alt+Banana").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn empty_portal_trigger_is_treated_as_unbound() {
        assert_eq!(portal::portal_bound_trigger(""), None);
        assert_eq!(portal::portal_bound_trigger("   "), None);
        assert_eq!(
            portal::portal_bound_trigger("Alt+F10").as_deref(),
            Some("Alt+F10")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portal_startup_retries_then_falls_back() {
        use std::time::Duration;

        let mut backoff = Duration::from_secs(2);
        let mut delays = Vec::new();
        for attempt in 1..=5 {
            if let Some(d) = portal::next_retry_delay(false, attempt, &mut backoff) {
                delays.push(d);
            } else {
                assert_eq!(attempt, 5);
            }
        }
        assert_eq!(
            delays,
            vec![
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
            ]
        );
        // Once connected, reconnect backoff still grows and caps at 10s.
        assert_eq!(
            portal::next_retry_delay(true, 0, &mut backoff),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            portal::next_retry_delay(true, 0, &mut backoff),
            Some(Duration::from_secs(4))
        );
        assert_eq!(
            portal::next_retry_delay(true, 0, &mut backoff),
            Some(Duration::from_secs(8))
        );
        assert_eq!(
            portal::next_retry_delay(true, 0, &mut backoff),
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            portal::next_retry_delay(true, 0, &mut backoff),
            Some(Duration::from_secs(10))
        );
    }

    #[test]
    fn hint_for_each_desktop() {
        let k = Hotkey::parse("Ctrl+Alt+S").unwrap();
        assert_eq!(
            bind_hint("sway", &k, "", false),
            "Add to the sway config: bindsym Ctrl+Alt+s exec nyxov clip"
        );
        let super_f = Hotkey::parse("Super+F10").unwrap();
        assert_eq!(
            bind_hint("sway", &super_f, "", false),
            "Add to the sway config: bindsym Mod4+F10 exec nyxov clip"
        );
        assert_eq!(
            bind_hint("Hyprland", &Hotkey::parse("Alt+F10").unwrap(), "", false),
            "Add to hyprland.conf: bind = ALT, F10, global, io.github.spizganed.Nyxov:save-clip"
        );
        assert_eq!(
            bind_hint(
                "Hyprland",
                &Hotkey::parse("Ctrl+Shift+F9").unwrap(),
                "x.Y",
                false
            ),
            "Add to hyprland.conf: bind = CTRL SHIFT, F9, global, x.Y:save-clip"
        );
        assert_eq!(
            bind_hint("Hyprland", &Hotkey::parse("Alt+F10").unwrap(), "", true),
            "Add to hyprland.lua: hl.bind(\"ALT + F10\", hl.dsp.global(\"io.github.spizganed.Nyxov:save-clip\"))"
        );
        assert_eq!(
            bind_hint(
                "Hyprland",
                &Hotkey::parse("Ctrl+Shift+F9").unwrap(),
                "x.Y",
                true
            ),
            "Add to hyprland.lua: hl.bind(\"CTRL + SHIFT + F9\", hl.dsp.global(\"x.Y:save-clip\"))"
        );
        let want = "Install gnome-control-center, or bind nyxov clip in Settings > Keyboard";
        assert_eq!(bind_hint("GNOME", &k, "", false), want);
        assert_eq!(bind_hint("ubuntu:GNOME", &k, "", false), want);
        let other = "Bind nyxov clip in your desktop's shortcut settings";
        assert_eq!(bind_hint("KDE", &k, "", false), other);
        assert_eq!(bind_hint("", &k, "", false), other);
    }
}
