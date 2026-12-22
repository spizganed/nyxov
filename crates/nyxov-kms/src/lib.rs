//! What the helper `nyxov-kms` and the daemon share: the DRM ioctls, the
//! messages on their socket, the check of the terminal and the start of it. `libc` only: the
//! helper has the right to read every screen.
#![cfg(target_os = "linux")]

pub mod client;
pub mod drm;
pub mod terminal;
pub mod wire;
