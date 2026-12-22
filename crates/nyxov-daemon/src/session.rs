//! Tells the daemon when the session is locked or idle, for
//! `pause_when_locked`. The desktop decides what idle is. Each watcher
//! blocks on a signal, so it costs nothing in between.

use std::sync::Weak;

use crate::Daemon;

/// The sources of [`Daemon::set_away`], one bit each: the buffer waits
/// until all of them report the user back.
pub(crate) const SESSION: u8 = 1;
#[cfg(any(target_os = "linux", test))]
pub(crate) const SCREEN_SAVER: u8 = 2;

/// Report to the daemon. False when it is gone.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn report(daemon: &Weak<Daemon>, source: u8, away: bool) -> bool {
    daemon.upgrade().map(|d| d.set_away(source, away)).is_some()
}

/// [`report`] only when `away` differs from `last`. The signals also come
/// for other changes, and a repeated "away" would undo a resume by hand.
#[cfg(target_os = "linux")]
pub(crate) fn report_change(
    daemon: &Weak<Daemon>,
    source: u8,
    last: &mut Option<bool>,
    away: bool,
) -> bool {
    if last.replace(away) == Some(away) {
        return daemon.strong_count() > 0;
    }
    report(daemon, source, away)
}

/// Start the watchers. They run until the process ends.
#[cfg(target_os = "linux")]
pub(crate) fn spawn(daemon: Weak<Daemon>) {
    type Watch = fn(&Weak<Daemon>) -> zbus::Result<()>;
    let watchers: [(&str, u8, Watch); 2] = [
        ("nyxov-session", SESSION, watch_logind),
        ("nyxov-saver", SCREEN_SAVER, watch_screen_saver),
    ];
    for (name, source, watch) in watchers {
        let daemon = daemon.clone();
        let r = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                if let Err(e) = watch(&daemon) {
                    log::warn!("{name}: no lock state from here: {e}");
                }
                // The bus went away: never leave the buffer stuck.
                report(&daemon, source, false);
            });
        if let Err(e) = r {
            log::warn!("{name}: thread: {e}");
        }
    }
}

/// `LockedHint` and `IdleHint` of the logind session.
#[cfg(target_os = "linux")]
fn watch_logind(daemon: &Weak<Daemon>) -> zbus::Result<()> {
    use zbus::blocking::{Connection, Proxy, proxy};

    const LOGIND: &str = "org.freedesktop.login1";
    const INTERFACE: &str = "org.freedesktop.login1.Session";
    let conn = Connection::system()?;
    // `auto` is the session of the caller, or the graphical session of the
    // user when a systemd user service runs the daemon. Signals come from
    // the real path only.
    let auto = Proxy::new(
        &conn,
        LOGIND,
        "/org/freedesktop/login1/session/auto",
        INTERFACE,
    )?;
    let id: String = auto.get_property("Id")?;
    let path: zbus::zvariant::OwnedObjectPath = Proxy::new(
        &conn,
        LOGIND,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )?
    .call("GetSession", &(id,))?;
    let session: Proxy = proxy::Builder::new(&conn)
        .destination(LOGIND)?
        .path(path.clone())?
        .interface(INTERFACE)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()?;
    let mut changes = Proxy::new(&conn, LOGIND, path, "org.freedesktop.DBus.Properties")?
        .receive_signal("PropertiesChanged")?;
    let mut last = None;
    loop {
        let away = session.get_property::<bool>("LockedHint")?
            || session.get_property::<bool>("IdleHint")?;
        if !report_change(daemon, SESSION, &mut last, away) || changes.next().is_none() {
            return Ok(());
        }
    }
}

/// `ActiveChanged` of the screen saver: `org.freedesktop.ScreenSaver` (KDE)
/// or the one of the desktop (`org.gnome`, `org.cinnamon`, ...). Not every
/// desktop sets the logind hints.
#[cfg(target_os = "linux")]
fn watch_screen_saver(daemon: &Weak<Daemon>) -> zbus::Result<()> {
    let conn = zbus::blocking::Connection::session()?;
    let signals = zbus::blocking::MessageIterator::for_match_rule(
        "type='signal',member='ActiveChanged'",
        &conn,
        None,
    )?;
    let mut last = None;
    for msg in signals {
        let msg = msg?;
        let header = msg.header();
        if !header
            .interface()
            .is_some_and(|i| i.as_str().ends_with(".ScreenSaver"))
        {
            continue;
        }
        if let Ok(active) = msg.body().deserialize::<bool>()
            && !report_change(daemon, SCREEN_SAVER, &mut last, active)
        {
            break;
        }
    }
    Ok(())
}

/// Start the watcher: a hidden window that Windows tells about lock and
/// unlock. It runs until the process ends.
#[cfg(target_os = "windows")]
pub(crate) fn spawn(daemon: Weak<Daemon>) {
    let r = std::thread::Builder::new()
        .name("nyxov-session".into())
        .spawn(move || {
            if let Err(e) = win::watch(daemon) {
                log::warn!("nyxov-session: no lock state: {e}");
            }
        });
    if let Err(e) = r {
        log::warn!("nyxov-session: thread: {e}");
    }
}

#[cfg(target_os = "windows")]
mod win {
    use std::cell::RefCell;
    use std::sync::Weak;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_WTSSESSION_CHANGE, WNDCLASSW, WTS_SESSION_LOCK,
        WTS_SESSION_UNLOCK,
    };
    use windows::core::w;

    use super::{Daemon, SESSION, report};

    thread_local! {
        /// The daemon of the window on this thread.
        static DAEMON: RefCell<Weak<Daemon>> = const { RefCell::new(Weak::new()) };
    }

    /// The hotkey window cannot do this: it exists only for mouse keys, and
    /// its system class drops messages that Windows sends, not posts.
    pub(super) fn watch(daemon: Weak<Daemon>) -> windows::core::Result<()> {
        DAEMON.set(daemon);
        // SAFETY: the class name is static and `wndproc` has the ABI of a
        // window procedure. The window belongs to this thread, which runs
        // its message loop; `msg` is a valid stack value.
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            let class = w!("nyxov-session");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                class,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?;
            WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION)?;
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_WTSSESSION_CHANGE {
            let daemon = DAEMON.with_borrow(Weak::clone);
            match wparam.0 as u32 {
                WTS_SESSION_LOCK => _ = report(&daemon, SESSION, true),
                WTS_SESSION_UNLOCK => _ = report(&daemon, SESSION, false),
                _ => {}
            }
            return LRESULT(0);
        }
        // SAFETY: the arguments come from Windows unchanged.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) fn spawn(_daemon: Weak<Daemon>) {}
