//! Prototype: capture of the scanout buffer through KMS, without the
//! compositor. `NYXOV_KMS=<path of nyxov-kms-probe>` turns it on, on Wayland.
//! `NYXOV_KMS_MONITOR=<connector>` (`DP-2`) picks one of several monitors.
//!
//! The daemon finds the monitor's planes and watches the framebuffer id of
//! the primary plane; that needs no privilege. Only the buffers come from
//! the probe, which runs as root (`sudo -n`).
//!
//! NVIDIA sends no vblank events by default, so the id is polled, and only
//! near each output slot ([`SlotClock`]). Nothing keeps the compositor out of
//! the buffer while the GPU copies it. So the next buffer is taken only when
//! the consumer has done the last one ([`Reading`]): a buffer that waits in
//! the channel would be drawn into again.
//!
//! What KMS cannot record goes through the portal, in the same pipeline, so
//! the replay goes on: HDR, a rotated or letterboxed picture, an overlay
//! plane, several monitors without a choice, and Night Light on KDE. KWin
//! draws Night Light into the buffer: as a tint, or dimmed for the warm white
//! while the CRTC adds the tint. Both cut saturated colors off, so it cannot
//! be undone. Night light of GNOME and of the wlroots tools is a gamma ramp
//! of the CRTC, after the buffer.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use ashpd::zbus;
use crossbeam_channel::{Sender, TrySendError};
use futures_util::StreamExt;
use nyxov_kms_probe::{drm as ioc, wire};

use crate::diagnostics::{BackendKind, BufferDataType, CapturePath, Diagnostics, PathDecision};
use crate::formats::{DmaBufFormats, SCANOUT_FOURCCS};
use crate::frame::{
    BufferHold, CapturedFrame, Cursor, CursorImage, FrameData, drm, fourcc_name, monotonic_ns,
};
use crate::pacer::FramePacer;
use crate::wayland::{WaylandCapture, portal_runtime};
use crate::{Cancel, CaptureError, ErrorSlot, report_error};

/// Time between two looks at the framebuffer id inside a slot window.
const POLL_NS: u64 = 500_000;
/// The window opens this long before the slot: half a refresh at 165 Hz.
const LEAD_NS: u64 = 3_000_000;
/// How often the monitor, HDR, rotation and overlay planes are checked.
const LAYOUT_NS: u64 = 2_000_000_000;
/// Time between two looks while the monitor is off or the portal captures.
const OFF_WAIT: Duration = Duration::from_millis(200);
/// The portal keeps the capture at least this long, and twice as long each
/// time (at most `PORTAL_MAX_NS`): a picture that never fits must not make
/// the capture jump to and fro.
const PORTAL_NS: u64 = 10_000_000_000;
const PORTAL_MAX_NS: u64 = 600_000_000_000;
/// A buffer that was not on screen for this long is let go.
const HANDLE_IDLE_NS: u64 = 5_000_000_000;
const PCI_NVIDIA: &str = "0x10de";
/// The color temperature of KWin without Night Light.
const NEUTRAL_K: u32 = 6500;

const OBJECT_CONNECTOR: u32 = 0xc0c0_c0c0;
const OBJECT_PLANE: u32 = 0xeeee_eeee;
const CLIENT_CAP_ATOMIC: u64 = 3;
const PLANE_OVERLAY: u64 = 0;
const PLANE_PRIMARY: u64 = 1;
const PLANE_CURSOR: u64 = 2;
const ROTATE_0: u64 = 1;

/// KMS capture broke once: this process uses the portal from now on.
static GAVE_UP: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why KMS cannot capture.
#[derive(Debug, PartialEq, Eq)]
enum Off {
    /// The picture does not fit now. It can fit again later.
    ForNow(String),
    /// Something is missing or broken.
    ForGood(String),
}

/// An error of an ioctl or of the probe.
impl From<String> for Off {
    fn from(e: String) -> Self {
        Self::ForGood(e)
    }
}

impl std::fmt::Display for Off {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::ForNow(why) | Self::ForGood(why)) = self;
        f.write_str(why)
    }
}

/// What to do after a look at the framebuffer id.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Look again at this time.
    Wait(u64),
    /// Capture the buffer now.
    Take,
}

/// Picks the moment to capture in each output slot: the first flip that is
/// seen after the window opens, so the buffer is as fresh as possible. A
/// picture that came before the window is taken when no flip follows it.
struct SlotClock {
    pacer: FramePacer,
    slot: u64,
    /// The framebuffer at the first look in the window of `slot`.
    base: Option<u32>,
    /// The pointer was looked at in this window.
    pointer: bool,
    /// The last captured framebuffer. 0: none, so any picture is new.
    sent: u32,
    /// The shortest time between two flips. 0: unknown.
    refresh_ns: u64,
}

impl SlotClock {
    fn new(fps: u32) -> Self {
        Self {
            pacer: FramePacer::new(fps),
            slot: 0,
            base: None,
            pointer: false,
            sent: 0,
            refresh_ns: 0,
        }
    }

    /// `fb` was on the plane at `now`.
    fn step(&mut self, now: u64, fb: u32) -> Step {
        // The window ends where the nearest slot is the next one.
        let nearest = self.pacer.nearest_slot(now + POLL_NS);
        if nearest > self.slot {
            self.next(nearest);
        }
        let open = self.pacer.slot_ns(self.slot).saturating_sub(LEAD_NS);
        if now < open {
            return Step::Wait(open);
        }
        let base = *self.base.get_or_insert(fb);
        if fb != base || (base != self.sent && now >= open + self.wait_ns()) {
            Step::Take
        } else {
            Step::Wait(now + POLL_NS)
        }
    }

    /// A screen much faster than the output flips again soon: wait for
    /// that. Else take the older picture at once, before its next flip.
    fn wait_ns(&self) -> u64 {
        if self.refresh_ns * 3 / 2 < self.pacer.period_ns() {
            self.refresh_ns * 5 / 4
        } else {
            0
        }
    }

    /// After `Step::Wait` at `now`: `true` once per window, when no flip
    /// came. A pointer that moved then still gets its frame.
    fn look_at_pointer(&mut self, now: u64) -> bool {
        let open = self.pacer.slot_ns(self.slot).saturating_sub(LEAD_NS);
        let due = !self.pointer && now >= open + self.wait_ns();
        self.pointer |= due;
        due
    }

    fn next(&mut self, slot: u64) {
        self.slot = slot;
        self.base = None;
        self.pointer = false;
    }

