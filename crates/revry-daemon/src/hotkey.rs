//! Global hotkeys.
//!
//! One backend runs for a session:
//! - Wayland: the `GlobalShortcuts` portal binds `save-clip` with the
//!   configured key as the preferred trigger.
//! - X11: `XGrabKey` on the root window.
//! - evdev (opt-in, `hotkey.evdev = true`): reads `/dev/input/event*`.
//!   The user must be in the `input` group. It starts only when the
//!   portal or X11 backend fails (or the session has none), so one key
//!   press never gives two clips.
//!
//! Each backend fails soft: it logs one line and points to `revry clip`
//! for a compositor bind.

use std::fmt;
use std::sync::{Arc, Mutex};

use revry_core::ipc::{HotkeyBackend, HotkeyInfo};

/// The bound key state. A backend writes it when it binds.
pub type SharedInfo = Arc<Mutex<HotkeyInfo>>;

/// Mark `hotkey` as bound. On GNOME, warn if a GNOME key binding uses
/// the same key: GNOME then takes the key before the backend sees it.
fn set_info(info: &SharedInfo, backend: HotkeyBackend, trigger: Option<String>, hotkey: &Hotkey) {
    #[cfg(target_os = "linux")]
    let hint = {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        revry_core::gnome::is_gnome(&desktop)
            .then(|| revry_core::gnome::installed_conflict(&hotkey.label()))
            .flatten()
            .map(|by| clash_hint(&hotkey.label(), &by))
    };
    #[cfg(not(target_os = "linux"))]
    let hint: Option<String> = {
        let _ = hotkey;
        None
    };
    if let Some(h) = &hint {
        log::warn!("hotkey: {h}");
    }
    *info.lock().unwrap_or_else(|e| e.into_inner()) = HotkeyInfo {
        backend,
        trigger,
        hint,
    };
}

/// The warning for a save key that the GNOME binding `by` (`schema key`)
/// also uses.
#[cfg(any(target_os = "linux", test))]
fn clash_hint(key: &str, by: &str) -> String {
    let name = by.rsplit(' ').next().unwrap_or(by);
    format!(
        "GNOME also uses {key} for {name}. \
         Pick another key in Revry setup, or remove it in GNOME Settings > Keyboard."
    )
}

#[cfg(target_os = "linux")]
/// Mark the save key as not bound and tell the user how to bind it.
/// `backend` is the one that runs without a key (`None`: no backend).
fn set_unbound(info: &SharedInfo, backend: HotkeyBackend, hotkey: &Hotkey) {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let hint = bind_hint(&desktop, hotkey, portal_app_id());
    *info.lock().unwrap_or_else(|e| e.into_inner()) = HotkeyInfo {
        backend,
        trigger: None,
        hint: Some(format!("Save key not bound. {hint}")),
    };
}

#[cfg(target_os = "linux")]
fn portal_app_id() -> &'static str {
    revry_capture::wayland::portal_app_id()
}

/// How the user binds the save key by hand on this desktop.
/// `desktop` is `XDG_CURRENT_DESKTOP`; `app_id` is the portal app id
/// (empty: the default).
pub fn bind_hint(desktop: &str, hotkey: &Hotkey, app_id: &str) -> String {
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
            k => k.to_string(),
        };
        keys.push(&key);
        format!(
            "Add to the sway config: bindsym {} exec revry clip",
            keys.join("+")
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
            "dev.revry.Revry"
        } else {
            app_id
        };
        format!(
            "Add to hyprland.conf: bind = {}, {}, global, {id}:save-clip",
            mods.join(" "),
            hotkey.key
        )
    } else if is("gnome") {
        "Install gnome-control-center, or bind revry clip in Settings > Keyboard".into()
    } else {
        "Bind revry clip in your desktop's shortcut settings".into()
    }
}

/// The callback a backend calls on a key press.
pub type Trigger = Arc<dyn Fn() + Send + Sync>;

/// Called when a backend ends without a working hotkey.
type Fallback = Box<dyn FnOnce() + Send>;

const FALLBACK_HINT: &str = "bind `revry clip` in your compositor config instead";

/// Modifier keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

/// A parsed key combination, for example `Alt+F10`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: Mods,
    /// Key name: `F1`..`F24`, `A`..`Z`, `0`..`9`, `Space`, `Print`,
    /// `Pause`, `Insert`, `Home`, `End`.
    pub key: String,
}

/// Hotkey parse error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bad hotkey: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

const NAMED: [&str; 6] = ["Space", "Print", "Pause", "Insert", "Home", "End"];

