//! The note on Linux: layer-shell on Wayland, an override-redirect window on
//! X11.

use std::any::Any;
use std::error::Error;
use std::sync::Condvar;
use std::time::Instant;

use nyxov_core::config::Corner;

use super::{Note, SLOT};
use crate::lock;

mod wayland;
mod x11;

static WAKE: Condvar = Condvar::new();

/// Interrupt [`wait`].
pub fn wake() {
    WAKE.notify_one();
}

/// Sleep until `until` or a new note. The window needs no events: the
/// compositor or the X server keeps its picture.
pub fn wait(until: Instant) {
    let mut slot = lock(&SLOT);
    while slot.next.is_none() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        slot = WAKE
            .wait_timeout(slot, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// A note on the screen: the connection that owns the window. Its drop
/// closes the connection, and with it the window and all buffers.
pub struct Window {
    _conn: Box<dyn Any>,
}

impl Window {
    pub fn open(corner: Corner, note: Note) -> Result<Self, Box<dyn Error>> {
        // No X11 window as a fallback on Wayland: XWayland windows do not
        // stay over a native Wayland game.
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let conn: Box<dyn Any> = if wayland {
            Box::new(wayland::open(corner, note)?)
        } else {
            Box::new(x11::open(corner, note)?)
        };
        Ok(Self { _conn: conn })
    }
}