    /// The slot has its frame, made from `fb`.
    fn taken(&mut self, fb: u32) {
        self.sent = fb;
        self.next(self.slot + 1);
    }
}

/// `true` when the buffer of a frame may have been drawn into again before
/// the copy was done: another buffer is on the plane, and there was time for
/// more than one flip.
fn at_risk(moved: bool, elapsed_ns: u64, refresh_ns: u64) -> bool {
    // The flip was seen up to one poll late.
    moved && elapsed_ns + POLL_NS >= 2 * refresh_ns
}

/// The time of one refresh.
fn refresh_ns(m: &ioc::ModeInfo) -> u64 {
    let pixels = u64::from(m.htotal) * u64::from(m.vtotal);
    (pixels * 1_000_000)
        .checked_div(u64::from(m.clock))
        .unwrap_or(0)
}

/// Where the picture of the monitor is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    crtc: u32,
    /// The primary plane.
    plane: u32,
    /// The size of the picture in its buffer.
    source: (u32, u32),
    /// The size of the monitor mode.
    mode: (u32, u32),
    refresh_ns: u64,
}

/// A primary plane that shows a picture.
#[derive(Debug, Clone, Copy)]
struct Primary {
    rotation: Option<u64>,
    /// Left, top, width and height in the buffer, in 1/65536 pixels.
    source: [u64; 4],
    /// Left, top, width and height on the monitor.
    target: [i32; 4],
}

/// The size of the picture in the buffer of `p` on a monitor of size `mode`,
/// or why it cannot be captured.
fn check_primary(p: &Primary, mode: (u32, u32)) -> Result<(u32, u32), String> {
    if let Some(r) = p.rotation.filter(|&r| r != ROTATE_0) {
        return Err(format!("the monitor is rotated ({r:#x})"));
    }
    let [x, y, w, h] = p.source;
    if x != 0 || y != 0 || (w | h) & 0xffff != 0 {
        return Err("the monitor shows a part of the buffer".into());
    }
    if p.target != [0, 0, mode.0 as i32, mode.1 as i32] {
        return Err("the picture does not fill the monitor".into());
    }
    Ok(((w >> 16) as u32, (h >> 16) as u32))
}

/// A connector: id, name and `true` with a monitor connected.
type Connector = (u32, String, bool);

/// The connectors of card `index` in `sys` (`/sys/class/drm`).
fn connectors(sys: &std::path::Path, index: u32) -> Vec<Connector> {
    let prefix = format!("card{index}-");
    std::fs::read_dir(sys)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().into_string().ok()?;
            let name = file.strip_prefix(&prefix)?.to_string();
            let read = |f: &str| std::fs::read_to_string(e.path().join(f)).ok();
            let id = read("connector_id")?.trim().parse().ok()?;
            Some((id, name, read("status")?.trim() == "connected"))
        })
        .collect()
}

/// A monitor that is on: connector name, CRTC and `true` in HDR mode.
type Lit = (String, u32, bool);

/// The CRTC of the monitor to capture. `None`: it is off.
fn pick_monitor(lit: &[Lit], wanted: Option<&str>) -> Result<Option<u32>, String> {
    let monitor = match (wanted, lit) {
        (Some(name), _) => lit.iter().find(|(n, ..)| n == name),
        (None, []) => None,
        (None, [one]) => Some(one),
        (None, many) => {
            let names: Vec<_> = many.iter().map(|(n, ..)| n.as_str()).collect();
            return Err(format!(
                "several monitors are on ({}), NYXOV_KMS_MONITOR picks one",
                names.join(", ")
            ));
        }
    };
    match monitor {
        Some((name, _, true)) => Err(format!("{name} is in HDR mode")),
        Some(&(_, crtc, _)) => Ok(Some(crtc)),
        None => Ok(None),
    }
}

/// The pointer on the monitor: the framebuffer of its plane, left, top,
/// width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pointer {
    plane: u32,
    fb: u32,
    rect: [i32; 4],
}

/// A DRM card, opened without privileges.
struct Card {
    file: File,
    index: u32,
    nvidia: bool,
    /// Id and type of each plane.
    planes: Vec<(u32, u64)>,
    /// The connector that the user picked.
    monitor: Option<String>,
    /// Property names by id. Both never change.
    names: Mutex<HashMap<u32, [u8; 32]>>,
}

impl Card {
    /// The card with the monitor: one that is on, else a connected one.
    fn find(monitor: Option<String>) -> Result<Self, String> {
        let mut dark = None;
        for index in 0..16 {
            let Ok(file) = ioc::open_card(index) else {
                continue;
            };
            let vendor = format!("/sys/class/drm/card{index}/device/vendor");
            let mut card = Self {
                file,
                index,
                nvidia: std::fs::read_to_string(vendor).is_ok_and(|v| v.trim() == PCI_NVIDIA),
                planes: Vec::new(),
                monitor: monitor.clone(),
                names: Mutex::default(),
            };
            // Shows all planes, and the atomic properties (CRTC_ID).
            let mut cap = ioc::SetClientCap {
                capability: CLIENT_CAP_ATOMIC,
                value: 1,
            };
            if card.ioctl(ioc::SET_CLIENT_CAP, &mut cap, "ATOMIC").is_err() {
                continue;
            }
            card.planes = card.read_planes()?;
            if !card.lit()?.is_empty() {
                return Ok(card);
            }
            if card.connectors().iter().any(|(.., connected)| *connected) {
                dark.get_or_insert(card);
            }
        }
        dark.ok_or_else(|| "no card with a monitor".into())
    }

    fn ioctl<T>(&self, request: libc::Ioctl, arg: &mut T, what: &str) -> Result<(), String> {
        // SAFETY: private to `Card`: each caller passes the struct of
        // `request`, with pointers to arrays as long as their counts.
        unsafe { ioc::ioctl(&self.file, request, arg) }.map_err(|e| format!("{what}: {e}"))
    }

    fn connectors(&self) -> Vec<Connector> {
        connectors(std::path::Path::new("/sys/class/drm"), self.index)
    }

    fn read_planes(&self) -> Result<Vec<(u32, u64)>, String> {
        let mut r = ioc::PlaneRes::default();
        self.ioctl(ioc::GETPLANERESOURCES, &mut r, "GETPLANERESOURCES")?;
        let mut ids = vec![0; r.count_planes as usize];
        let mut r = ioc::PlaneRes {
            plane_id_ptr: ids.as_mut_ptr() as u64,
            count_planes: ids.len() as u32,
        };
        self.ioctl(ioc::GETPLANERESOURCES, &mut r, "GETPLANERESOURCES")?;
        ids.truncate(r.count_planes as usize);
        ids.into_iter()
            .map(|id| {
                let [kind] = self.props(id, OBJECT_PLANE, ["type"])?;
                Ok((id, kind.ok_or("a plane has no type")?))
            })
            .collect()
    }

