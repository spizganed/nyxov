//! The GPU import in a process of its own: it counts the file descriptors and
//! the memory of the whole process.
//! `cargo test -p nyxov-encode --test gpu_import -- --ignored --nocapture`.
#![cfg(target_os = "linux")]

use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

use nyxov_core::{ProfileSet, Vendor};
use nyxov_encode::gpu::{DmaBuf, DmaBufPlane, Importer};
use nyxov_encode::{BackendPreference, Encoder};

#[path = "common/gbm.rs"]
mod gbm;
use gbm::{XRGB8888, dmabuf, gpu_buffer};

/// Each test counts what the whole process holds, so they run one by one.
static ALONE: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

/// The video memory of this process.
fn vram() -> Option<String> {
    let out = Command::new("nvidia-smi")
        .args([
            "--query-compute-apps=pid,used_memory",
            "--format=csv,noheader",
        ])
        .output()
        .unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    let pid = std::process::id().to_string();
    out.lines()
        .find(|l| l.split(',').next() == Some(&pid))
        .map(str::to_owned)
}

/// The heap and the share of the mapped files (PSS) of this process in MB.
fn memory() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap();
    let mb = |key: &str| -> u64 {
        let line = s.lines().find(|l| l.starts_with(key)).unwrap();
        line.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u64>()
            .unwrap()
            / 1024
    };
    (mb("Pss_Anon:"), mb("Pss_File:"))
}

/// One recording of 60 frames, with KWin's 3 buffers and new ones in the
/// middle. Returns the memory at its end.
fn record() -> ((u64, u64), Option<String>) {
    let profile = ProfileSet::builtin()
        .resolve(Vendor::Nvidia, "turing", None)
        .unwrap()
        .clone();
    let c = nyxov_encode::candidates(&profile, u32::MAX, BackendPreference::Auto).unwrap();
    let mut imp = Importer::open(Vendor::Nvidia).unwrap();
    let modifiers = imp.modifiers(XRGB8888);
    let (w, h) = (1920, 1080);
    let new = || -> Vec<_> { (0..3).map(|_| gpu_buffer(w, h, &modifiers)).collect() };
    let mut bufs = new();
    let mut enc: Option<Encoder> = None;
    let mut packets = 0;
    for i in 0..60usize {
        if i == 30 {
            bufs = new();
        }
        let f = imp
            .import(&dmabuf(&bufs[i % 3], w, h), i as i64 * 16_666_667)
            .unwrap();
        let enc = enc.get_or_insert_with(|| Encoder::open_gpu(&c, &f, 60).unwrap());
        packets += enc.encode_gpu(f).unwrap().len();
    }
    let used = (memory(), vram());
    // The importer goes first: the encoder keeps the memory alive.
    drop(imp);
    packets += enc.unwrap().finish().unwrap().len();
    assert_eq!(packets, 60);
    used
}

/// No file descriptor and no memory stays behind in a start and stop loop.
#[test]
#[ignore = "needs an NVIDIA GPU"]
fn starts_and_stops_without_a_leak() {
    let _alone = alone();
    // The first rounds load the libraries.
    let mut after = None;
    for round in 0..12 {
        let ((heap, files), video) = record();
        println!(
            "round {round}: heap {heap} MB, files {files} MB, video {video:?}; closed: {} fds, {:?}",
            fds(),
            vram()
        );
        assert_eq!(vram(), None, "video memory leaks");
        if round == 2 {
            after = Some((fds(), memory().0));
        }
    }
    if let Some((n, heap)) = after {
        assert_eq!(fds(), n, "file descriptors leak");
        assert!(memory().0 < heap + 8, "memory leaks");
    }
}

/// Opens the importer as the recorder does at its start, and prints the memory
/// before and after. No GBM here: it loads Mesa.
#[test]
#[ignore = "needs an NVIDIA GPU"]
fn open_importer() {
    let _alone = alone();
    std::thread::spawn(|| {
        let before = memory();
        let imp = Importer::open(Vendor::Nvidia).unwrap();
        assert!(!imp.modifiers(XRGB8888).is_empty());
        let after = memory();
        println!("heap and files before {before:?}, after {after:?} MB");
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let copy = std::env::var("NYXOV_VK_COPY").is_ok_and(|v| v == "1");
        for lib in [
            "libEGL_mesa",
            "libLLVM",
            "MangoHud",
            "steam",
            "libGLdispatch",
        ] {
            assert!(!copy || !maps.contains(lib), "{lib} is in the process");
        }
    })
    .join()
    .unwrap();
}

/// Prints the memory that each path takes in a new process.
#[test]
#[ignore = "needs an NVIDIA GPU"]
fn memory_per_path() {
    let _alone = alone();
    for _ in 0..6 {
        for (name, copy) in [("GL", "0"), ("Vulkan copy", "1")] {
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "--nocapture", "open_importer"])
                .env("NYXOV_VK_COPY", copy)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.status.success(), "{name}: {text}");
            println!(
                "{name}: {}",
                text.lines().find(|l| l.contains("heap")).unwrap()
            );
        }
    }
}
