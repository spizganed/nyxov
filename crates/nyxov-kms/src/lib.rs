//! What the helper `nyxov-kms` and the daemon share: the DRM ioctls, the
//! messages on their socket and the check of the terminal. `libc` only: the
//! helper has the right to read every screen.
#![cfg(target_os = "linux")]

pub mod drm;
pub mod terminal;
pub mod wire;
