//! The helper of direct capture. The daemon starts it with one end of a
//! socket pair as fd 0. On each [`wire::Request`] it sends the buffer that is
//! on a plane: the picture or the pointer. It does nothing by itself.
//!
//! It is the only part of Nyxov with a special right: `CAP_SYS_ADMIN`,
//! because the kernel gives buffers of the screen to nobody else. So it takes
//! no arguments and three numbers, and it refuses more than it must:
//! `sandbox` gives up what it does not need, [`Helper::check`] looks at each
//! request. It cannot tell the daemon from another program of the same
//! user: whoever may run this file may read the screen.

#[cfg(target_os = "linux")]
mod sandbox;

#[cfg(target_os = "linux")]
fn main() {
    // A panic must not read files for a backtrace.
    std::panic::set_hook(Box::new(|_| exit(101)));
    // SAFETY: fd 0 stays open until the end.
    let socket = unsafe { std::os::fd::BorrowedFd::borrow_raw(0) };
    if let Err(e) = start() {
        eprintln!("nyxov-kms: {e}");
        exit(1);
    }
    exit(i32::from(serve(socket).is_err()));
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("nyxov-kms: Linux only");
}

#[cfg(target_os = "linux")]
use helper::*;

#[cfg(target_os = "linux")]
mod helper {
    use std::fs::File;
    use std::io;
    use std::os::fd::{BorrowedFd, OwnedFd};
    use std::time::{Duration, Instant};

    use nyxov_kms::drm;
    use nyxov_kms::terminal::Terminal;
    use nyxov_kms::wire::{self, Answer, Request};

    use crate::sandbox;

    /// Requests per second. A recording needs its frame rate, and one more
    /// for each new pointer image.
    const MAX_REQUESTS: u32 = 250;

    /// Ends at once. The normal exit of Rust uses forbidden system calls.
    pub fn exit(code: i32) -> ! {
        // SAFETY: no preconditions.
        unsafe { libc::_exit(code) }
    }

    pub fn start() -> io::Result<()> {
        if std::env::args_os().len() != 1 || !sandbox::is_private_socket(0) {
            return Err(io::Error::other("only the Nyxov daemon can start this"));
        }
        sandbox::limit()
    }

    /// Answers requests until the other end closes.
    pub fn serve(socket: BorrowedFd) -> io::Result<()> {
        let Some(first) = receive(socket)? else {
            return Ok(());
        };
        match Helper::open(&first) {
            Ok(h) => run(socket, h, first),
            Err(status) => refuse(socket, status),
        }
    }

    fn run(socket: BorrowedFd, mut helper: Helper, first: Request) -> io::Result<()> {
        sandbox::forbid_system_calls()?;
        let mut next = Some(first);
        while let Some(r) = next {
            match helper.answer(&r, Instant::now()) {
                Ok((answer, fds)) => wire::send(socket, &answer, &fds)?,
                Err(status) => refuse(socket, status)?,
            }
            next = receive(socket)?;
        }
        Ok(())
    }

    fn refuse(socket: BorrowedFd, status: i32) -> io::Result<()> {
        let answer = Answer {
            version: wire::VERSION,
            status,
            ..Default::default()
        };
        wire::send(socket, &answer, &[])
    }

    fn receive(socket: BorrowedFd) -> io::Result<Option<Request>> {
        match wire::recv::<Request>(socket) {
            Ok(Some((_, fds))) if !fds.is_empty() => Err(io::ErrorKind::InvalidData.into()),
            Ok(r) => Ok(r.map(|(r, _)| r)),
            Err(e) => {
                if e.kind() == io::ErrorKind::InvalidData {
                    refuse(socket, wire::WRONG_VERSION)?;
                }
                Err(e)
            }
        }
    }

    fn status(e: &io::Error) -> i32 {
        e.raw_os_error().unwrap_or(libc::EIO)
    }

    struct Helper {
        card: File,
        index: u32,
        /// Id and type of each plane.
        planes: Vec<(u32, u64)>,
        terminal: Terminal,
        limit: Limit,
    }

    impl Helper {
        /// Opens what the requests need. An error is the status to answer.
        fn open(r: &Request) -> Result<Self, i32> {
            if r.version != wire::VERSION {
                return Err(wire::WRONG_VERSION);
            }
            // SAFETY: no preconditions.
            let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
            // With setuid the card would open for everybody.
            if uid != euid || sandbox::admin(false).is_err() {
                return Err(wire::NO_RIGHT);
            }
            let terminal = Terminal::open(uid)
                .ok()
                .filter(Terminal::is_ours)
                .ok_or(wire::OTHER_TERMINAL)?;
            if r.card > 15 {
                return Err(wire::BAD_REQUEST);
            }
            let card = drm::open_card(r.card).map_err(|_| wire::BAD_REQUEST)?;
            Ok(Self {
                planes: drm::planes(&card).map_err(|e| status(&e))?,
                card,
                index: r.card,
                terminal,
                limit: Limit::default(),
            })
        }

        /// Refuses with a status what must not be answered at `now`.
        fn check(&mut self, r: &Request, now: Instant) -> Result<(), i32> {
            if r.version != wire::VERSION {
                return Err(wire::WRONG_VERSION);
            }
            if !self.limit.allows(now) {
                return Err(wire::TOO_MANY);
            }
            let known = [drm::PLANE_PRIMARY, drm::PLANE_CURSOR]
                .iter()
                .any(|&kind| self.planes.contains(&(r.plane, kind)));
            if r.card != self.index || !known {
                return Err(wire::BAD_REQUEST);
            }
            if !self.terminal.is_ours() {
                return Err(wire::OTHER_TERMINAL);
            }
            Ok(())
        }

