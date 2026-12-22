//! What the desktop says over D-Bus: is the screen locked, and does KWin
//! draw Night Light into the picture?
//!
//! The lock state fails closed: without a clear "not locked" there is no
//! direct capture. (`nyxov-daemon` has the same signals for
//! `pause_when_locked`, but there no answer must not stop the buffer.)

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ashpd::zbus::{self, Connection, MessageStream, Proxy, proxy};
use futures_util::StreamExt;
use nyxov_core::ipc::PortalReason;

use super::{Off, lock};
use crate::wayland::portal_runtime;

/// The color temperature of KWin without Night Light.
const NEUTRAL_K: u32 = 6500;
/// How long the start waits for the first answers.
const ANSWER: Duration = Duration::from_secs(2);

/// The answer of one source of the lock state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lock {
    /// No answer yet.
    Pending,
    /// This desktop does not have the source.
    Missing,
    Open,
    Locked,
    /// It answered before, and its bus is gone.
    Lost,
}

#[derive(Debug)]
struct State {
    /// logind and the screen saver.
    locks: [Lock; 2],
    /// KWin changes the colors. `None`: no answer yet.
    warm: Option<bool>,
}

impl State {
    /// Why the picture must not be captured now.
    fn reason(&self) -> Option<PortalReason> {
        if self.locks.contains(&Lock::Locked) {
            Some(PortalReason::Locked)
        } else if self.locks.contains(&Lock::Pending)
            || self.locks.contains(&Lock::Lost)
            || !self.locks.contains(&Lock::Open)
        {
            Some(PortalReason::LockUnknown)
        } else {
            self.warm
                .is_some_and(|w| w)
                .then_some(PortalReason::NightLight)
        }
    }

    fn answered(&self) -> bool {
        !self.locks.contains(&Lock::Pending) && self.warm.is_some()
    }

    /// A source that this desktop had must answer again: it is not missing.
    fn keep_lost(&mut self, old: [Lock; 2]) {
        for (now, old) in self.locks.iter_mut().zip(old) {
            if (*now, old) == (Lock::Missing, Lock::Lost) {
                *now = Lock::Lost;
            }
        }
    }

    /// The task of the lock source `i` ended.
    fn end(&mut self, i: usize) {
        self.locks[i] = match self.locks[i] {
            Lock::Pending | Lock::Missing => Lock::Missing,
            _ => Lock::Lost,
        };
    }
}

type Shared = Arc<Mutex<State>>;

