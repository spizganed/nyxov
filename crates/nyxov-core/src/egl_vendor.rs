//! On a PC with NVIDIA cards only, the EGL loader (glvnd) also loads Mesa and
//! LLVM, about 5 MB of private memory that nothing uses. This keeps them out of the recorder.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::gpu::{PciGpu, probe_system};
use crate::profile::Vendor;

const VAR: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";
/// The folders of glvnd, in its order.
const FILES: [&str; 2] = [
    "/etc/glvnd/egl_vendor.d/10_nvidia.json",
    "/usr/share/glvnd/egl_vendor.d/10_nvidia.json",
];
static SET: AtomicBool = AtomicBool::new(false);

fn only_nvidia(gpus: &[PciGpu]) -> bool {
    !gpus.is_empty() && gpus.iter().all(|g| g.vendor() == Some(Vendor::Nvidia))
}

/// Tells glvnd to load the EGL of NVIDIA only. Does nothing with another
/// card in the PC, without the NVIDIA driver, or when the user chose
/// the EGL drivers.
///
/// # Safety
/// No other thread may read or write the environment.
pub unsafe fn nvidia_only() {
    if std::env::var_os(VAR).is_some()
        || std::env::var_os("__EGL_VENDOR_LIBRARY_DIRS").is_some()
        || !Path::new("/proc/driver/nvidia/version").exists()
        || !only_nvidia(&probe_system())
    {
        return;
    }
    if let Some(file) = FILES.iter().find(|f| Path::new(f).is_file()) {
        // SAFETY: the caller guarantees a single thread.
        unsafe { std::env::set_var(VAR, file) };
        SET.store(true, Ordering::Relaxed);
    }
}

/// Other programs get all EGL drivers.
pub fn clean(cmd: &mut Command) {
    if SET.load(Ordering::Relaxed) {
        cmd.env_remove(VAR);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_vendor_keeps_all_drivers() {
        let gpu = |vendor_id| PciGpu {
            vendor_id,
            device_id: 1,
            vram_bytes: None,
        };
        assert!(only_nvidia(&[gpu(0x10de)]));
        assert!(only_nvidia(&[gpu(0x10de), gpu(0x10de)]));
        assert!(!only_nvidia(&[gpu(0x10de), gpu(0x8086)]));
        assert!(!only_nvidia(&[gpu(0x1002)]));
        assert!(!only_nvidia(&[]));
    }
}