        fn answer(&mut self, r: &Request, now: Instant) -> Result<(Answer, Vec<OwnedFd>), i32> {
            self.check(r, now)?;
            picture(&self.card, r.plane).map_err(|e| status(&e))
        }
    }

    /// Counts the requests of each second.
    #[derive(Default)]
    struct Limit {
        second: Option<Instant>,
        requests: u32,
    }

    impl Limit {
        fn allows(&mut self, now: Instant) -> bool {
            let old = |start| now.duration_since(start) >= Duration::from_secs(1);
            if self.second.is_none_or(old) {
                self.second = Some(now);
                self.requests = 0;
            }
            self.requests += 1;
            self.requests <= MAX_REQUESTS
        }
    }

    /// The framebuffer on `plane`, with one fd per color plane.
    fn picture(card: &File, plane: u32) -> io::Result<(Answer, Vec<OwnedFd>)> {
        let mut p = drm::Plane {
            plane_id: plane,
            ..Default::default()
        };
        // SAFETY: the struct of this ioctl; it reads no pointer.
        unsafe { drm::ioctl(card, drm::GETPLANE, &mut p) }?;
        if p.fb_id == 0 {
            return Err(io::Error::from_raw_os_error(wire::NO_PICTURE));
        }
        let mut fb = drm::Fb2 {
            fb_id: p.fb_id,
            ..Default::default()
        };
        sandbox::admin(true)?;
        // SAFETY: the struct of this ioctl, without pointers.
        let got = unsafe { drm::ioctl(card, drm::GETFB2, &mut fb) };
        // Never go on with the right turned on.
        if sandbox::admin(false).is_err() {
            exit(1);
        }
        got?;
        // Handle 0: the kernel hides the buffers from a caller without the
        // right.
        let fds = if fb.handles[0] == 0 {
            Err(io::Error::from_raw_os_error(wire::NO_RIGHT))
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
        let answer = Answer {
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

    #[cfg(test)]
    mod tests {
        use super::*;

        const REQUEST: Request = Request {
            version: wire::VERSION,
            card: 1,
            plane: 30,
        };

        /// A helper whose terminal is not ours. `None` without a terminal in
        /// front (`/sys/class/tty/tty0`).
        fn helper() -> Option<Helper> {
            Some(Helper {
                card: File::open("/dev/null").unwrap(),
                index: 1,
                planes: vec![
                    (30, drm::PLANE_PRIMARY),
                    (31, drm::PLANE_OVERLAY),
                    (32, drm::PLANE_CURSOR),
                ],
                terminal: Terminal::open(u32::MAX).ok()?,
                limit: Limit::default(),
            })
        }

        #[test]
        fn the_work_needs_no_forbidden_call() {
            use std::os::fd::AsFd;
            let Some(h) = helper() else { return };
            let (ours, theirs) = wire::pair().unwrap();
            for _ in 0..3 {
                wire::send(ours.as_fd(), &REQUEST, &[]).unwrap();
            }
            // The child has a copy of `ours`, so no end of the socket is
            // seen: the wrong size ends it.
            wire::send(ours.as_fd(), &Answer::default(), &[]).unwrap();
            let code = sandbox::in_child(|| {
                // SAFETY: no pointers.
                unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
                let Ok(Some(first)) = receive(theirs.as_fd()) else {
                    return 1;
                };
                2 + i32::from(run(theirs.as_fd(), h, first).is_err())
            });
            assert_eq!(code, 3);
            for want in [
                wire::OTHER_TERMINAL,
                wire::OTHER_TERMINAL,
                wire::OTHER_TERMINAL,
                wire::WRONG_VERSION,
            ] {
                let (a, _) = wire::recv::<Answer>(ours.as_fd()).unwrap().unwrap();
                assert_eq!(a.status, want);
            }
        }

        #[test]
        fn a_request_that_does_not_fit_is_refused() {
            let Some(mut h) = helper() else { return };
            let now = Instant::now();
            let mut status = |version, card, plane| {
                let r = Request {
                    version,
                    card,
                    plane,
                };
                h.check(&r, now).unwrap_err()
            };
            let v = wire::VERSION;
            assert_eq!(status(v + 1, 1, 30), wire::WRONG_VERSION);
            assert_eq!(status(0, 1, 30), wire::WRONG_VERSION);
            assert_eq!(status(v, 0, 30), wire::BAD_REQUEST, "another card");
            assert_eq!(status(v, 1, 31), wire::BAD_REQUEST, "an overlay plane");
            assert_eq!(status(v, 1, 33), wire::BAD_REQUEST, "no plane");
            assert_eq!(status(v, 1, 30), wire::OTHER_TERMINAL);
            assert_eq!(status(v, 1, 32), wire::OTHER_TERMINAL);
            for _ in 0..MAX_REQUESTS {
                let _ = h.check(&REQUEST, now);
            }
            assert_eq!(h.check(&REQUEST, now), Err(wire::TOO_MANY));
        }

        #[test]
        fn at_most_250_requests_in_a_second() {
            let start = Instant::now();
            let mut l = Limit::default();
            for i in 0..250 {
                assert!(l.allows(start + Duration::from_millis(i)));
            }
            assert!(!l.allows(start + Duration::from_millis(999)));
            assert!(l.allows(start + Duration::from_millis(1000)));
        }

        #[test]
        fn the_first_request_opens_nothing_when_it_is_wrong() {
            let old = Request {
                version: 0,
                ..REQUEST
            };
            assert_eq!(Helper::open(&old).err(), Some(wire::WRONG_VERSION));
        }
    }
}
