//! Prototype: capture of the scanout buffer through KMS, without the
//! compositor. `NYXOV_KMS=<path of nyxov-kms-probe>` turns it on.
//!
//! The daemon finds the monitor's CRTC and watches the framebuffer id of its
//! primary plane; that needs no privilege. Only the buffer itself comes from
//! the probe, which runs as root (`sudo -n`).
//!
//! NVIDIA sends no vblank events by default, so the id is polled, and only
//! near each output slot ([`SlotClock`]). Nothing holds the buffer for us:
//! [`KmsCapture::copy_done`] counts the frames whose buffer may have been
//! reused during the copy.
//!
//! One monitor, no cursor. What it cannot record (HDR, rotation, an overlay
//! plane, a second monitor) or any failure ends KMS capture for the life of
//! the process: the next start uses the portal.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Sender, TrySendError};
use nyxov_kms_probe::{drm as ioc, wire};

use crate::diagnostics::{BackendKind, BufferDataType, CapturePath, Diagnostics, PathDecision};
use crate::formats::SCANOUT_FOURCCS;
use crate::frame::{CapturedFrame, FrameData, drm, fourcc_name, monotonic_ns};
use crate::pacer::FramePacer;
use crate::{CaptureError, ErrorSlot, report_error};

/// Time between two looks at the framebuffer id inside a slot window.
const POLL_NS: u64 = 500_000;
/// The window opens this long before the slot: half a refresh at 165 Hz.
const LEAD_NS: u64 = 3_000_000;
/// How often the monitor, HDR, rotation and overlay planes are checked.
const LAYOUT_NS: u64 = 2_000_000_000;
/// Time between two looks while the monitor is off.
const OFF_WAIT: Duration = Duration::from_millis(200);
/// A buffer that was not on screen for this long is let go.
const HANDLE_IDLE_NS: u64 = 5_000_000_000;
/// Frames that wait for `copy_done`. More than the consumer's queue.
const SENT_MAX: usize = 8;
const PCI_NVIDIA: &str = "0x10de";

const OBJECT_CONNECTOR: u32 = 0xc0c0_c0c0;
const OBJECT_PLANE: u32 = 0xeeee_eeee;
const CLIENT_CAP_ATOMIC: u64 = 3;
const PLANE_OVERLAY: u64 = 0;
const PLANE_PRIMARY: u64 = 1;
const ROTATE_0: u64 = 1;

/// KMS capture failed once: this process uses the portal from now on.
static GAVE_UP: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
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
            sent: 0,
            refresh_ns: 0,
        }
    }

    /// `fb` was on the plane at `now`.
    fn step(&mut self, now: u64, fb: u32) -> Step {
        // The window ends where the nearest slot is the next one.
        let nearest = self.pacer.nearest_slot(now + POLL_NS);
        if nearest > self.slot {
            self.slot = nearest;
            self.base = None;
        }
        let open = self.pacer.slot_ns(self.slot).saturating_sub(LEAD_NS);
        if now < open {
            return Step::Wait(open);
        }
        let base = *self.base.get_or_insert(fb);
        // A screen much faster than the output flips again soon: wait for
        // that. Else take the older picture at once, before its next flip.
        let wait = if self.refresh_ns * 3 / 2 < self.pacer.period_ns() {
            self.refresh_ns * 5 / 4
        } else {
            0
        };
        if fb != base || (base != self.sent && now >= open + wait) {
            Step::Take
        } else {
            Step::Wait(now + POLL_NS)
        }
    }

    /// The slot has its frame, made from `fb`.
    fn taken(&mut self, fb: u32) {
        self.sent = fb;
        self.slot += 1;
        self.base = None;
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
    plane: u32,
    refresh_ns: u64,
}

/// A plane that shows a picture on the CRTC: id, type and rotation.
type ActivePlane = (u32, u64, Option<u64>);

