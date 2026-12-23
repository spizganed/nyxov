//! The DRM ioctls of the direct capture (`drm.h`, `drm_mode.h`).

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};

#[repr(C)]
#[derive(Default)]
pub struct GemClose {
    pub handle: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct PrimeHandle {
    pub handle: u32,
    pub flags: u32,
    pub fd: i32,
}

#[repr(C)]
#[derive(Default)]
pub struct SetClientCap {
    pub capability: u64,
    pub value: u64,
}

#[repr(C)]
#[derive(Default)]
pub struct ModeInfo {
    /// Pixel clock in kHz.
    pub clock: u32,
    pub hdisplay: u16,
    pub hsync_start: u16,
    pub hsync_end: u16,
    pub htotal: u16,
    pub hskew: u16,
    pub vdisplay: u16,
    pub vsync_start: u16,
    pub vsync_end: u16,
    pub vtotal: u16,
    pub vscan: u16,
    pub vrefresh: u32,
    pub flags: u32,
    pub kind: u32,
    pub name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
pub struct Crtc {
    pub set_connectors_ptr: u64,
    pub count_connectors: u32,
    pub crtc_id: u32,
    /// The framebuffer of the primary plane.
    pub fb_id: u32,
    pub x: u32,
    pub y: u32,
    pub gamma_size: u32,
    pub mode_valid: u32,
    pub mode: ModeInfo,
}

#[repr(C)]
#[derive(Default)]
pub struct PlaneRes {
    pub plane_id_ptr: u64,
    pub count_planes: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct Plane {
    pub plane_id: u32,
    pub crtc_id: u32,
    pub fb_id: u32,
    pub possible_crtcs: u32,
    pub gamma_size: u32,
    pub count_format_types: u32,
    pub format_type_ptr: u64,
}

#[repr(C)]
#[derive(Default)]
pub struct ObjProperties {
    pub props_ptr: u64,
    pub prop_values_ptr: u64,
    pub count_props: u32,
    pub obj_id: u32,
    pub obj_type: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct Property {
    pub values_ptr: u64,
    pub enum_blob_ptr: u64,
    pub prop_id: u32,
    pub flags: u32,
    pub name: [u8; 32],
    pub count_values: u32,
    pub count_enum_blobs: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct Fb2 {
    pub fb_id: u32,
    pub width: u32,
    pub height: u32,
    pub pixel_format: u32,
    pub flags: u32,
    pub handles: [u32; 4],
    pub pitches: [u32; 4],
    pub offsets: [u32; 4],
    pub modifier: [u64; 4],
}

/// `DRM_MODE_FB_MODIFIERS`: `Fb2::modifier` is valid.
pub const FB_MODIFIERS: u32 = 1 << 1;

const fn ioc(dir: u32, nr: u32, size: usize) -> libc::Ioctl {
    ((dir << 30) | ((size as u32) << 16) | ((b'd' as u32) << 8) | nr) as libc::Ioctl
}

const fn iowr<T>(nr: u32) -> libc::Ioctl {
    ioc(3, nr, size_of::<T>())
}

pub const DROP_MASTER: libc::Ioctl = ioc(0, 0x1f, 0);
pub const GEM_CLOSE: libc::Ioctl = ioc(1, 0x09, size_of::<GemClose>());
pub const SET_CLIENT_CAP: libc::Ioctl = ioc(1, 0x0d, size_of::<SetClientCap>());
pub const PRIME_HANDLE_TO_FD: libc::Ioctl = iowr::<PrimeHandle>(0x2d);
pub const PRIME_FD_TO_HANDLE: libc::Ioctl = iowr::<PrimeHandle>(0x2e);
pub const GETCRTC: libc::Ioctl = iowr::<Crtc>(0xa1);
pub const GETPROPERTY: libc::Ioctl = iowr::<Property>(0xaa);
pub const GETPLANERESOURCES: libc::Ioctl = iowr::<PlaneRes>(0xb5);
pub const GETPLANE: libc::Ioctl = iowr::<Plane>(0xb6);
pub const OBJ_GETPROPERTIES: libc::Ioctl = iowr::<ObjProperties>(0xb9);
pub const GETFB2: libc::Ioctl = iowr::<Fb2>(0xce);

/// Runs `request` with `arg`, again after a signal.
///
/// # Safety
/// `T` is the C struct of `request`, and the pointers in `arg` (with their
/// counts) are valid for the kernel to write.
pub unsafe fn ioctl<T>(card: &File, request: libc::Ioctl, arg: &mut T) -> io::Result<()> {
    loop {
        // SAFETY: see the function contract.
        if unsafe { libc::ioctl(card.as_raw_fd(), request, arg as *mut T) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// The major number of DRM devices.
const DRM_MAJOR: u32 = 226;
/// `DRM_MODE_OBJECT_PLANE`
pub const OBJECT_PLANE: u32 = 0xeeee_eeee;
const CLIENT_CAP_ATOMIC: u64 = 3;
/// Values of the plane property `type`.
pub const PLANE_OVERLAY: u64 = 0;
pub const PLANE_PRIMARY: u64 = 1;
pub const PLANE_CURSOR: u64 = 2;

/// Opens `/dev/dri/card<n>` and gives up DRM master at once: the first
/// opener of a card without a master becomes master, and a compositor that
/// starts later could not take it.
pub fn open_card(n: u32) -> io::Result<File> {
    let card = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(format!("/dev/dri/card{n}"))?;
    let m = card.metadata()?;
    if !m.file_type().is_char_device() || m.rdev() != libc::makedev(DRM_MAJOR, n) {
        return Err(io::Error::from_raw_os_error(libc::ENODEV));
    }
    // SAFETY: the ioctl has no argument. It fails when we are not master.
    unsafe { libc::ioctl(card.as_raw_fd(), DROP_MASTER) };
    Ok(card)
}

/// Id and type of each plane. Turns the atomic properties on, which also
/// shows the primary and cursor planes.
pub fn planes(card: &File) -> io::Result<Vec<(u32, u64)>> {
    let mut cap = SetClientCap {
        capability: CLIENT_CAP_ATOMIC,
        value: 1,
    };
    // SAFETY: the struct of this ioctl, without pointers.
    unsafe { ioctl(card, SET_CLIENT_CAP, &mut cap) }?;
    let mut ids = [0u32; 256];
    let mut r = PlaneRes {
        plane_id_ptr: ids.as_mut_ptr() as u64,
        count_planes: ids.len() as u32,
    };
    // SAFETY: the struct of this ioctl; room for `count_planes` ids.
    unsafe { ioctl(card, GETPLANERESOURCES, &mut r) }?;
    let ids = ids.iter().take(r.count_planes as usize);
    ids.map(|&id| Ok((id, plane_type(card, id)?))).collect()
}

fn plane_type(card: &File, plane: u32) -> io::Result<u64> {
    let (mut ids, mut values) = ([0u32; 128], [0u64; 128]);
    let mut r = ObjProperties {
        props_ptr: ids.as_mut_ptr() as u64,
        prop_values_ptr: values.as_mut_ptr() as u64,
        count_props: ids.len() as u32,
        obj_id: plane,
        obj_type: OBJECT_PLANE,
    };
    // SAFETY: the struct of this ioctl; room for `count_props` values.
    unsafe { ioctl(card, OBJ_GETPROPERTIES, &mut r) }?;
    for (&prop_id, &value) in ids.iter().zip(&values).take(r.count_props as usize) {
        let mut p = Property {
            prop_id,
            ..Default::default()
        };
        // SAFETY: the struct of this ioctl; with counts of 0 it writes
        // through no pointer.
        unsafe { ioctl(card, GETPROPERTY, &mut p) }?;
        if p.name.starts_with(b"type\0") {
            return Ok(value);
        }
    }
    Err(io::Error::from_raw_os_error(libc::ENODATA))
}

/// A new DMA-BUF fd of the GEM `handle`.
pub fn export(card: &File, handle: u32) -> io::Result<OwnedFd> {
    let mut p = PrimeHandle {
        handle,
        flags: libc::O_CLOEXEC as u32,
        fd: -1,
    };
    // SAFETY: the struct of this ioctl, without pointers.
    unsafe { ioctl(card, PRIME_HANDLE_TO_FD, &mut p) }?;
    // SAFETY: a new fd that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(p.fd) })
}

/// The GEM handle of a DMA-BUF in this card file. The same DMA-BUF gives
/// the same handle until it is closed.
pub fn import(card: &File, fd: RawFd) -> io::Result<u32> {
    let mut p = PrimeHandle {
        fd,
        ..Default::default()
    };
    // SAFETY: the struct of this ioctl, without pointers.
    unsafe { ioctl(card, PRIME_FD_TO_HANDLE, &mut p) }?;
    Ok(p.handle)
}

pub fn close_handle(card: &File, handle: u32) {
    let mut c = GemClose { handle, pad: 0 };
    // SAFETY: the struct of this ioctl, without pointers.
    let _ = unsafe { ioctl(card, GEM_CLOSE, &mut c) };
}

/// The handles to close after `GETFB2`: planes in one buffer share a
/// handle, and it must be closed once only.
pub fn unique_handles(handles: [u32; 4]) -> impl Iterator<Item = u32> {
    (0..4)
        .filter(move |&i| handles[i] != 0 && !handles[..i].contains(&handles[i]))
        .map(move |i| handles[i])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    /// Values that a C program printed from the kernel headers (64-bit).
    #[test]
    fn structs_and_requests_match_the_kernel_headers() {
        assert_eq!(size_of::<ModeInfo>(), 68);
        assert_eq!(offset_of!(ModeInfo, htotal), 10);
        assert_eq!(offset_of!(ModeInfo, vtotal), 20);
        assert_eq!(offset_of!(Crtc, fb_id), 16);
        assert_eq!(offset_of!(Crtc, mode_valid), 32);
        assert_eq!(offset_of!(Crtc, mode), 36);
        assert_eq!(offset_of!(Plane, format_type_ptr), 24);
        assert_eq!(offset_of!(ObjProperties, obj_type), 24);
        assert_eq!(offset_of!(Property, name), 24);
        assert_eq!(offset_of!(Fb2, handles), 20);
        assert_eq!(offset_of!(Fb2, modifier), 72);
        // The request numbers hold the struct sizes.
        for (request, want) in [
            (DROP_MASTER, 0x641f_u32),
            (GEM_CLOSE, 0x4008_6409),
            (SET_CLIENT_CAP, 0x4010_640d),
            (PRIME_HANDLE_TO_FD, 0xc00c_642d),
            (PRIME_FD_TO_HANDLE, 0xc00c_642e),
            (GETCRTC, 0xc068_64a1),
            (GETPROPERTY, 0xc040_64aa),
            (GETPLANERESOURCES, 0xc010_64b5),
            (GETPLANE, 0xc020_64b6),
            (OBJ_GETPROPERTIES, 0xc020_64b9),
            (GETFB2, 0xc068_64ce),
        ] {
            assert_eq!(request as u32, want);
        }
    }

    #[test]
    fn a_shared_handle_is_closed_once() {
        let u = |h| unique_handles(h).collect::<Vec<_>>();
        assert_eq!(u([7, 7, 9, 7]), [7, 9]);
        assert_eq!(u([5, 0, 0, 0]), [5]);
        assert!(u([0; 4]).is_empty());
    }
}
