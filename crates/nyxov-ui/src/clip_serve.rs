//! A file list on the clipboard without `wl-copy` or `xclip`: a thread of the
//! window owns the selection and hands the list out, until another program
//! copies something or Nyxov closes. The tools go first, because their copy
//! outlives the window.

use std::error::Error;
use std::io::Write;
use std::sync::mpsc;
use std::time::Duration;

const MIME: &str = "text/uri-list";
type Ready = mpsc::Sender<bool>;

/// Puts `list` (`text/uri-list`) on the clipboard. `false`: this desktop
/// has no way to do it.
pub fn serve(list: String) -> bool {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("nyxov-clipboard".into())
        .spawn(move || {
            // GNOME has no such protocol, but hands the clipboard of XWayland
            // on to Wayland programs.
            let r = match wayland {
                true => wayland::serve(list.clone(), &tx).or_else(|e| {
                    log::info!("clipboard: {e}, trying X11");
                    x11(list.as_bytes(), &tx)
                }),
                false => x11(list.as_bytes(), &tx),
            };
            if let Err(e) = r {
                log::info!("clipboard: {e}");
            }
        });
    spawned.is_ok() && rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false)
}

/// The protocol for clipboard managers: it needs no window with the focus.
/// KDE, wlroots desktops and COSMIC have it.
mod wayland {
    use super::*;
    use std::os::fd::OwnedFd;
    use std::sync::Arc;
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
    use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};
    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1::{self as device, ExtDataControlDeviceV1},
        ext_data_control_manager_v1::ExtDataControlManagerV1,
        ext_data_control_offer_v1::ExtDataControlOfferV1,
        ext_data_control_source_v1::{self as source, ExtDataControlSourceV1},
    };

    struct State {
        list: Arc<[u8]>,
        over: bool,
    }

    pub(super) fn serve(list: String, ready: &Ready) -> Result<(), Box<dyn Error>> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let manager: ExtDataControlManagerV1 = globals.bind(&qh, 1..=1, ())?;
        let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
        let source = manager.create_data_source(&qh, ());
        source.offer(MIME.into());
        let device = manager.get_data_device(&seat, &qh, ());
        device.set_selection(Some(&source));
        let mut state = State {
            list: list.into_bytes().into(),
            over: false,
        };
        queue.roundtrip(&mut state)?;
        let _ = ready.send(!state.over);
        while !state.over {
            queue.blocking_dispatch(&mut state)?;
        }
        Ok(())
    }

    impl Dispatch<ExtDataControlSourceV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &ExtDataControlSourceV1,
            event: source::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                source::Event::Send { fd, .. } => send(fd, Arc::clone(&state.list)),
                source::Event::Cancelled => state.over = true,
                _ => {}
            }
        }
    }

    /// The reader can be slow or stuck, so it gets a thread of its own.
    fn send(fd: OwnedFd, list: Arc<[u8]>) {
        let _ = std::thread::Builder::new()
            .name("nyxov-paste".into())
            .spawn(move || drop(std::fs::File::from(fd).write_all(&list)));
    }

    impl Dispatch<ExtDataControlDeviceV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &ExtDataControlDeviceV1,
            event: device::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                // What others copied: not needed.
                device::Event::DataOffer { id } => id.destroy(),
                device::Event::Finished => state.over = true,
                _ => {}
            }
        }

        event_created_child!(State, ExtDataControlDeviceV1, [
            device::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
        ]);
    }

    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: wayland_client::protocol::wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    delegate_noop!(State: ignore WlSeat);
    delegate_noop!(State: ignore ExtDataControlOfferV1);
    delegate_noop!(State: ExtDataControlManagerV1);
}

fn x11(list: &[u8], ready: &Ready) -> Result<(), Box<dyn Error>> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::*;
    use x11rb::wrapper::ConnectionExt as _;

    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let atom = |name: &str| -> Result<Atom, Box<dyn Error>> {
        Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
    };
    let (clipboard, targets, mime) = (atom("CLIPBOARD")?, atom("TARGETS")?, atom(MIME)?);
    let window = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new(),
    )?
    .check()?;
    conn.set_selection_owner(window, clipboard, x11rb::CURRENT_TIME)?
        .check()?;
    let ours = conn.get_selection_owner(clipboard)?.reply()?.owner == window;
    let _ = ready.send(ours);
    if !ours {
        return Ok(());
    }
    loop {
        match conn.wait_for_event()? {
            Event::SelectionClear(_) => break,
            Event::SelectionRequest(r) => {
                // Old programs give no property and mean the target.
                let property = match r.property {
                    0 => r.target,
                    p => p,
                };
                let known = if r.target == targets {
                    conn.change_property32(
                        PropMode::REPLACE,
                        r.requestor,
                        property,
                        AtomEnum::ATOM,
                        &[targets, mime],
                    )?;
                    true
                } else if r.target == mime {
                    conn.change_property8(PropMode::REPLACE, r.requestor, property, mime, list)?;
                    true
                } else {
                    false
                };
                let answer = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: r.time,
                    requestor: r.requestor,
                    selection: r.selection,
                    target: r.target,
                    property: if known { property } else { 0 },
                };
                conn.send_event(false, r.requestor, EventMask::NO_EVENT, answer)?;
                conn.flush()?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Run it once more with `WAYLAND_DISPLAY=` for X11.
    #[test]
    #[ignore = "needs a desktop, wl-paste and xclip, and takes the clipboard"]
    fn another_program_reads_the_list() {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        for list in ["file:///tmp/a%20b.mp4\r\n", "file:///tmp/c.mp4\r\n"] {
            assert!(super::serve(list.into()));
            let mut paste = match wayland {
                true => std::process::Command::new("wl-paste"),
                false => std::process::Command::new("xclip"),
            };
            match wayland {
                true => paste.args(["-n", "-t", super::MIME]),
                false => paste.args(["-o", "-selection", "clipboard", "-t", super::MIME]),
            };
            let out = paste.output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), list.trim());
        }
    }
}