/// The primary plane, or why this picture cannot be captured. `None`: the
/// monitor is off.
fn pick_plane(planes: &[ActivePlane]) -> Result<Option<u32>, String> {
    if planes.iter().any(|&(_, kind, _)| kind == PLANE_OVERLAY) {
        return Err("an overlay plane is active".into());
    }
    let Some(&(id, _, rotation)) = planes.iter().find(|&&(_, kind, _)| kind == PLANE_PRIMARY)
    else {
        return Ok(None);
    };
    match rotation {
        None | Some(ROTATE_0) => Ok(Some(id)),
        Some(r) => Err(format!("the monitor is rotated ({r:#x})")),
    }
}

/// A DRM card, opened without privileges.
struct Card {
    file: File,
    index: u32,
    nvidia: bool,
}

impl Card {
    /// The first card with a monitor that is on.
    fn open() -> Result<(Self, Layout), String> {
        let mut why = "no monitor is on".to_string();
        for index in 0..16 {
            let Ok(file) = ioc::open_card(index) else {
                continue;
            };
            let vendor = format!("/sys/class/drm/card{index}/device/vendor");
            let card = Self {
                file,
                index,
                nvidia: std::fs::read_to_string(vendor).is_ok_and(|v| v.trim() == PCI_NVIDIA),
            };
            // Shows all planes, and the atomic properties (CRTC_ID).
            let mut cap = ioc::SetClientCap {
                capability: CLIENT_CAP_ATOMIC,
                value: 1,
            };
            // SAFETY: the struct of this ioctl, without pointers.
            if unsafe { ioc::ioctl(&card.file, ioc::SET_CLIENT_CAP, &mut cap) }.is_err() {
                continue;
            }
            match card.layout() {
                Ok(Some(l)) => return Ok((card, l)),
                Ok(None) => {}
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    fn ioctl<T>(&self, request: libc::Ioctl, arg: &mut T, what: &str) -> Result<(), String> {
        // SAFETY: private to `Card`: each caller passes the struct of
        // `request`, with pointers to arrays as long as their counts.
        unsafe { ioc::ioctl(&self.file, request, arg) }.map_err(|e| format!("{what}: {e}"))
    }

    fn connectors(&self) -> Result<Vec<u32>, String> {
        let mut r = ioc::CardRes::default();
        self.ioctl(ioc::GETRESOURCES, &mut r, "GETRESOURCES")?;
        let mut ids = vec![0; r.count_connectors as usize];
        let mut r = ioc::CardRes {
            connector_id_ptr: ids.as_mut_ptr() as u64,
            count_connectors: ids.len() as u32,
            ..Default::default()
        };
        self.ioctl(ioc::GETRESOURCES, &mut r, "GETRESOURCES")?;
        ids.truncate(r.count_connectors as usize);
        Ok(ids)
    }

    fn planes(&self) -> Result<Vec<u32>, String> {
        let mut r = ioc::PlaneRes::default();
        self.ioctl(ioc::GETPLANERESOURCES, &mut r, "GETPLANERESOURCES")?;
        let mut ids = vec![0; r.count_planes as usize];
        let mut r = ioc::PlaneRes {
            plane_id_ptr: ids.as_mut_ptr() as u64,
            count_planes: ids.len() as u32,
        };
        self.ioctl(ioc::GETPLANERESOURCES, &mut r, "GETPLANERESOURCES")?;
        ids.truncate(r.count_planes as usize);
        Ok(ids)
    }

    /// The values of the properties `names` of an object.
    fn props<const N: usize>(
        &self,
        obj_id: u32,
        obj_type: u32,
        names: [&str; N],
    ) -> Result<[Option<u64>; N], String> {
        const WHAT: &str = "OBJ_GETPROPERTIES";
        let query = |count_props, ids: *mut u32, values: *mut u64| {
            let mut r = ioc::ObjProperties {
                props_ptr: ids as u64,
                prop_values_ptr: values as u64,
                count_props,
                obj_id,
                obj_type,
            };
            self.ioctl(ioc::OBJ_GETPROPERTIES, &mut r, WHAT)
                .map(|()| r.count_props)
        };
        let n = query(0, std::ptr::null_mut(), std::ptr::null_mut())?;
        let (mut ids, mut values) = (vec![0u32; n as usize], vec![0u64; n as usize]);
        query(n, ids.as_mut_ptr(), values.as_mut_ptr())?;
        let mut out = [None; N];
        for (prop_id, value) in ids.into_iter().zip(values) {
            let mut p = ioc::Property {
                prop_id,
                ..Default::default()
            };
            self.ioctl(ioc::GETPROPERTY, &mut p, "GETPROPERTY")?;
            let name = p.name.split(|&b| b == 0).next().unwrap_or_default();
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

    /// The framebuffer on the plane of `l`. 0: the monitor is off, or
    /// the plane moved to another CRTC.
    fn fb(&self, l: Layout) -> Result<u32, String> {
        let p = self.plane(l.plane)?;
        Ok(if p.crtc_id == l.crtc { p.fb_id } else { 0 })
    }

    /// Finds the monitor. `None`: it is off.
    fn layout(&self) -> Result<Option<Layout>, String> {
        let mut lit = Vec::new();
        for id in self.connectors()? {
            let [crtc, hdr] =
                self.props(id, OBJECT_CONNECTOR, ["CRTC_ID", "HDR_OUTPUT_METADATA"])?;
            if let Some(crtc) = crtc.filter(|&c| c != 0) {
                lit.push((crtc as u32, hdr.is_some_and(|blob| blob != 0)));
            }
        }
        let &[(crtc_id, hdr)] = &lit[..] else {
            return match lit.len() {
                0 => Ok(None),
                n => Err(format!("{n} monitors are on, only one works")),
            };
        };
        if hdr {
            return Err("the monitor is in HDR mode".into());
        }
        let mut active = Vec::new();
        for id in self.planes()? {
            let p = self.plane(id)?;
            if p.crtc_id == crtc_id && p.fb_id != 0 {
                let [kind, rotation] = self.props(id, OBJECT_PLANE, ["type", "rotation"])?;
                active.push((id, kind.ok_or("a plane has no type")?, rotation));
            }
        }
        let Some(plane) = pick_plane(&active)? else {
            return Ok(None);
        };
        let mut crtc = ioc::Crtc {
            crtc_id,
            ..Default::default()
        };
        self.ioctl(ioc::GETCRTC, &mut crtc, "GETCRTC")?;
        Ok((crtc.mode_valid != 0).then(|| Layout {
            crtc: crtc_id,
            plane,
            refresh_ns: refresh_ns(&crtc.mode),
        }))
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

    /// The buffer now on `crtc`. `None`: there is none, or it went away.
    fn picture(&self, card: u32, crtc: u32) -> Result<Option<Picture>, String> {
        let socket = self.socket.as_ref().expect("open until the drop").as_fd();
        let request = wire::Request {
            version: wire::VERSION,
            card,
            crtc,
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
fn check_picture(a: &wire::Answer, nvidia: bool) -> Result<(), String> {
    if !SCANOUT_FOURCCS.contains(&a.fourcc) {
        return Err(format!("scanout format {}", fourcc_name(a.fourcc)));
    }
    // A buffer that was registered without its modifier reads back as
    // linear. NVIDIA scans out tiled buffers: the picture would be garbage.
    if nvidia && a.modifier == drm::MOD_LINEAR {
        return Err("the NVIDIA scanout buffer has no modifier".into());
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

/// A frame that the consumer has not copied yet.
struct Sent {
    pts_ns: u64,
    fb: u32,
    layout: Layout,
}

/// What the capture thread and the owner share.
struct Shared {
    card: Card,
    stop: AtomicBool,
    /// The consumer cannot import the buffers.
    rejected: AtomicBool,
    sent: Mutex<VecDeque<Sent>>,
    copies: AtomicU64,
    /// Copies that ended after the next flip.
    moved: AtomicU64,
    /// Copies whose buffer may have been reused ([`at_risk`]).
    at_risk: AtomicU64,
    diagnostics: Mutex<Diagnostics>,
}

/// KMS capture backend.
pub struct KmsCapture {
    fps: u32,
    shared: Arc<Shared>,
    /// Goes to the capture thread.
    probe: Option<Probe>,
    /// Fourcc and modifier of the picture at the start.
    format: (u32, u64),
    error: ErrorSlot,
    thread: Option<JoinHandle<()>>,
}

impl KmsCapture {
    /// The capture that `NYXOV_KMS` asks for, or `None`: not asked for, or
    /// it does not work here (one log line, and no other try).
    pub(crate) fn from_env(fps: u32) -> Option<Self> {
        let path = std::env::var_os("NYXOV_KMS").filter(|p| !p.is_empty())?;
        if GAVE_UP.load(Ordering::Relaxed) {
            return None;
        }
        Self::open(fps, path).inspect_err(|e| Self::give_up(e)).ok()
    }

    /// Capture starts use the portal from now on, because of `why`.
    pub fn give_up(why: &str) {
        if !GAVE_UP.swap(true, Ordering::Relaxed) {
            log::warn!("KMS capture is off: {why}; using the portal");
        }
    }

    fn open(fps: u32, path: OsString) -> Result<Self, String> {
        let (card, layout) = Card::open()?;
        let probe = Probe::spawn(&path).map_err(|e| format!("KMS probe: {e}"))?;
        let (a, _) = probe
            .picture(card.index, layout.crtc)?
            .ok_or("no picture on the monitor")?;
        check_picture(&a, card.nvidia)?;
        log::info!(
            "KMS capture: card{} {layout:?} {}x{} {} modifier {:#x}",
            card.index,
            a.width,
            a.height,
            fourcc_name(a.fourcc),
            a.modifier
        );
        Ok(Self {
            fps,
            shared: Arc::new(Shared {
                card,
                stop: AtomicBool::new(false),
                rejected: AtomicBool::new(false),
                sent: Mutex::default(),
                copies: AtomicU64::new(0),
                moved: AtomicU64::new(0),
                at_risk: AtomicU64::new(0),
                diagnostics: Mutex::new(Diagnostics {
                    backend: BackendKind::Kms,
                    ..Default::default()
                }),
            }),
            probe: Some(probe),
            format: (a.fourcc, a.modifier),
            error: ErrorSlot::default(),
            thread: None,
        })
    }

    /// Fourcc and modifier of the picture at the start. The importer must
    /// take them: this backend has no CPU frames.
    pub fn format(&self) -> (u32, u64) {
        self.format
    }

    pub(crate) fn drm_device(&self) -> Option<u64> {
        self.shared.card.file.metadata().ok().map(|m| m.rdev())
    }

    pub(crate) fn diagnostics(&self) -> Diagnostics {
        lock(&self.shared.diagnostics).clone()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub(crate) fn take_error(&self) -> Option<CaptureError> {
        crate::take_error(&self.error)
    }

    /// Starts the capture thread. Works once per value.
    pub(crate) fn start(&mut self, frames: Sender<CapturedFrame>) -> Result<(), CaptureError> {
        let probe = self.probe.take().ok_or(CaptureError::AlreadyRunning)?;
        let (shared, error, fps) = (Arc::clone(&self.shared), self.error.clone(), self.fps);
        let thread = std::thread::Builder::new()
            .name("nyxov-capture-kms".into())
            .spawn(move || {
                nyxov_core::debug::set_thread_priority("capture");
                if let Err(e) = capture_loop(&shared, &probe, fps, &frames) {
                    KmsCapture::give_up(&e);
                    report_error(&error, CaptureError::Kms(e));
                }
            })
            .map_err(CaptureError::Io)?;
        self.thread = Some(thread);
        Ok(())
    }

    pub(crate) fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.probe = None;
        let Some(t) = self.thread.take() else {
            return;
        };
        let _ = t.join();
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        log::info!(
            "KMS capture: {} frames, {} copied, {} of them after the next flip, {} at risk",
            lock(&self.shared.diagnostics).frames,
            n(&self.shared.copies),
            n(&self.shared.moved),
            n(&self.shared.at_risk),
        );
    }

    /// The consumer copied the frame with this time.
    pub(crate) fn copy_done(&self, pts_ns: u64) {
        let s = &self.shared;
        // Frames before it were dropped without a copy.
        let sent = {
            let mut q = lock(&s.sent);
            std::iter::from_fn(|| q.pop_front()).find(|f| f.pts_ns == pts_ns)
        };
        let Some(f) = sent else { return };
        let moved = s.card.fb(f.layout).is_ok_and(|fb| fb != f.fb);
        let elapsed = monotonic_ns().saturating_sub(pts_ns);
        s.copies.fetch_add(1, Ordering::Relaxed);
        s.moved.fetch_add(moved.into(), Ordering::Relaxed);
        let risk = at_risk(moved, elapsed, f.layout.refresh_ns);
        s.at_risk.fetch_add(risk.into(), Ordering::Relaxed);
    }

    /// The consumer cannot import the buffers: the capture stops with an
    /// error, and the next start uses the portal.
    pub(crate) fn reject(&self) {
        self.shared.rejected.store(true, Ordering::Relaxed);
    }
}

/// Runs until `stop`, until the consumer drops the channel (both `Ok`), or
/// until something that KMS capture cannot record.
fn capture_loop(
    s: &Shared,
    probe: &Probe,
    fps: u32,
    frames: &Sender<CapturedFrame>,
) -> Result<(), String> {
    let mut clock = SlotClock::new(fps);
    let mut handles = Handles::default();
    let mut layout = None;
    let mut checked = 0;
    while !s.stop.load(Ordering::Relaxed) {
        if s.rejected.load(Ordering::Relaxed) {
            return Err("the GPU cannot import the scanout buffer".into());
        }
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
        if let Step::Wait(until) = clock.step(seen, fb) {
            std::thread::sleep(Duration::from_nanos(until.saturating_sub(seen)));
            continue;
        }
        let Some((a, fds)) = probe.picture(s.card.index, l.crtc)? else {
            // The buffer went away between the look and the request.
            std::thread::sleep(Duration::from_nanos(POLL_NS));
            continue;
        };
        check_picture(&a, s.card.nvidia)?;
        for fd in &fds {
            let h = ioc::import(&s.card.file, fd.as_raw_fd())
                .map_err(|e| format!("PRIME_FD_TO_HANDLE: {e}"))?;
            for old in handles.touch(h, seen) {
                ioc::close_handle(&s.card.file, old);
            }
        }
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
                hold: None,
                acquire: None,
            },
        };
        {
            // Before the send: the consumer can be done at once.
            let mut q = lock(&s.sent);
            if q.len() == SENT_MAX {
                q.pop_front();
            }
            q.push_back(Sent {
                pts_ns: seen,
                fb: a.fb,
                layout: l,
            });
        }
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
    fn plane_choice() {
        let primary = (31, PLANE_PRIMARY, Some(ROTATE_0));
        let cursor = (40, 2, None);
        assert_eq!(pick_plane(&[cursor, primary]), Ok(Some(31)));
        assert_eq!(pick_plane(&[(31, PLANE_PRIMARY, None)]), Ok(Some(31)));
        // Off, or only a cursor.
        assert_eq!(pick_plane(&[]), Ok(None));
        assert_eq!(pick_plane(&[cursor]), Ok(None));
        assert!(pick_plane(&[primary, (50, PLANE_OVERLAY, None)]).is_err());
        assert!(pick_plane(&[(31, PLANE_PRIMARY, Some(2))]).is_err());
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