fn normalize_key(k: &str) -> Option<String> {
    let up = k.to_ascii_uppercase();
    if up.len() == 1 && up.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Some(up);
    }
    if let Some(n) = up.strip_prefix('F')
        && let Ok(n) = n.parse::<u8>()
        && (1..=24).contains(&n)
    {
        return Some(format!("F{n}"));
    }
    NAMED
        .iter()
        .find(|n| n.eq_ignore_ascii_case(k))
        .map(|n| n.to_string())
}

impl Hotkey {
    /// Parse `Mod+Mod+Key`. Case does not matter.
    pub fn parse(s: &str) -> Result<Self, ParseError> {
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        let (key, mods_in) = parts
            .split_last()
            .filter(|(k, _)| !k.is_empty())
            .ok_or_else(|| ParseError(s.into()))?;
        let mut mods = Mods::default();
        for m in mods_in {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "alt" => mods.alt = true,
                "shift" => mods.shift = true,
                "super" | "logo" | "meta" | "win" => mods.logo = true,
                _ => return Err(ParseError(format!("{s}: unknown modifier {m}"))),
            }
        }
        let key = normalize_key(key).ok_or_else(|| ParseError(format!("{s}: unknown key")))?;
        Ok(Self { mods, key })
    }

    /// The key as text, for example `Ctrl+Shift+S`.
    pub fn label(&self) -> String {
        let mut out = Vec::new();
        for (on, name) in [
            (self.mods.ctrl, "Ctrl"),
            (self.mods.alt, "Alt"),
            (self.mods.shift, "Shift"),
            (self.mods.logo, "Super"),
        ] {
            if on {
                out.push(name);
            }
        }
        out.push(&self.key);
        out.join("+")
    }

    /// The trigger in the XDG "shortcuts" format, for example `ALT+F10`.
    pub fn portal_trigger(&self) -> String {
        let mut out = Vec::new();
        for (on, name) in [
            (self.mods.ctrl, "CTRL"),
            (self.mods.alt, "ALT"),
            (self.mods.shift, "SHIFT"),
            (self.mods.logo, "LOGO"),
        ] {
            if on {
                out.push(name.to_string());
            }
        }
        let key = if self.key.len() == 1 {
            self.key.to_ascii_lowercase()
        } else {
            self.key.clone()
        };
        out.push(key);
        out.join("+")
    }

    /// The X11 keysym of the key.
    pub fn x11_keysym(&self) -> u32 {
        let k = self.key.as_str();
        if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
            return 0xffbe + n - 1;
        }
        match k {
            "Space" => 0x20,
            "Print" => 0xff61,
            "Pause" => 0xff13,
            "Insert" => 0xff63,
            "Home" => 0xff50,
            "End" => 0xff57,
            // Letters use the lower case keysym; digits are ASCII.
            _ => u32::from(k.as_bytes()[0].to_ascii_lowercase()),
        }
    }

    /// The Linux input key code (`KEY_*`) of the key, if it has one.
    pub fn evdev_code(&self) -> Option<u16> {
        let k = self.key.as_str();
        if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
            return match n {
                1..=10 => Some(58 + n),
                11 => Some(87),
                12 => Some(88),
                13..=24 => Some(183 + n - 13),
                _ => None,
            };
        }
        let rows: [(&str, u16); 3] = [("QWERTYUIOP", 16), ("ASDFGHJKL", 30), ("ZXCVBNM", 44)];
        if k.len() == 1 {
            let c = k.as_bytes()[0];
            if c.is_ascii_digit() {
                return Some(if c == b'0' {
                    11
                } else {
                    u16::from(c - b'1') + 2
                });
            }
            for (row, base) in rows {
                if let Some(i) = row.bytes().position(|b| b == c) {
                    return Some(base + i as u16);
                }
            }
            return None;
        }
        match k {
            "Space" => Some(57),
            "Print" => Some(99),
            "Pause" => Some(119),
            "Insert" => Some(110),
            "Home" => Some(102),
            "End" => Some(107),
            _ => None,
        }
    }
}

/// Handle to open the desktop GlobalShortcuts configuration UI on demand.
#[derive(Clone, Default)]
pub struct ConfigureHandle {
    #[cfg(target_os = "linux")]
    portal: Arc<Mutex<Option<Arc<portal::PortalSession>>>>,
    #[cfg(target_os = "windows")]
    win: Arc<Mutex<Option<win::WinHotkey>>>,
}