    /// The values of the properties `names` of an object.
    fn props<const N: usize>(
        &self,
        obj_id: u32,
        obj_type: u32,
        names: [&str; N],
    ) -> Result<[Option<u64>; N], String> {
        let query = |count_props, ids: *mut u32, values: *mut u64| {
            let mut r = ioc::ObjProperties {
                props_ptr: ids as u64,
                prop_values_ptr: values as u64,
                count_props,
                obj_id,
                obj_type,
            };
            self.ioctl(ioc::OBJ_GETPROPERTIES, &mut r, "OBJ_GETPROPERTIES")
                .map(|()| r.count_props as usize)
        };
        // More than any object has today. If not, ask again.
        let mut n = 64;
        let (mut ids, mut values);
        loop {
            (ids, values) = (vec![0u32; n], vec![0u64; n]);
            let got = query(n as u32, ids.as_mut_ptr(), values.as_mut_ptr())?;
            let fits = got <= n;
            n = got;
            if fits {
                break;
            }
        }
        let mut known = lock(&self.names);
        let mut out = [None; N];
        for (&prop_id, &value) in ids.iter().zip(&values).take(n) {
            let name = match known.get(&prop_id) {
                Some(name) => *name,
                None => {
                    let mut p = ioc::Property {
                        prop_id,
                        ..Default::default()
                    };
                    self.ioctl(ioc::GETPROPERTY, &mut p, "GETPROPERTY")?;
                    known.insert(prop_id, p.name);
                    p.name
                }
            };
            let name = name.split(|&b| b == 0).next().unwrap_or_default();
            if let Some(i) = names.iter().position(|n| n.as_bytes() == name) {
                out[i] = Some(value);
            }
        }
        Ok(out)
    }

    fn plane(&self, plane_id: u32) -> Result<ioc::Plane, String> {
        let mut p = ioc::Plane {
            plane_id,
            ..Default::default()
        };
        self.ioctl(ioc::GETPLANE, &mut p, "GETPLANE")?;
        Ok(p)
    }

