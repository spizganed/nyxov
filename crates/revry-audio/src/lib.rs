//! Revry audio: per-app capture from PipeWire, track routing and the
//! track mixer..
//!
//! - [`rules`]: the tracks, the routing rules and the pure classifier.
//! - [`graph`]: the audio nodes of the PipeWire graph as plain data.
//! - [`mixer`]: sums the streams of each track into 20 ms blocks.
//! - [`capture`] (Linux): the registry watcher and one capture stream for
//!   each routed node.

#[cfg(target_os = "linux")]
pub mod capture;
pub mod graph;
pub mod mixer;
#[cfg(any(target_os = "windows", test))]
mod proc_tree;
pub mod rules;
#[cfg(target_os = "windows")]
pub mod win_wasapi;

#[cfg(target_os = "linux")]
pub use capture::{AudioCapture, AudioChunk, AudioError};
pub use graph::{CaptureTarget, Graph, NodeInfo, NodeKind, parse_default_source};
pub use mixer::{BLOCK_FRAMES, BLOCK_NS, CHANNELS, MixedBlock, Mixer, SAMPLE_RATE, Samples};
pub use rules::{AudioConfig, RoutingRules, Track, classify};
#[cfg(target_os = "windows")]
pub use win_wasapi::{AudioCapture, AudioChunk, AudioError, default_mic_name, playing_apps};

/// Reads the monotonic clock in nanoseconds (`CLOCK_MONOTONIC` on Unix,
/// `QueryPerformanceCounter` on Windows).
///
/// Video frames use the same clock (`revry_capture::monotonic_ns`).
/// Audio and video pts thus compare without a conversion.
pub fn monotonic_ns() -> i64 {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid out pointer. CLOCK_MONOTONIC always exists on Linux.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        ts.tv_sec * 1_000_000_000 + ts.tv_nsec
    }
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        use windows::Win32::System::Performance::{
            QueryPerformanceCounter, QueryPerformanceFrequency,
        };
        static FREQ: OnceLock<u64> = OnceLock::new();
        let freq = *FREQ.get_or_init(|| {
            let mut f = 0i64;
            let _ = unsafe { QueryPerformanceFrequency(&mut f) };
            f.max(1) as u64
        });
        let mut c = 0i64;
        let _ = unsafe { QueryPerformanceCounter(&mut c) };
        ((c.max(0) as u128) * 1_000_000_000 / (freq as u128)) as i64
    }
}