/// Follows the desktop until it drops.
pub(super) struct Desktop {
    state: Shared,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Desktop {
    /// Starts to follow, and waits a moment for the first answers.
    pub(super) fn watch() -> Self {
        let state = Arc::new(Mutex::new(State {
            locks: [Lock::Pending; 2],
            warm: None,
        }));
        let mut tasks = Vec::new();
        if let Ok(rt) = portal_runtime() {
            let s = Arc::clone(&state);
            tasks.push(rt.spawn(async move {
                let end = logind(&s).await;
                log::debug!("direct capture: logind: {end:?}");
                lock(&s).end(0);
            }));
            let s = Arc::clone(&state);
            tasks.push(rt.spawn(async move {
                let end = screen_saver(&s).await;
                log::debug!("direct capture: screen saver: {end:?}");
                lock(&s).end(1);
            }));
            let s = Arc::clone(&state);
            tasks.push(rt.spawn(async move {
                let end = night_light(&s).await;
                log::debug!("direct capture: KDE Night Light: {end:?}");
                lock(&s).warm = Some(false);
            }));
        }
        let start = Instant::now();
        while !lock(&state).answered() && start.elapsed() < ANSWER {
            std::thread::sleep(Duration::from_millis(5));
        }
        Self { state, tasks }
    }

    pub(super) fn check(&self) -> Result<(), Off> {
        match lock(&self.state).reason() {
            Some(r) => Err(Off::ForNow(r, String::new())),
            None => Ok(()),
        }
    }

    /// Watches again when a bus went away.
    pub(super) fn renew(&mut self) {
        let old = lock(&self.state).locks;
        if old.contains(&Lock::Lost) {
            *self = Self::watch();
            lock(&self.state).keep_lost(old);
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

fn locked(state: &Shared, source: usize, locked: bool) {
    lock(state).locks[source] = if locked { Lock::Locked } else { Lock::Open };
}

/// `LockedHint` of the session. Like `watch_logind` in `nyxov-daemon`.
async fn logind(state: &Shared) -> zbus::Result<()> {
    const LOGIND: &str = "org.freedesktop.login1";
    const INTERFACE: &str = "org.freedesktop.login1.Session";
    const AUTO: &str = "/org/freedesktop/login1/session/auto";
    let bus = Connection::system().await?;
    let auto = Proxy::new(&bus, LOGIND, AUTO, INTERFACE).await?;
    let id: String = auto.get_property("Id").await?;
    let manager = "org.freedesktop.login1.Manager";
    let manager = Proxy::new(&bus, LOGIND, "/org/freedesktop/login1", manager).await?;
    let path: zbus::OwnedObjectPath = manager.call("GetSession", &(id,)).await?;
    let session: Proxy = proxy::Builder::new(&bus)
        .destination(LOGIND)
        .path(path.clone())
        .interface(INTERFACE)
        .cache_properties(proxy::CacheProperties::No)
        .build()
        .await?;
    let mut changes = Proxy::new(&bus, LOGIND, path, "org.freedesktop.DBus.Properties")
        .await?
        .receive_signal("PropertiesChanged")
        .await?;
    loop {
        locked(state, 0, session.get_property("LockedHint").await?);
        if changes.next().await.is_none() {
            return Ok(());
        }
    }
}

/// The screen saver of the desktop: not every desktop sets the logind hint.
async fn screen_saver(state: &Shared) -> zbus::Result<()> {
    const SAVERS: [(&str, &str); 5] = [
        ("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver"),
        ("org.cinnamon.ScreenSaver", "/org/cinnamon/ScreenSaver"),
        ("org.mate.ScreenSaver", "/org/mate/ScreenSaver"),
        ("org.xfce.ScreenSaver", "/org/xfce/ScreenSaver"),
        // KDE
        (
            "org.freedesktop.ScreenSaver",
            "/org/freedesktop/ScreenSaver",
        ),
    ];
    let bus = Connection::session().await?;
    // Before the question, so no change is lost.
    let rule = "type='signal',member='ActiveChanged'";
    let mut signals = MessageStream::for_match_rule(rule, &bus, None).await?;
    let mut now = None;
    for (name, path) in SAVERS {
        let saver = Proxy::new(&bus, name, path, name).await?;
        // Never start a service of another desktop.
        let flags = proxy::MethodFlags::NO_AUTO_START;
        now = saver
            .call_with_flags("GetActive", flags, &())
            .await
            .unwrap_or_default();
        if now.is_some() {
            break;
        }
    }
    match now {
        Some(active) => locked(state, 1, active),
        // A signal can still come.
        None => lock(state).locks[1] = Lock::Missing,
    }
    while let Some(message) = signals.next().await {
        let message = message?;
        let header = message.header();
        let interface = header.interface();
        if interface.is_some_and(|i| i.as_str().ends_with(".ScreenSaver"))
            && let Ok(active) = message.body().deserialize()
        {
            locked(state, 1, active);
        }
    }
    Ok(())
}

/// The color temperature of KDE's Night Light.
async fn night_light(state: &Shared) -> zbus::Result<()> {
    const NAME: &str = "org.kde.KWin.NightLight";
    const PROPERTY: &str = "currentTemperature";
    let bus = Connection::session().await?;
    let kwin = Proxy::new(&bus, NAME, "/org/kde/KWin/NightLight", NAME).await?;
    let now: u32 = kwin.get_property(PROPERTY).await?;
    lock(state).warm = Some(now < NEUTRAL_K);
    let mut changes = kwin.receive_property_changed::<u32>(PROPERTY).await;
    while let Some(c) = changes.next().await {
        lock(state).warm = Some(c.get().await.is_ok_and(|k| k < NEUTRAL_K));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reason(locks: [Lock; 2], warm: bool) -> Option<PortalReason> {
        let warm = Some(warm);
        State { locks, warm }.reason()
    }

    #[test]
    fn without_a_clear_answer_there_is_no_direct_capture() {
        use Lock::*;
        assert_eq!(reason([Open, Open], false), None);
        // One source is enough, when the other never existed.
        assert_eq!(reason([Open, Missing], false), None);
        assert_eq!(reason([Missing, Open], false), None);
        for locks in [
            [Missing, Missing],
            [Pending, Pending],
            [Open, Pending],
            [Open, Lost],
            [Lost, Open],
        ] {
            let got = reason(locks, false);
            assert_eq!(got, Some(PortalReason::LockUnknown), "{locks:?}");
        }
        for locks in [[Locked, Open], [Open, Locked], [Lost, Locked]] {
            assert_eq!(reason(locks, true), Some(PortalReason::Locked));
        }
        assert_eq!(reason([Open, Open], true), Some(PortalReason::NightLight));
    }

    #[test]
    fn a_source_that_answered_and_ended_is_lost() {
        let mut s = State {
            locks: [Lock::Open, Lock::Pending],
            warm: None,
        };
        assert!(!s.answered());
        s.end(0);
        s.end(1);
        assert_eq!(s.locks, [Lock::Lost, Lock::Missing]);
        // Its bus is still gone after a new start.
        let old = s.locks;
        s.locks = [Lock::Missing, Lock::Open];
        s.keep_lost(old);
        assert_eq!(s.reason(), Some(PortalReason::LockUnknown));
    }
}
