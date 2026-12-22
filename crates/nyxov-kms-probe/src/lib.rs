//! What the KMS probe and the daemon share: the DRM ioctls and the messages
//! on their socket. `libc` only: the probe runs as root.
#![cfg(target_os = "linux")]

pub mod drm;
pub mod wire;
