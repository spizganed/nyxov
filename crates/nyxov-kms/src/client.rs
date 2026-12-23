//! The daemon's side of the helper: starts it and asks it for pictures.

use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use crate::wire::{self, Answer, Request};

/// The helper with its right. `nyxov setup-direct-capture` puts it here: a
/// copy that only root can write, never the file of a package.
pub const INSTALLED: &str = "/usr/local/libexec/nyxov-kms";

/// Why the helper gives no picture.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// The helper is not there, or without its right.
    NotSetUp,
    /// This user, or this login, is not in the group of the helper.
    NotInGroup,
    WrongVersion,
    /// The terminal of another session is on the screen.
    OtherTerminal,
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotSetUp => "the helper is not set up",
            Self::NotInGroup => "this login may not start the helper",
            Self::WrongVersion => "the helper is of another version",
            Self::OtherTerminal => "another session is on the screen",
            Self::Other(why) => return write!(f, "helper: {why}"),
        })
    }
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::InvalidData => Self::WrongVersion,
            _ => Self::Other(e.to_string()),
        }
    }
}

/// The refusal in `status`.
fn refusal(status: i32) -> Failure {
    match status {
        wire::WRONG_VERSION => Failure::WrongVersion,
        wire::NO_RIGHT => Failure::NotSetUp,
        wire::OTHER_TERMINAL => Failure::OtherTerminal,
        e => io::Error::from_raw_os_error(e).into(),
    }
}

/// A picture with one fd per color plane.
pub type Picture = (Answer, Vec<OwnedFd>);

/// A running helper. It ends with this value.
pub struct Helper {
    socket: Option<OwnedFd>,
    child: Child,
}

impl Helper {
    /// Starts the installed helper. It dies with the calling thread. It
    /// never asks for a password: without its right it is of no use.
    pub fn start() -> Result<Self, Failure> {
        Self::start_at(Path::new(INSTALLED))
    }

    fn start_at(path: &Path) -> Result<Self, Failure> {
        let (ours, theirs) = wire::pair()?;
        let child = Command::new(path)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::from(theirs))
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => Failure::NotSetUp,
                io::ErrorKind::PermissionDenied => Failure::NotInGroup,
                _ => e.into(),
            })?;
        let helper = Self {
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
                helper.socket().as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                std::ptr::from_ref(&limit).cast(),
                size_of_val(&limit) as u32,
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(helper)
    }

    fn socket(&self) -> std::os::fd::BorrowedFd<'_> {
        self.socket.as_ref().expect("open until the drop").as_fd()
    }

    /// The buffer now on `plane`. `None`: there is none, or it went away, or
    /// there were too many requests.
    pub fn picture(&self, card: u32, plane: u32) -> Result<Option<Picture>, Failure> {
        let request = Request {
            version: wire::VERSION,
            card,
            plane,
        };
        wire::send(self.socket(), &request, &[])?;
        let Some((a, fds)) = wire::recv::<Answer>(self.socket())? else {
            return Err(Failure::Other("it ended".into()));
        };
        match a.status {
            _ if a.version != wire::VERSION => Err(Failure::WrongVersion),
            0 if !fds.is_empty() => Ok(Some((a, fds))),
            wire::NO_PICTURE | wire::TOO_MANY => Ok(None),
            status => Err(refusal(status)),
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.socket = None;
        let _ = self.child.wait();
    }
}

/// Starts the helper for a moment: does it work for this user, now?
pub fn check() -> Result<(), Failure> {
    // No plane has the number 0. The helper looks at that last.
    match Helper::start()?.picture(0, 0) {
        Err(Failure::Other(_)) | Ok(_) => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn each_failure_has_its_cause() {
        let dir = std::env::temp_dir().join(format!("nyxov-kms-client-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("helper");
        let start = || Helper::start_at(&path).map(|h| h.picture(0, 1).unwrap_err());
        assert_eq!(start().err(), Some(Failure::NotSetUp));
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        // Also for root: no execute bit at all.
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o640)).unwrap();
        assert_eq!(start().err(), Some(Failure::NotInGroup));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(refusal(wire::NO_RIGHT), Failure::NotSetUp);
        assert_eq!(refusal(wire::WRONG_VERSION), Failure::WrongVersion);
        assert_eq!(refusal(wire::OTHER_TERMINAL), Failure::OtherTerminal);
        let wrong_size = io::Error::from(io::ErrorKind::InvalidData);
        assert_eq!(Failure::from(wrong_size), Failure::WrongVersion);
    }
}