    /// The planes of type `kind` that show a picture on `crtc`.
    fn active(&self, kind: u64, crtc: u32) -> Result<Option<ioc::Plane>, String> {
        for &(id, _) in self.planes.iter().filter(|&&(_, k)| k == kind) {
            let p = self.plane(id)?;
            if p.crtc_id == crtc && p.fb_id != 0 {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    /// The framebuffer on the plane of `l`. 0: the monitor is off, or
    /// the plane moved to another CRTC.
    fn fb(&self, l: Layout) -> Result<u32, String> {
        let p = self.plane(l.plane)?;
        Ok(if p.crtc_id == l.crtc { p.fb_id } else { 0 })
    }

    /// The visible pointer. A hidden one costs one short ioctl per plane.
    fn pointer(&self, crtc: u32) -> Result<Option<Pointer>, String> {
        let Some(p) = self.active(PLANE_CURSOR, crtc)? else {
            return Ok(None);
        };
        let names = ["CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H"];
        let rect = self.props(p.plane_id, OBJECT_PLANE, names)?;
        Ok(Some(Pointer {
            plane: p.plane_id,
            fb: p.fb_id,
            // Signed values in 64 bits.
            rect: rect.map(|v| v.unwrap_or(0) as i32),
        }))
    }

    /// The monitors that are on.
    fn lit(&self) -> Result<Vec<Lit>, String> {
        let mut lit = Vec::new();
        for (id, name, _) in self.connectors() {
            let names = ["CRTC_ID", "HDR_OUTPUT_METADATA"];
            let [crtc, hdr] = self.props(id, OBJECT_CONNECTOR, names)?;
            if let Some(crtc) = crtc.filter(|&c| c != 0) {
                lit.push((name, crtc as u32, hdr.is_some_and(|blob| blob != 0)));
            }
        }
        Ok(lit)
    }

    /// Finds the picture of the monitor. `None`: the monitor is off.
    fn layout(&self) -> Result<Option<Layout>, Off> {
        let picked = pick_monitor(&self.lit()?, self.monitor.as_deref());
        let Some(crtc_id) = picked.map_err(Off::ForNow)? else {
            return Ok(None);
        };
        if self.active(PLANE_OVERLAY, crtc_id)?.is_some() {
            return Err(Off::ForNow("an overlay plane is active".into()));
        }
        let mut crtc = ioc::Crtc {
            crtc_id,
            ..Default::default()
        };
        self.ioctl(ioc::GETCRTC, &mut crtc, "GETCRTC")?;
        let Some(plane) = self.active(PLANE_PRIMARY, crtc_id)? else {
            return Ok(None);
        };
        if crtc.mode_valid == 0 {
            return Ok(None);
        }
        let [rotation, x, y, w, h, left, top, width, height] = self.props(
            plane.plane_id,
            OBJECT_PLANE,
            [
                "rotation", "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W",
                "CRTC_H",
            ],
        )?;
        let primary = Primary {
            rotation,
            source: [x, y, w, h].map(|v| v.unwrap_or(0)),
            target: [left, top, width, height].map(|v| v.unwrap_or(0) as i32),
        };
        let mode = (u32::from(crtc.mode.hdisplay), u32::from(crtc.mode.vdisplay));
        Ok(Some(Layout {
            crtc: crtc_id,
            plane: plane.plane_id,
            source: check_primary(&primary, mode).map_err(Off::ForNow)?,
            mode,
            refresh_ns: refresh_ns(&crtc.mode),
        }))
    }
}

/// `true` when KWin changes the colors for this temperature. `None`: no
/// Night Light service, as on other desktops.
fn is_warm(temperature: Option<u32>) -> bool {
    temperature.is_some_and(|k| k < NEUTRAL_K)
}

/// Follows KDE's Night Light.
struct NightLight {
    warm: Arc<AtomicBool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl NightLight {
    fn watch() -> Self {
        const NAME: &str = "org.kde.KWin.NightLight";
        const PROPERTY: &str = "currentTemperature";
        let warm = Arc::new(AtomicBool::new(false));
        let connect = async {
            let bus = zbus::Connection::session().await?;
            let p = zbus::Proxy::new(&bus, NAME, "/org/kde/KWin/NightLight", NAME).await?;
            let now = p.get_property::<u32>(PROPERTY).await?;
            zbus::Result::Ok((p, now))
        };
        let task = portal_runtime().ok().and_then(|rt| {
            let (proxy, now) = rt
                .block_on(connect)
                .inspect_err(|e| log::debug!("KMS capture: no KDE Night Light: {e}"))
                .ok()?;
            warm.store(is_warm(Some(now)), Ordering::Relaxed);
            let warm = Arc::clone(&warm);
            Some(rt.spawn(async move {
                let mut changes = proxy.receive_property_changed::<u32>(PROPERTY).await;
                while let Some(c) = changes.next().await {
                    warm.store(is_warm(c.get().await.ok()), Ordering::Relaxed);
                }
            }))
        });
        Self { warm, task }
    }

    fn check(&self) -> Result<(), Off> {
        if self.warm.load(Ordering::Relaxed) {
            return Err(Off::ForNow("KDE Night Light colors the picture".into()));
        }
        Ok(())
    }
}

impl Drop for NightLight {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

/// The probe process. It ends when its socket closes.
struct Probe {
    socket: Option<OwnedFd>,
    child: Child,
}

impl Probe {
    fn spawn(path: &OsStr) -> std::io::Result<Self> {
        let (ours, theirs) = wire::pair()?;
        // `-n`: fail instead of asking for a password.
        let child = Command::new("sudo")
            .args(["-n", "--"])
            .arg(path)
            .stdin(Stdio::from(theirs))
            .stdout(Stdio::null())
            .spawn()?;
        let probe = Self {
            socket: Some(ours),
            child,
        };
        let limit = libc::timeval {
            tv_sec: 2,
            tv_usec: 0,
        };
        // SAFETY: a socket option with its struct and size.
        let r = unsafe {
            libc::setsockopt(
                probe.socket.as_ref().expect("just set").as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                std::ptr::from_ref(&limit).cast(),
                size_of_val(&limit) as u32,
            )
        };
        if r != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(probe)
    }

    /// The buffer now on `plane`. `None`: there is none, or it went away.
    fn picture(&self, card: u32, plane: u32) -> Result<Option<Picture>, String> {
        let socket = self.socket.as_ref().expect("open until the drop").as_fd();
        let request = wire::Request {
            version: wire::VERSION,
            card,
            plane,
        };
        let failed = |e| format!("KMS probe: {e}");
        wire::send(socket, &request, &[]).map_err(failed)?;
        let (a, fds) = wire::recv::<wire::Answer>(socket)
            .map_err(failed)?
            .ok_or("the KMS probe ended (does `sudo -n` work for it?)")?;
        match a.status {
            _ if a.version != wire::VERSION => Err("KMS probe of another version".into()),
            0 if !fds.is_empty() => Ok(Some((a, fds))),
            libc::ENOENT => Ok(None),
            e => Err(failed(std::io::Error::from_raw_os_error(e))),
        }
    }
}

type Picture = (wire::Answer, Vec<OwnedFd>);

impl Drop for Probe {
    fn drop(&mut self) {
        self.socket = None;
        let _ = self.child.wait();
    }
}

/// Why a picture cannot be captured.
fn check_picture(a: &wire::Answer, nvidia: bool) -> Result<(), Off> {
    if !SCANOUT_FOURCCS.contains(&a.fourcc) {
        let name = fourcc_name(a.fourcc);
        return Err(Off::ForNow(format!("scanout format {name}")));
    }
    // A buffer that was registered without its modifier reads back as
    // linear. NVIDIA scans out tiled buffers: the picture would be garbage.
    if nvidia && a.modifier == drm::MOD_LINEAR {
        let why = "the NVIDIA scanout buffer has no modifier";
        return Err(Off::ForGood(why.into()));
    }
    Ok(())
}

/// GEM handles that keep the buffers known: handle and time of last use.
///
/// The importer knows a buffer again by the inode of its DMA-BUF. The kernel
/// forgets the DMA-BUF of a buffer when its last GEM handle closes
/// (`drm_gem_object_handle_put_unlocked`), and the next export is a new
/// DMA-BUF with a new inode, even while the old fd is open. KWin closes its
/// handles after `ADDFB2` and the probe after each request, so we hold one.
#[derive(Default)]
struct Handles(Vec<(u32, u64)>);

impl Handles {
    /// Notes the use of `handle`. Returns the handles to close.
    fn touch(&mut self, handle: u32, now: u64) -> Vec<u32> {
        match self.0.iter_mut().find(|(h, _)| *h == handle) {
            Some(e) => e.1 = now,
            None => self.0.push((handle, now)),
        }
        self.0
            .extract_if(.., |(_, used)| now.saturating_sub(*used) > HANDLE_IDLE_NS)
            .map(|(h, _)| h)
            .collect()
    }
}

/// Copies the pointer image out of its buffer. The CPU reads video memory
/// slowly, so this runs only for a new image. Pointer buffers are linear.
fn read_pointer(a: &wire::Answer, fd: &OwnedFd, serial: u64) -> Result<CursorImage, String> {
    let linear = [drm::MOD_LINEAR, drm::MOD_INVALID].contains(&a.modifier);
    if a.fourcc != drm::ARGB8888 || !linear || a.width > 512 || a.height > 512 {
        return Err(format!(
            "{} {}x{} modifier {:#x}",
            fourcc_name(a.fourcc),
            a.width,
            a.height,
            a.modifier
        ));
    }
    let (row, rows) = (a.width as usize * 4, a.height as usize);
    let (offset, pitch) = (a.offsets[0] as usize, a.pitches[0] as usize);
    if rows == 0 || row == 0 || pitch < row {
        return Err("bad size".into());
    }
    let len = offset + pitch * rows;
    // SAFETY: a new shared mapping. The result is checked.
    let map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if map == libc::MAP_FAILED {
        return Err(format!("mmap: {}", std::io::Error::last_os_error()));
    }
    let mut pixels = vec![0u8; row * rows];
    for (y, out) in pixels.chunks_exact_mut(row).enumerate() {
        // SAFETY: `offset + y * pitch + row` is at most `len`. The kernel
        // checked at `ADDFB2` that the buffer has all rows. Another process
        // may write: a raw copy, no reference to the mapping.
        unsafe {
            let from = map.cast::<u8>().add(offset + y * pitch);
            std::ptr::copy_nonoverlapping(from, out.as_mut_ptr(), row);
        }
    }
    // SAFETY: the mapping from above.
    unsafe { libc::munmap(map, len) };
    Ok(CursorImage {
        serial,
        width: a.width,
        height: a.height,
        pixels,
    })
}

/// The last pointer image.
#[derive(Default)]
struct PointerImage {
    fb: u32,
    image: Option<Arc<CursorImage>>,
    serial: u64,
    /// The image cannot be read here: clips have no pointer.
    off: bool,
}

impl PointerImage {
    /// The pointer `p` for a frame of the monitor size `mode`.
    fn cursor(
        &mut self,
        p: Pointer,
        mode: (u32, u32),
        fetch: impl FnOnce() -> Result<Option<Picture>, String>,
    ) -> Result<Option<Cursor>, String> {
        if self.off {
            return Ok(None);
        }
        // KWin draws a new image into another buffer than the one on screen.
        if self.fb != p.fb || self.image.is_none() {
            let Some((a, fds)) = fetch()? else {
                return Ok(None);
            };
            self.serial += 1;
            match read_pointer(&a, &fds[0], self.serial) {
                Ok(i) => (self.fb, self.image) = (a.fb, Some(Arc::new(i))),
                Err(e) => {
                    log::warn!("KMS capture: clips have no mouse pointer: {e}");
                    self.off = true;
                }
            }
        }
        let (w, h) = (mode.0 as f32, mode.1 as f32);
        let [x, y, pw, ph] = p.rect.map(|v| v as f32);
        Ok(self.image.clone().map(|image| Cursor {
            image,
            rect: [x / w, y / h, pw / w, ph / h],
        }))
    }
}

/// What the capture thread and the owner share.
struct Shared {
    card: Card,
    stop: AtomicBool,
    /// Ends a portal start that waits for the dialog.
    cancel: Cancel,
    /// The consumer cannot import the buffers.
    rejected: AtomicBool,
    /// The consumer has a frame.
    reading: AtomicBool,
    copies: AtomicU64,
    /// Copies that ended after the next flip.
    moved: AtomicU64,
    /// Copies whose buffer may have been reused ([`at_risk`]).
    at_risk: AtomicU64,
    /// Frames that waited for the consumer.
    waited: AtomicU64,
    diagnostics: Mutex<Diagnostics>,
    /// What the consumer imports, for the portal.
    formats: Mutex<DmaBufFormats>,
    /// Captures while KMS cannot.
    portal: Mutex<Option<WaylandCapture>>,
}

/// Lives as long as the consumer needs the buffer of a frame. Its end lets
/// the next capture go on, and counts the frames whose buffer was at risk.
struct Reading {
    shared: Arc<Shared>,
    seen_ns: u64,
    fb: u32,
    layout: Layout,
}

impl Drop for Reading {
    fn drop(&mut self) {
        let s = &self.shared;
        let moved = s.card.fb(self.layout).is_ok_and(|fb| fb != self.fb);
        let elapsed = monotonic_ns().saturating_sub(self.seen_ns);
        let risk = at_risk(moved, elapsed, self.layout.refresh_ns);
        s.copies.fetch_add(1, Ordering::Relaxed);
        s.moved.fetch_add(moved.into(), Ordering::Relaxed);
        s.at_risk.fetch_add(risk.into(), Ordering::Relaxed);
        s.reading.store(false, Ordering::Release);
    }
}

/// KMS capture backend.
pub struct KmsCapture {
    fps: u32,
    shared: Arc<Shared>,
    /// Go to the capture thread.
    parts: Option<(Probe, NightLight)>,
    format: Option<(u32, u64)>,
    error: ErrorSlot,
    thread: Option<JoinHandle<()>>,
}

impl KmsCapture {
    /// The capture that `NYXOV_KMS` asks for, or `None`: not asked for, or
    /// it does not work here (one log line, and no other try).
    pub(crate) fn from_env(fps: u32) -> Option<Self> {
        let path = std::env::var_os("NYXOV_KMS").filter(|p| !p.is_empty())?;
        // The portal takes over while KMS cannot capture.
        if GAVE_UP.load(Ordering::Relaxed) || !crate::backend::env_set("WAYLAND_DISPLAY") {
            return None;
        }
        Self::open(fps, &path)
            .inspect_err(|e| Self::give_up(&e.to_string()))
            .ok()
    }

    /// Capture starts use the portal from now on, because of `why`.
    pub fn give_up(why: &str) {
        if !GAVE_UP.swap(true, Ordering::Relaxed) {
            log::warn!("KMS capture is off: {why}; using the portal");
        }
    }

    /// Fails only for good: what cannot be captured now, the capture thread
    /// gives to the portal.
    fn open(fps: u32, path: &OsStr) -> Result<Self, Off> {
        let monitor = std::env::var("NYXOV_KMS_MONITOR").ok();
        let card = Card::find(monitor.filter(|m| !m.is_empty()))?;
        let probe = Probe::spawn(path).map_err(|e| format!("KMS probe: {e}"))?;
        let picture = |l: Option<Layout>| {
            let Some(l) = l else { return Ok(None) };
            let Some((a, _)) = probe.picture(card.index, l.plane)? else {
                return Ok(None);
            };
            check_picture(&a, card.nvidia)?;
            log::info!(
                "KMS capture: card{} {l:?} {}x{} {} modifier {:#x}",
                card.index,
                a.width,
                a.height,
                fourcc_name(a.fourcc),
                a.modifier
            );
            Ok(Some((a.fourcc, a.modifier)))
        };
        let format = match card.layout().and_then(picture) {
            Ok(f) => f,
            Err(Off::ForNow(_)) => None,
            Err(e) => return Err(e),
        };
        Ok(Self {
            fps,
            shared: Arc::new(Shared {
                card,
                stop: AtomicBool::new(false),
                cancel: Cancel::default(),
                rejected: AtomicBool::new(false),
                reading: AtomicBool::new(false),
                copies: AtomicU64::new(0),
                moved: AtomicU64::new(0),
                at_risk: AtomicU64::new(0),
                waited: AtomicU64::new(0),
                diagnostics: Mutex::new(Diagnostics {
                    backend: BackendKind::Kms,
                    ..Default::default()
                }),
                formats: Mutex::default(),
                portal: Mutex::new(None),
            }),
            parts: Some((probe, NightLight::watch())),
            format,
            error: ErrorSlot::default(),
            thread: None,
        })
    }

    /// Fourcc and modifier of the picture at the start. The importer must
    /// take them: this backend has no CPU frames. `None`: no picture yet.
    pub fn format(&self) -> Option<(u32, u64)> {
        self.format
    }

    /// What the portal offers when it takes over.
    pub(crate) fn set_portal_formats(&mut self, formats: DmaBufFormats) {
        *lock(&self.shared.formats) = formats;
    }

    pub(crate) fn drm_device(&self) -> Option<u64> {
        match &*lock(&self.shared.portal) {
            Some(p) => p.drm_device(),
            None => self.shared.card.file.metadata().ok().map(|m| m.rdev()),
        }
    }

    pub(crate) fn diagnostics(&self) -> Diagnostics {
        match &*lock(&self.shared.portal) {
            Some(p) => p.diagnostics(),
            None => lock(&self.shared.diagnostics).clone(),
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub(crate) fn take_error(&self) -> Option<CaptureError> {
        crate::take_error(&self.error)
    }

    /// Starts the capture thread. Works once per value.
    pub(crate) fn start(&mut self, frames: Sender<CapturedFrame>) -> Result<(), CaptureError> {
        let (probe, night) = self.parts.take().ok_or(CaptureError::AlreadyRunning)?;
        let (shared, error, fps) = (Arc::clone(&self.shared), self.error.clone(), self.fps);
        let thread = std::thread::Builder::new()
            .name("nyxov-capture-kms".into())
            .spawn(move || {
                nyxov_core::debug::set_thread_priority("capture");
                if let Err(e) = run(&shared, &probe, &night, fps, &frames) {
                    report_error(&error, e);
                }
            })
            .map_err(CaptureError::Io)?;
        self.thread = Some(thread);
        Ok(())
    }

    pub(crate) fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.cancel.cancel();
        self.parts = None;
        let Some(t) = self.thread.take() else {
            return;
        };
        let _ = t.join();
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        log::info!(
            "KMS capture: {} frames, {} copied, {} of them after the next flip, {} at risk, \
             {} waited for the encoder",
            lock(&self.shared.diagnostics).frames,
            n(&self.shared.copies),
            n(&self.shared.moved),
            n(&self.shared.at_risk),
            n(&self.shared.waited),
        );
    }

    /// The consumer cannot import a buffer with `modifier`.
    pub(crate) fn report_dmabuf_failure(&self, modifier: Option<u64>) {
        match &*lock(&self.shared.portal) {
            Some(p) => p.report_dmabuf_failure(modifier),
            None => self.shared.rejected.store(true, Ordering::Relaxed),
        }
    }
}

/// Captures through KMS, and through the portal while KMS cannot, until
/// `stop`, until the consumer drops the channel, or until the portal fails.
fn run(
    s: &Arc<Shared>,
    probe: &Probe,
    night: &NightLight,
    fps: u32,
    frames: &Sender<CapturedFrame>,
) -> Result<(), CaptureError> {
    let mut keep_ns = PORTAL_NS;
    loop {
        let Err(off) = capture_loop(s, probe, night, fps, frames) else {
            return Ok(());
        };
        let back = matches!(off, Off::ForNow(_));
        if back {
            log::warn!("KMS capture pauses: {off}; using the portal");
        } else {
            KmsCapture::give_up(&off.to_string());
        }
        let mut portal = WaylandCapture::new(fps);
        portal.set_dmabuf_formats(lock(&s.formats).clone());
        match portal.start(frames.clone(), &s.cancel) {
            Err(CaptureError::Aborted) => return Ok(()),
            r => r?,
        }
        *lock(&s.portal) = Some(portal);
        let started = monotonic_ns();
        let result = loop {
            std::thread::sleep(OFF_WAIT);
            if s.stop.load(Ordering::Relaxed) {
                break Ok(false);
            }
            if let Some(p) = &*lock(&s.portal)
                && !p.is_running()
            {
                break p.take_error().map_or(Ok(false), Err);
            }
            if back
                && monotonic_ns() - started >= keep_ns
                && night.check().is_ok()
                && matches!(s.card.layout(), Ok(Some(_)))
            {
                break Ok(true);
            }
        };
        // Out of the lock first: the stop joins a thread.
        let portal = lock(&s.portal).take();
        if let Some(mut p) = portal {
            p.stop();
        }
        if !result? {
            return Ok(());
        }
        keep_ns = (keep_ns * 2).min(PORTAL_MAX_NS);
        log::info!("KMS capture goes on");
    }
}

/// Runs until `stop` or until the consumer drops the channel (both `Ok`), or
/// until something that KMS capture cannot record.
fn capture_loop(
    s: &Arc<Shared>,
    probe: &Probe,
    night: &NightLight,
    fps: u32,
    frames: &Sender<CapturedFrame>,
) -> Result<(), Off> {
    let mut clock = SlotClock::new(fps);
    let mut handles = Handles::default();
    let mut image = PointerImage::default();
    let mut pointer = None;
    let mut waits = false;
    let mut layout = None;
    let mut checked = 0;
    while !s.stop.load(Ordering::Relaxed) {
        if s.rejected.load(Ordering::Relaxed) {
            let why = "the GPU cannot import the scanout buffer";
            return Err(Off::ForGood(why.into()));
        }
        night.check()?;
        let now = monotonic_ns();
        if layout.is_none() || now - checked >= LAYOUT_NS {
            layout = s.card.layout()?;
            checked = now;
        }
        let on = match layout {
            Some(l) => Some((l, s.card.fb(l)?)).filter(|&(_, fb)| fb != 0),
            None => None,
        };
        let Some((l, fb)) = on else {
            // The monitor is off. The consumer repeats the last frame.
            layout = None;
            clock.sent = 0;
            std::thread::sleep(OFF_WAIT);
            continue;
        };
        clock.refresh_ns = l.refresh_ns;
        let seen = monotonic_ns();
        let pause = |ns| std::thread::sleep(Duration::from_nanos(ns));
        if let Step::Wait(until) = clock.step(seen, fb) {
            let moved = clock.look_at_pointer(seen) && s.card.pointer(l.crtc)? != pointer;
            if !moved {
                pause(until.saturating_sub(monotonic_ns()));
                continue;
            }
        }
        if s.reading.load(Ordering::Acquire) {
            if !waits {
                s.waited.fetch_add(1, Ordering::Relaxed);
            }
            waits = true;
            pause(POLL_NS);
            continue;
        }
        waits = false;
        let Some((a, fds)) = probe.picture(s.card.index, l.plane)? else {
            // The buffer went away between the look and the request.
            pause(POLL_NS);
            continue;
        };
        check_picture(&a, s.card.nvidia)?;
        if (a.width, a.height) != l.source {
            // A new mode or a new kind of buffer: look at the planes again.
            layout = None;
            pause(POLL_NS);
            continue;
        }
        for fd in &fds {
            let h = ioc::import(&s.card.file, fd.as_raw_fd())
                .map_err(|e| format!("PRIME_FD_TO_HANDLE: {e}"))?;
            for old in handles.touch(h, seen) {
                ioc::close_handle(&s.card.file, old);
            }
        }
        pointer = s.card.pointer(l.crtc)?;
        let cursor = match pointer {
            Some(p) => image.cursor(p, l.mode, || probe.picture(s.card.index, p.plane))?,
            None => None,
        };
        s.reading.store(true, Ordering::Release);
        let reading = Reading {
            shared: Arc::clone(s),
            seen_ns: seen,
            fb: a.fb,
            layout: l,
        };
        let planes = fds.len();
        let frame = CapturedFrame {
            width: a.width,
            height: a.height,
            format: a.fourcc,
            spa_format: None,
            pts_ns: seen,
            data: FrameData::DmaBuf {
                fds,
                offsets: a.offsets[..planes].to_vec(),
                strides: a.pitches[..planes].to_vec(),
                modifier: a.modifier,
                hold: Some(BufferHold::new(Box::new(reading))),
                acquire: None,
                cursor,
            },
        };
        let sent = frames.try_send(frame);
        // A picture that the consumer did not take must go out next time.
        clock.taken(if sent.is_ok() { a.fb } else { 0 });
        let mut d = lock(&s.diagnostics);
        d.set_format(None, Some(a.fourcc), a.width, a.height, Some(a.modifier));
        let decision = PathDecision {
            path: CapturePath::DmaBuf,
            reason: "KMS scanout buffer",
        };
        d.record_buffer(BufferDataType::DmaBuf, decision, 0);
        match sent {
            Ok(()) => d.frames += 1,
            // Only after a switch: frames of the portal still wait.
            Err(TrySendError::Full(_)) => {
                d.dropped += 1;
                d.channel_full += 1;
            }
            Err(TrySendError::Disconnected(_)) => return Ok(()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ165: u64 = 6_060_606;

    /// Runs the clock for `slots` slots against a screen that shows
    /// framebuffer `fb_at(t)` at time `t`. Returns the time and the
    /// framebuffer of each capture.
    fn run(refresh_ns: u64, slots: u64, fb_at: impl Fn(u64) -> u32) -> Vec<(u64, u32)> {
        let mut c = SlotClock::new(60);
        c.refresh_ns = refresh_ns;
        let start = c.pacer.slot_ns(1000) - c.pacer.period_ns() / 2;
        let end = start + slots * c.pacer.period_ns();
        let (mut t, mut out) = (start, Vec::new());
        while t < end {
            let fb = fb_at(t);
            match c.step(t, fb) {
                Step::Wait(until) => {
                    assert!(until > t);
                    t = until;
                }
                Step::Take => {
                    out.push((t, fb));
                    c.taken(fb);
                    t += 100_000;
                }
            }
        }
        out
    }

    fn one_per_slot(got: &[(u64, u32)], slots: u64) {
        let p = FramePacer::new(60);
        let s: Vec<u64> = got.iter().map(|&(t, _)| p.nearest_slot(t)).collect();
        assert_eq!(s, (1000..1000 + slots).collect::<Vec<_>>());
    }

    #[test]
    fn a_fast_screen_gives_one_fresh_picture_per_slot() {
        // Three buffers in turn: the id alone does not tell old from new.
        for phase in [0, 1_000_000, 5_000_000] {
            let got = run(HZ165, 60, |t| ((t + phase) / HZ165 % 3) as u32 + 1);
            one_per_slot(&got, 60);
            for (t, _) in got {
                assert!((t + phase) % HZ165 <= POLL_NS, "an old picture at {t}");
            }
        }
    }

    #[test]
    fn a_60_hz_screen_gives_one_picture_per_slot_at_any_phase() {
        let period = FramePacer::new(60).period_ns();
        for phase in (0..period).step_by(1_000_000) {
            for refresh in [period, HZ165] {
                let got = run(refresh, 30, |t| ((t + phase) / period) as u32);
                // The first slot can lose its picture to the start.
                assert!((29..=30).contains(&got.len()), "{phase}: {}", got.len());
                assert!(got.windows(2).all(|w| w[1].1 == w[0].1 + 1), "{phase}");
            }
        }
    }

    #[test]
    fn a_still_screen_gives_one_picture() {
        assert_eq!(run(HZ165, 60, |_| 7).len(), 1);
    }

    #[test]
    fn the_id_is_polled_only_near_the_slot() {
        let mut c = SlotClock::new(60);
        c.refresh_ns = HZ165;
        let slot = c.pacer.slot_ns(1000);
        let open = slot - LEAD_NS;
        assert_eq!(c.step(slot - 6_000_000, 1), Step::Wait(open));
        assert_eq!(c.step(open, 2), Step::Wait(open + POLL_NS));
        assert_eq!(c.step(open + POLL_NS, 3), Step::Take);
        c.taken(3);
        let next = c.pacer.slot_ns(1001) - LEAD_NS;
        assert_eq!(c.step(slot, 4), Step::Wait(next));
    }

    #[test]
    fn a_copy_is_at_risk_after_a_second_flip() {
        // The buffer is still on the plane.
        assert!(!at_risk(false, 10 * HZ165, HZ165));
        // One flip: the buffer was on screen until then.
        assert!(!at_risk(true, HZ165, HZ165));
        assert!(at_risk(true, 2 * HZ165, HZ165));
        assert!(at_risk(true, 2 * HZ165 - POLL_NS, HZ165));
    }

    #[test]
    fn refresh_from_the_mode() {
        let mode = |clock, htotal, vtotal| ioc::ModeInfo {
            clock,
            htotal,
            vtotal,
            ..Default::default()
        };
        // 1920x1080 at 60 Hz (CEA-861).
        assert_eq!(refresh_ns(&mode(148_500, 2200, 1125)), 16_666_666);
        assert_eq!(refresh_ns(&mode(0, 2200, 1125)), 0);
    }

    #[test]
    fn only_a_picture_that_fills_the_monitor_is_captured() {
        let size = |w: u64, h: u64| [0, 0, w << 16, h << 16];
        let full = Primary {
            rotation: Some(ROTATE_0),
            source: size(1920, 1080),
            target: [0, 0, 1920, 1080],
        };
        let mode = (1920, 1080);
        assert_eq!(check_primary(&full, mode), Ok((1920, 1080)));
        assert!(
            check_primary(
                &Primary {
                    rotation: None,
                    ..full
                },
                mode
            )
            .is_ok()
        );
        // A 4:3 game stretched over the monitor: the buffer is the picture.
        let stretched = Primary {
            source: size(1440, 1080),
            ..full
        };
        assert_eq!(check_primary(&stretched, mode), Ok((1440, 1080)));
        // The same game with black bars.
        let bars = Primary {
            target: [240, 0, 1440, 1080],
            ..stretched
        };
        assert!(check_primary(&bars, mode).is_err());
        let cropped = Primary {
            source: [8 << 16, 0, 1912 << 16, 1080 << 16],
            ..full
        };
        assert!(check_primary(&cropped, mode).is_err());
        assert!(
            check_primary(
                &Primary {
                    rotation: Some(2),
                    ..full
                },
                mode
            )
            .is_err()
        );
    }

    #[test]
    fn monitor_choice() {
        let dp = ("DP-2".to_string(), 201, false);
        let hdmi = ("HDMI-A-1".to_string(), 301, false);
        let hdr = ("DP-1".to_string(), 401, true);
        assert_eq!(pick_monitor(&[], None), Ok(None));
        assert_eq!(pick_monitor(std::slice::from_ref(&dp), None), Ok(Some(201)));
        let two = [dp, hdmi];
        assert!(
            pick_monitor(&two, None)
                .unwrap_err()
                .contains("DP-2, HDMI-A-1")
        );
        assert_eq!(pick_monitor(&two, Some("HDMI-A-1")), Ok(Some(301)));
        // The picked monitor is off.
        assert_eq!(pick_monitor(&two, Some("DP-3")), Ok(None));
        assert!(pick_monitor(&[hdr], None).is_err());
    }

    #[test]
    fn connectors_from_sysfs() {
        let dir = tempfile::tempdir().unwrap();
        for (name, id, status) in [
            ("card1-DP-2", "783\n", "connected\n"),
            ("card1-HDMI-A-1", "790\n", "disconnected\n"),
            ("card10-DP-1", "5\n", "connected\n"),
        ] {
            let d = dir.path().join(name);
            std::fs::create_dir(&d).unwrap();
            std::fs::write(d.join("connector_id"), id).unwrap();
            std::fs::write(d.join("status"), status).unwrap();
        }
        std::fs::create_dir(dir.path().join("card1")).unwrap();
        let mut got = connectors(dir.path(), 1);
        got.sort();
        let want = [
            (783, "DP-2".to_string(), true),
            (790, "HDMI-A-1".to_string(), false),
        ];
        assert_eq!(got, want);
    }

    #[test]
    fn night_light_is_every_temperature_below_neutral() {
        assert!(!is_warm(None));
        assert!(!is_warm(Some(6500)));
        assert!(is_warm(Some(6499)));
        assert!(is_warm(Some(4500)));
    }

    #[test]
    fn a_pointer_that_moved_is_looked_at_once_per_slot() {
        let mut c = SlotClock::new(60);
        c.refresh_ns = HZ165;
        let open = c.pacer.slot_ns(1000) - LEAD_NS;
        c.sent = 7;
        let mut looks = 0;
        let mut t = open;
        while t < open + 3 * c.pacer.period_ns() {
            match c.step(t, 7) {
                Step::Wait(until) => {
                    looks += u32::from(c.look_at_pointer(t));
                    t = until;
                }
                Step::Take => panic!("nothing new at {t}"),
            }
        }
        assert_eq!(looks, 3);
    }

    #[test]
    fn the_pointer_image_is_read_once_per_buffer() {
        let shm = |bytes: &[u8]| {
            use std::io::Write;
            let mut f = tempfile::tempfile().unwrap();
            f.write_all(bytes).unwrap();
            OwnedFd::from(f)
        };
        // 2x2 pixels with a pitch of 12: the last 4 bytes of a row are waste.
        let bytes: Vec<u8> = (0..24).collect();
        let a = wire::Answer {
            fb: 5,
            width: 2,
            height: 2,
            fourcc: drm::ARGB8888,
            pitches: [12, 0, 0, 0],
            ..Default::default()
        };
        let p = Pointer {
            plane: 40,
            fb: 5,
            rect: [-96, 540, 192, 108],
        };
        let mut i = PointerImage::default();
        let got = i.cursor(p, (1920, 1080), || Ok(Some((a, vec![shm(&bytes)]))));
        let got = got.unwrap().unwrap();
        let want = [&bytes[..8], &bytes[12..20]].concat();
        assert_eq!(got.image.pixels, want);
        assert_eq!(got.rect, [-0.05, 0.5, 0.1, 0.1]);
        // The same buffer: no new read.
        let again = i.cursor(p, (1920, 1080), || panic!("read again"));
        assert_eq!(again.unwrap().unwrap().image.serial, got.image.serial);
        // A tiled buffer cannot be read: no pointer, and no other try.
        let tiled = wire::Answer { modifier: 7, ..a };
        let p = Pointer { fb: 6, ..p };
        let r = i.cursor(p, (1920, 1080), || Ok(Some((tiled, vec![shm(&bytes)]))));
        assert!(i.off && r.is_ok());
        assert_eq!(i.cursor(p, (1, 1), || panic!("read again")), Ok(None));
    }

    #[test]
    fn picture_check() {
        let a = |fourcc, modifier| wire::Answer {
            fourcc,
            modifier,
            ..Default::default()
        };
        let tiled = 0x0300_0000_0060_6014;
        assert!(check_picture(&a(0x3033_4241, tiled), true).is_ok());
        assert!(check_picture(&a(drm::XRGB8888, tiled), true).is_ok());
        assert!(check_picture(&a(drm::XRGB8888, 0), true).is_err());
        assert!(check_picture(&a(drm::XRGB8888, 0), false).is_ok());
        // FP16: HDR.
        assert!(check_picture(&a(u32::from_le_bytes(*b"AB4H"), tiled), true).is_err());
    }

    #[test]
    fn handles_go_when_their_buffer_is_idle() {
        let mut h = Handles::default();
        assert!(h.touch(1, 0).is_empty());
        assert!(h.touch(2, 1).is_empty());
        assert!(h.touch(2, HANDLE_IDLE_NS).is_empty());
        assert_eq!(h.touch(2, HANDLE_IDLE_NS + 1), [1]);
        assert_eq!(h.0, [(2, HANDLE_IDLE_NS + 1)]);
    }
}
