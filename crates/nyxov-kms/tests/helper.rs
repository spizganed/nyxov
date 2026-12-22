//! Runs the real helper without its right: it must refuse, and never hang.
#![cfg(target_os = "linux")]

use std::os::fd::{AsFd, OwnedFd};
use std::process::{Child, Command, Stdio};

use nyxov_kms::wire::{self, Answer, Request};

fn command() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nyxov-kms"));
    c.stderr(Stdio::null());
    c
}

fn start() -> (OwnedFd, Child) {
    let (ours, theirs) = wire::pair().unwrap();
    (ours, command().stdin(theirs).spawn().unwrap())
}

const REQUEST: Request = Request {
    version: wire::VERSION,
    card: 0,
    plane: 1,
};

#[test]
fn it_starts_only_with_a_private_socket_and_no_arguments() {
    let code = |c: &mut Command| c.status().unwrap().code();
    assert_eq!(code(command().stdin(Stdio::null())), Some(1));
    let (_stream, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    assert_eq!(code(command().stdin(OwnedFd::from(theirs))), Some(1));
    let (_ours, theirs) = wire::pair().unwrap();
    assert_eq!(code(command().arg("--help").stdin(theirs)), Some(1));
}

#[test]
fn it_ends_when_the_socket_closes() {
    let (ours, mut child) = start();
    drop(ours);
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[test]
fn another_version_or_size_is_answered_and_ends_it() {
    let answer = |ours: &OwnedFd| wire::recv::<Answer>(ours.as_fd()).unwrap().unwrap();
    let (ours, mut child) = start();
    let old = Request {
        version: wire::VERSION + 1,
        ..REQUEST
    };
    wire::send(ours.as_fd(), &old, &[]).unwrap();
    let (a, fds) = answer(&ours);
    assert_eq!((a.version, a.status), (wire::VERSION, wire::WRONG_VERSION));
    assert!(fds.is_empty());
    assert_eq!(child.wait().unwrap().code(), Some(0));

    let (ours, mut child) = start();
    wire::send(ours.as_fd(), &Answer::default(), &[]).unwrap();
    assert_eq!(answer(&ours).0.status, wire::WRONG_VERSION);
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

#[test]
fn a_request_with_a_file_ends_it() {
    let (ours, mut child) = start();
    let file = OwnedFd::from(std::fs::File::open("/dev/null").unwrap());
    wire::send(ours.as_fd(), &REQUEST, &[file]).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1));
    assert!(wire::recv::<Answer>(ours.as_fd()).unwrap().is_none());
}

#[test]
fn without_the_right_there_is_no_picture() {
    // SAFETY: no preconditions.
    if unsafe { libc::getuid() } == 0 {
        return;
    }
    let (ours, mut child) = start();
    wire::send(ours.as_fd(), &REQUEST, &[]).unwrap();
    let (a, fds) = wire::recv::<Answer>(ours.as_fd()).unwrap().unwrap();
    assert_eq!(a.status, wire::NO_RIGHT);
    assert!(fds.is_empty());
    assert_eq!(child.wait().unwrap().code(), Some(0));
}
