//! Prototype of the root helper for KMS capture: on each [`wire::Request`]
//! on fd 0 it sends the buffer that is on a plane (the picture or the cursor).
//! Everything that needs no privilege is in the daemon (`nyxov-capture`,
//! `kms`). The checks of the real helper (terminal, user, seccomp) are
//! missing: start it by hand for tests only.

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use nyxov_kms_probe::{drm, wire};
    use std::os::fd::AsFd;

    let stdin = std::io::stdin();
    let socket = stdin.as_fd();
    let mut card = None;
    while let Some((r, _)) = wire::recv::<wire::Request>(socket)? {
        if r.version != wire::VERSION || r.card > 15 {
            return Err(std::io::Error::other("bad request"));
        }
        if card.as_ref().is_none_or(|(n, _)| *n != r.card) {
            card = Some((r.card, drm::open_card(r.card)?));
        }
        let (_, file) = card.as_ref().expect("the card is open");
        let (answer, fds) = picture(file, r.plane).unwrap_or_else(|e| {
            let status = e.raw_os_error().unwrap_or(libc::EIO);
            let a = wire::Answer {
                version: wire::VERSION,
                status,
                ..Default::default()
            };
            (a, Vec::new())
        });
        wire::send(socket, &answer, &fds)?;
    }
    Ok(())
}

/// The framebuffer on `plane`, with one fd per color plane.
#[cfg(target_os = "linux")]
fn picture(
    card: &std::fs::File,
    plane: u32,
) -> std::io::Result<(nyxov_kms_probe::wire::Answer, Vec<std::os::fd::OwnedFd>)> {
    use nyxov_kms_probe::{drm, wire};
    use std::io::Error;

    let mut p = drm::Plane {
        plane_id: plane,
        ..Default::default()
    };
    // SAFETY: the struct of this ioctl; it reads no pointer.
    unsafe { drm::ioctl(card, drm::GETPLANE, &mut p) }?;
    if p.fb_id == 0 {
        return Err(Error::from_raw_os_error(libc::ENOENT));
    }
    let mut fb = drm::Fb2 {
        fb_id: p.fb_id,
        ..Default::default()
    };
    // SAFETY: the struct of this ioctl, without pointers.
    unsafe { drm::ioctl(card, drm::GETFB2, &mut fb) }?;
    // Handle 0: the kernel hides the buffers from a caller without rights.
    let fds = if fb.handles[0] == 0 {
        Err(Error::from_raw_os_error(libc::EPERM))
    } else {
        fb.handles
            .iter()
            .take_while(|&&h| h != 0)
            .map(|&h| drm::export(card, h))
            .collect()
    };
    // Also after an error: an open handle keeps the video memory.
    for h in drm::unique_handles(fb.handles) {
        drm::close_handle(card, h);
    }
    let answer = wire::Answer {
        version: wire::VERSION,
        status: 0,
        fb: fb.fb_id,
        width: fb.width,
        height: fb.height,
        fourcc: fb.pixel_format,
        // Without the flag the layout is unknown: DRM_FORMAT_MOD_INVALID.
        modifier: if fb.flags & drm::FB_MODIFIERS != 0 {
            fb.modifier[0]
        } else {
            (1 << 56) - 1
        },
        pitches: fb.pitches,
        offsets: fb.offsets,
    };
    Ok((answer, fds?))
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("nyxov-kms-probe: Linux only");
}
