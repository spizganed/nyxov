//! The note as a layer-shell surface (KWin, Hyprland, sway, COSMIC). GNOME
//! has no layer-shell: no note there.

use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, FromRawFd};

use nyxov_core::config::Corner;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_output::{self, WlOutput},
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use crate::overlay::{MARGIN, Note, draw};

struct State {
    /// The highest scale of all monitors.
    scale: i32,
    /// The serial of the first `configure`.
    configured: Option<u32>,
    closed: bool,
}

/// Show `note` on the monitor that the compositor picks (the focused one).
pub fn open(corner: Corner, note: Note) -> Result<Connection, Box<dyn Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let shell: ZwlrLayerShellV1 = globals
        .bind(&qh, 1..=1, ())
        .map_err(|_| "the compositor has no layer-shell")?;
    // 3: `set_buffer_scale`.
    let compositor: WlCompositor = globals.bind(&qh, 3..=3, ())?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ())?;
    for output in globals.contents().clone_list() {
        // 2: the `scale` event.
        if output.interface == "wl_output" && output.version >= 2 {
            globals
                .registry()
                .bind::<WlOutput, _, _>(output.name, 2, &qh, ());
        }
    }
    let mut state = State {
        scale: 1,
        configured: None,
        closed: false,
    };
    queue.roundtrip(&mut state)?;

    // The monitor is not known yet. On one with a lower scale the compositor
    // shrinks the picture, so it is sharp on all.
    let scale = state.scale;
    let image = draw(note, scale as f32)?;
    let surface = compositor.create_surface(&qh, ());
    // An empty input region: the mouse goes through.
    surface.set_input_region(Some(&compositor.create_region(&qh, ())));
    let layer =
        shell.get_layer_surface(&surface, None, Layer::Overlay, "nyxov-note".into(), &qh, ());
    layer.set_size((image.width / scale) as u32, (image.height / scale) as u32);
    layer.set_anchor(match corner {
        Corner::TopLeft => Anchor::Top | Anchor::Left,
        Corner::TopRight => Anchor::Top | Anchor::Right,
        Corner::BottomLeft => Anchor::Bottom | Anchor::Left,
        Corner::BottomRight => Anchor::Bottom | Anchor::Right,
    });
    let margin = MARGIN as i32;
    layer.set_margin(margin, margin, margin, margin);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    // The first commit has no picture. It asks for the `configure`.
    surface.commit();
    let serial = loop {
        if state.closed {
            return Err("the compositor closed the note".into());
        }
        if let Some(serial) = state.configured {
            break serial;
        }
        queue.blocking_dispatch(&mut state)?;
    };
    layer.ack_configure(serial);

    let file = memfd(&image.pixels)?;
    let pool = shm.create_pool(file.as_fd(), image.pixels.len() as i32, &qh, ());
    let buffer = pool.create_buffer(
        0,
        image.width,
        image.height,
        image.width * 4,
        wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    surface.set_buffer_scale(scale);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, image.width, image.height);
    surface.commit();
    // Sends all, and reports a protocol error.
    queue.roundtrip(&mut state)?;
    Ok(conn)
}

/// `bytes` in anonymous shared memory.
fn memfd(bytes: &[u8]) -> std::io::Result<File> {
    // SAFETY: the name is a valid C string.
    let fd = unsafe { libc::memfd_create(c"nyxov-note".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is open, and nothing else owns it.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(bytes)?;
    Ok(file)
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Scale { factor } = event {
            state.scale = state.scale.max(factor);
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                state.configured = Some(serial);
            }
            zwlr_layer_surface_v1::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore ZwlrLayerShellV1);
delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore WlRegion);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