impl ConfigureHandle {
    /// Ask the desktop portal to show its native shortcut picker for Revry.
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
/// backend runs on its own thread.
pub fn start(
    spec: &str,
    evdev: bool,
    trigger: Trigger,
    info: SharedInfo,
    configure: ConfigureHandle,
) {
    let hotkey = match Hotkey::parse(spec) {
        Ok(h) => h,
        Err(e) => {
            log::warn!("hotkey: {e}; {FALLBACK_HINT}");
            return;
        }
    };
    #[cfg(target_os = "linux")]
    {
        let env = |n: &str| std::env::var_os(n).is_some_and(|v| !v.is_empty());
        let fallback: Fallback = if evdev {
            let (h, t, i) = (hotkey.clone(), Arc::clone(&trigger), Arc::clone(&info));
            Box::new(move || evdev::spawn(h, t, i))
        } else {
            Box::new(|| {})
        };
        if env("WAYLAND_DISPLAY") {
            portal::spawn(hotkey, trigger, info, configure.portal, fallback);
        } else if env("DISPLAY") {
            x11::spawn(hotkey, trigger, info, fallback);
        } else {
            log::info!("hotkey: no Wayland or X11 session; {FALLBACK_HINT}");
            set_unbound(&info, HotkeyBackend::None, &hotkey);
            fallback();
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = evdev;
        win::spawn(hotkey, trigger, info, configure.win);
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (hotkey, evdev, trigger, info, configure);
        log::info!("hotkey: no backend on this platform; {FALLBACK_HINT}");
    }
}

#[cfg(target_os = "windows")]
mod win {
    use std::sync::{Arc, Mutex, mpsc};

    use revry_core::ipc::{HotkeyBackend, HotkeyInfo};
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
        UnregisterHotKey, VK_END, VK_F1, VK_HOME, VK_INSERT, VK_PAUSE, VK_SNAPSHOT, VK_SPACE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMessageW, MSG, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
    };

    use super::{Hotkey, Mods, SharedInfo, Trigger, set_info};

    const HOTKEY_ID: i32 = 1;

    pub(super) struct WinHotkey {
        thread_id: u32,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for WinHotkey {
        fn drop(&mut self) {
            // SAFETY: thread_id is from GetCurrentThreadId on our live message-loop thread.
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            if let Some(h) = self.handle.take() {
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

    fn win32_vk(key: &str) -> Option<u32> {
        if let Some(n) = key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok())
            && (1..=24).contains(&n)
        {
            return Some(u32::from(VK_F1.0) + n - 1);
        }
        if key.len() == 1 {
            let b = key.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                return Some(u32::from(b.to_ascii_uppercase()));
            }
        }
        match key {
            "Space" => Some(u32::from(VK_SPACE.0)),
            "Print" => Some(u32::from(VK_SNAPSHOT.0)),
            "Pause" => Some(u32::from(VK_PAUSE.0)),
            "Insert" => Some(u32::from(VK_INSERT.0)),
            "Home" => Some(u32::from(VK_HOME.0)),
            "End" => Some(u32::from(VK_END.0)),
            _ => None,
        }
    }

    pub(super) fn spawn(
        hotkey: Hotkey,
        trigger: Trigger,
        info: SharedInfo,
        slot: Arc<Mutex<Option<WinHotkey>>>,
    ) {
        let Some(vk) = win32_vk(&hotkey.key) else {
            log::warn!("hotkey: unsupported Windows key {}", hotkey.key);
            *info.lock().unwrap_or_else(|e| e.into_inner()) = HotkeyInfo {
                backend: HotkeyBackend::None,
                trigger: None,
                hint: Some(format!(
                    "Save key not bound: unsupported key {}",
                    hotkey.key
                )),
            };
            return;
        };
        let mods = win32_mods(hotkey.mods);
        let (tx, rx) = mpsc::sync_channel::<Result<u32, String>>(1);

        let Ok(handle) = std::thread::Builder::new()
            .name("revry-hotkey-win".into())
            .spawn(move || {
                // SAFETY: registering a hotkey on this dedicated thread's message queue.
                if let Err(e) = unsafe { RegisterHotKey(None, HOTKEY_ID, mods, vk) } {
                    let msg = format!("RegisterHotKey({}) failed: {e}", hotkey.label());
                    log::warn!("hotkey: {msg}");
                    *info.lock().unwrap_or_else(|e| e.into_inner()) = HotkeyInfo {
                        backend: HotkeyBackend::None,
                        trigger: None,
                        hint: Some(format!(
                            "Save key not bound ({msg}). Pick another key in Revry setup."
                        )),
                    };
                    let _ = tx.send(Err(msg));
                    return;
                }
                set_info(&info, HotkeyBackend::Windows, Some(hotkey.label()), &hotkey);
                // SAFETY: GetCurrentThreadId has no preconditions.
                let tid = unsafe { GetCurrentThreadId() };
                let _ = tx.send(Ok(tid));

                let mut msg = MSG::default();
                loop {
                    // SAFETY: msg is a valid stack MSG; NULL hwnd receives thread messages.
                    let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if ret.0 <= 0 {
                        break;
                    }
                    if msg.message == WM_HOTKEY && msg.wParam.0 == HOTKEY_ID as usize {
                        trigger();
                    }
                }
                // SAFETY: unregistering the hotkey registered on this thread.
                unsafe {
                    let _ = UnregisterHotKey(None, HOTKEY_ID);
                }
            })
        else {
            log::warn!("hotkey: failed to spawn Windows hotkey thread");
            return;
        };

        if let Ok(Ok(thread_id)) = rx.recv() {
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

    use super::{FALLBACK_HINT, Fallback, Hotkey, SharedInfo, Trigger, set_info, set_unbound};
    use revry_core::ipc::HotkeyBackend;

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
            revry_capture::wayland::portal_runtime().map_err(|e| format!("portal runtime: {e}"))?;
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

    pub fn spawn(
        hotkey: Hotkey,
        trigger: Trigger,
        info: SharedInfo,
        slot: SessionSlot,
        fallback: Fallback,
    ) {
        let r = std::thread::Builder::new()
            .name("revry-hotkey-portal".into())
            .spawn(move || {
                // ashpd shares one D-Bus connection with the capture code,
                // so use the same process-wide runtime.
                let rt = match revry_capture::wayland::portal_runtime() {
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
                    let result = rt.block_on(run(&hotkey, &trigger, &info, &slot, &mut connected));
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    set_unbound(&info, HotkeyBackend::None, &hotkey);
                    if connected {
                        ever_connected = true;
                        backoff = Duration::from_secs(2);
                    } else if !ever_connected {
                        startup_failures += 1;
                    }
                    let delay = next_retry_delay(ever_connected, startup_failures, &mut backoff);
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
            if s.id() == "save-clip" {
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
            }
        }
    }

    async fn run(
        hotkey: &Hotkey,
        trigger: &Trigger,
        info: &SharedInfo,
        slot: &SessionSlot,
        connected: &mut bool,
    ) -> ashpd::Result<()> {
        let portal = GlobalShortcuts::new().await?;
        let session = portal
            .create_session(CreateSessionOptions::default())
            .await?;
        let wanted = hotkey.portal_trigger();
        let shortcut =
            NewShortcut::new("save-clip", "Save a Revry clip").preferred_trigger(wanted.as_str());
        let bound = portal
            .bind_shortcuts(&session, &[shortcut], None, BindShortcutsOptions::default())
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
                    if a.shortcut_id() == "save-clip" {
                        trigger();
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
    use x11rb::protocol::xproto::{ConnectionExt, GrabMode, ModMask};

    use super::{FALLBACK_HINT, Fallback, Hotkey, SharedInfo, Trigger, set_info, set_unbound};
    use revry_core::ipc::HotkeyBackend;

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

    pub fn spawn(hotkey: Hotkey, trigger: Trigger, info: SharedInfo, fallback: Fallback) {
        let r = std::thread::Builder::new()
            .name("revry-hotkey-x11".into())
            .spawn(move || {
                if let Err(e) = run(&hotkey, &trigger, &info) {
                    log::warn!("hotkey x11: {e}; {FALLBACK_HINT}");
                }
                set_unbound(&info, HotkeyBackend::None, &hotkey);
                fallback();
            });
        if let Err(e) = r {
            log::warn!("hotkey x11: thread: {e}");
        }
    }

    fn run(
        hotkey: &Hotkey,
        trigger: &Trigger,
        info: &SharedInfo,
    ) -> Result<(), Box<dyn std::error::Error>> {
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
        let sym = hotkey.x11_keysym();
        let index = map
            .keysyms
            .chunks(per)
            .position(|syms| syms.contains(&sym))
            .ok_or("the key has no keycode in this keymap")?;
        let keycode = min + index as u8;
        let mut mods = ModMask::from(0u16);
        for (on, m) in [
            (hotkey.mods.ctrl, ModMask::CONTROL),
            (hotkey.mods.alt, ModMask::M1),
            (hotkey.mods.shift, ModMask::SHIFT),
            (hotkey.mods.logo, ModMask::M4),
        ] {
            if on {
                mods |= m;
            }
        }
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
            )?
            .check()?;
        }
        log::info!("hotkey x11: grabbed {}", hotkey.portal_trigger());
        set_info(info, HotkeyBackend::X11, Some(hotkey.label()), hotkey);
        let mut filter = PressFilter::default();
        loop {
            match conn.wait_for_event()? {
                Event::KeyPress(_) if filter.press() => trigger(),
                Event::KeyRelease(_) => filter.release(),
                _ => {}
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod evdev {
    use std::io::Read;

    use super::{FALLBACK_HINT, Hotkey, Mods, SharedInfo, Trigger, set_info};
    use revry_core::ipc::HotkeyBackend;

    const EV_KEY: u16 = 1;
    /// `struct input_event`: timeval, then type, code, value.
    const EVENT_SIZE: usize = std::mem::size_of::<libc::timeval>() + 8;

    pub fn spawn(hotkey: Hotkey, trigger: Trigger, info: SharedInfo) {
        let Some(code) = hotkey.evdev_code() else {
            log::warn!("hotkey evdev: no key code for {}", hotkey.key);
            return;
        };
        let devices: Vec<_> = std::fs::read_dir("/dev/input")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("event"))
            })
            .collect();
        let mut opened = 0;
        for path in devices {
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            opened += 1;
            let (hotkey, trigger) = (hotkey.clone(), trigger.clone());
            let _ = std::thread::Builder::new()
                .name("revry-hotkey-evdev".into())
                .spawn(move || read_loop(file, code, hotkey.mods, &trigger));
        }
        if opened == 0 {
            log::warn!(
                "hotkey evdev: cannot open /dev/input/event* (join the `input` group); {FALLBACK_HINT}"
            );
        } else {
            log::info!("hotkey evdev: reading {opened} devices");
            set_info(&info, HotkeyBackend::Evdev, Some(hotkey.label()), &hotkey);
        }
    }

    fn read_loop(mut file: std::fs::File, code: u16, want: Mods, trigger: &Trigger) {
        let mut held = Mods::default();
        let mut buf = [0u8; EVENT_SIZE];
        while file.read_exact(&mut buf).is_ok() {
            let t = EVENT_SIZE - 8;
            let ty = u16::from_ne_bytes([buf[t], buf[t + 1]]);
            let c = u16::from_ne_bytes([buf[t + 2], buf[t + 3]]);
            let value = i32::from_ne_bytes([buf[t + 4], buf[t + 5], buf[t + 6], buf[t + 7]]);
            if ty != EV_KEY {
                continue;
            }
            let down = value != 0;
            match c {
                29 | 97 => held.ctrl = down,
                56 | 100 => held.alt = down,
                42 | 54 => held.shift = down,
                125 | 126 => held.logo = down,
                _ if c == code && value == 1 && held == want => trigger(),
                _ => {}
            }
        }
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

    #[test]
    fn clash_hint_names_the_gnome_action() {
        assert_eq!(
            super::clash_hint(
                "Alt+F10",
                "org.gnome.desktop.wm.keybindings toggle-maximized"
            ),
            "GNOME also uses Alt+F10 for toggle-maximized. Pick another key in Revry \
             setup, or remove it in GNOME Settings > Keyboard."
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
            bind_hint("sway", &k, ""),
            "Add to the sway config: bindsym Ctrl+Alt+s exec revry clip"
        );
        let super_f = Hotkey::parse("Super+F10").unwrap();
        assert_eq!(
            bind_hint("sway", &super_f, ""),
            "Add to the sway config: bindsym Mod4+F10 exec revry clip"
        );
        assert_eq!(
            bind_hint("Hyprland", &Hotkey::parse("Alt+F10").unwrap(), ""),
            "Add to hyprland.conf: bind = ALT, F10, global, dev.revry.Revry:save-clip"
        );
        assert_eq!(
            bind_hint("Hyprland", &Hotkey::parse("Ctrl+Shift+F9").unwrap(), "x.Y"),
            "Add to hyprland.conf: bind = CTRL SHIFT, F9, global, x.Y:save-clip"
        );
        let want = "Install gnome-control-center, or bind revry clip in Settings > Keyboard";
        assert_eq!(bind_hint("GNOME", &k, ""), want);
        assert_eq!(bind_hint("ubuntu:GNOME", &k, ""), want);
        let other = "Bind revry clip in your desktop's shortcut settings";
        assert_eq!(bind_hint("KDE", &k, ""), other);
        assert_eq!(bind_hint("", &k, ""), other);
    }
}
