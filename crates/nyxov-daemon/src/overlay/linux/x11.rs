//! The note on X11: an override-redirect window with an alpha channel, on
//! the monitor of the focused window.

use std::error::Error;

use nyxov_capture::x11::{Region, active_monitor};
use nyxov_core::config::Corner;
use x11rb::connection::Connection;
use x11rb::protocol::shape::SK;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ColormapAlloc, ConnectionExt as _, CreateGCAux, CreateWindowAux, ImageFormat,
    VisualClass, WindowClass,
};
use x11rb::rust_connection::RustConnection;

use crate::overlay::{MARGIN, Note, draw, place};

pub fn open(corner: Corner, note: Note) -> Result<RustConnection, Box<dyn Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen];
    let root = screen.root;
    let visual = screen
        .allowed_depths
        .iter()
        .filter(|d| d.depth == 32)
        .flat_map(|d| &d.visuals)
        .find(|v| v.class == VisualClass::TRUE_COLOR)
        .ok_or("the X server has no visual with alpha")?
        .visual_id;
    let monitor = active_monitor(&conn, root).unwrap_or(Region {
        x: 0,
        y: 0,
        width: screen.width_in_pixels,
        height: screen.height_in_pixels,
    });

    let resources = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            1 << 16,
        )?
        .reply()?
        .value;
    let scale = scale(&String::from_utf8_lossy(&resources));
    let image = draw(note, scale)?;
    let (width, height) = (image.width as u16, image.height as u16);
    let (x, y) = place(
        corner,
        [
            monitor.x.into(),
            monitor.y.into(),
            monitor.width.into(),
            monitor.height.into(),
        ],
        (image.width, image.height),
        (MARGIN * scale) as i32,
    );

    // The picture is the background of the window: the server paints it,
    // also after another window was over it.
    let pixmap = conn.generate_id()?;
    conn.create_pixmap(32, pixmap, root, width, height)?;
    let gc = conn.generate_id()?;
    conn.create_gc(gc, pixmap, &CreateGCAux::new())?;
    conn.put_image(
        ImageFormat::Z_PIXMAP,
        pixmap,
        gc,
        width,
        height,
        0,
        0,
        0,
        32,
        &image.pixels,
    )?
    .check()?;

    let colormap = conn.generate_id()?;
    conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;
    let window = conn.generate_id()?;
    conn.create_window(
        32,
        window,
        root,
        x as i16,
        y as i16,
        width,
        height,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &CreateWindowAux::new()
            .background_pixmap(pixmap)
            // Needed with a depth that is not the one of the root.
            .border_pixel(0)
            .colormap(colormap)
            .override_redirect(1),
    )?
    .check()?;

    // An empty input shape: the mouse goes through.
    conn.xfixes_query_version(5, 0)?.reply()?;
    let region = conn.generate_id()?;
    conn.xfixes_create_region(region, &[])?;
    conn.xfixes_set_window_shape_region(window, SK::INPUT, 0, 0, region)?
        .check()?;
    conn.map_window(window)?.check()?;
    Ok(conn)
}

/// The scale of the desktop, from the `Xft.dpi` line of the X resources.
fn scale(resources: &str) -> f32 {
    resources
        .lines()
        .find_map(|l| l.strip_prefix("Xft.dpi:")?.trim().parse::<f32>().ok())
        .map_or(1.0, |dpi| (dpi / 96.0).clamp(1.0, 4.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_comes_from_the_x_resources() {
        assert_eq!(scale(""), 1.0);
        assert_eq!(scale("Xft.antialias:\t1\nXft.dpi:\t144\n"), 1.5);
        assert_eq!(scale("Xft.dpi: bad"), 1.0);
        assert_eq!(scale("Xft.dpi:\t10"), 1.0);
    }
}
