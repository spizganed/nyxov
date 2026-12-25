//! Nyxov audio: per-app capture from PipeWire, track routing and the
//! track mixer..
//!
//! - [`rules`]: the tracks, the routing rules and the pure classifier.
//! - [`graph`]: the audio nodes of the PipeWire graph as plain data.
//! - [`mixer`]: sums the streams of each track into 20 ms blocks.
//! - [`capture`] (Linux): the registry watcher and one capture stream for
//!   each routed node.

#[cfg(target_os = "linux")]
pub mod capture;
pub mod denoise;
pub mod graph;
pub mod mixer;
#[cfg(any(target_os = "windows", test))]
mod proc_tree;
pub mod rules;
pub mod voice;
#[cfg(target_os = "windows")]
pub mod win_wasapi;

#[cfg(target_os = "linux")]
pub use capture::{AudioCapture, AudioChunk, AudioError};
pub use denoise::MicDenoiser;
pub use graph::{CaptureTarget, Graph, NodeInfo, NodeKind, parse_default_source};
pub use mixer::{BLOCK_FRAMES, BLOCK_NS, CHANNELS, MixedBlock, Mixer, SAMPLE_RATE, Samples};
pub use rules::{AudioConfig, AudioScope, RoutingRules, Track, classify};
#[cfg(target_os = "windows")]
pub use win_wasapi::{AudioCapture, AudioChunk, AudioError, default_mic_name, playing_apps};

/// What the running capture knows about the microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MicStatus {
    /// Not recorded, or not looked at yet.
    #[default]
    Off,
    Works,
    /// The system has no microphone.
    Missing,
    Failed(MicFault),
}

/// Why a microphone that is there gives no sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicFault {
    /// The Windows privacy settings do not allow it.
    Blocked,
    /// Another app has it for itself (WASAPI exclusive mode).
    InUse,
    Other,
}

/// Reads the monotonic clock in nanoseconds (`CLOCK_MONOTONIC` on Unix,
/// `QueryPerformanceCounter` on Windows).
///
/// Video frames use the same clock (`nyxov_capture::monotonic_ns`).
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

/// How far a device timestamp may be from the buffer estimate in
/// [`packet_pts_ns`] and still count: the mixer latency. Audio placed
/// further back would miss its mix block anyway.
const DEVICE_TS_TOLERANCE_NS: i64 = 100_000_000;

/// Time of the first frame of a captured packet on the [`monotonic_ns`]
/// clock.
///
/// At `now`, `queued` frames (this packet and the ones after it) wait in a
/// capture buffer of `capacity` frames. A live source fills the buffer as
/// it plays, so the packet started about `queued` frames before `now`.
/// The device timestamp `device_ns` is more exact, and wins when it agrees
/// with that estimate within [`DEVICE_TS_TOLERANCE_NS`]. A full buffer may
/// hold old data (the reader stalled and the device dropped the newer
/// data), so then a device timestamp from the past wins too, if it is no
/// older than the buffer plus [`DEVICE_TS_TOLERANCE_NS`]; the mixer drops
/// the late part. Else the estimate wins: a device timestamp far off
/// the buffer level is wrong, and trusting it would place the audio at a
/// wrong time or drop fresh audio as late.
pub fn packet_pts_ns(device_ns: Option<i64>, queued: u32, capacity: u32, now: i64) -> i64 {
    let estimate = now - i64::from(queued) * 1_000_000_000 / i64::from(mixer::SAMPLE_RATE);
    match device_ns {
        Some(ts) if (ts - estimate).abs() <= DEVICE_TS_TOLERANCE_NS => ts,
        Some(ts)
            if queued >= capacity
                && ts <= now
                && now - ts
                    <= i64::from(capacity) * 1_000_000_000 / i64::from(mixer::SAMPLE_RATE)
                        + DEVICE_TS_TOLERANCE_NS =>
        {
            ts
        }
        _ => estimate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 50_000_000_000;
    /// 10 ms at 48 kHz.
    const P: u32 = 480;
    /// A 100 ms buffer.
    const CAP: u32 = 4800;

    #[test]
    fn device_timestamp_wins_when_it_fits_the_buffer_level() {
        // Two packets queued: the first started about 20 ms ago.
        assert_eq!(
            packet_pts_ns(Some(NOW - 23_000_000), 2 * P, CAP, NOW),
            NOW - 23_000_000
        );
        assert_eq!(
            packet_pts_ns(Some(NOW - 110_000_000), 2 * P, CAP, NOW),
            NOW - 110_000_000
        );
    }

    #[test]
    fn a_device_timestamp_far_off_the_buffer_level_is_ignored() {
        // Fresh data with a timestamp 1.5 s or 300 ms old: placing it there
        // would lag it by 1.5 s or drop it as late. The buffer level wins.
        assert_eq!(
            packet_pts_ns(Some(NOW - 1_500_000_000), P, CAP, NOW),
            NOW - 10_000_000
        );
        assert_eq!(
            packet_pts_ns(Some(NOW - 300_000_000), P, CAP, NOW),
            NOW - 10_000_000
        );
        // From the future.
        assert_eq!(
            packet_pts_ns(Some(NOW + 500_000_000), P, CAP, NOW),
            NOW - 10_000_000
        );
        // Missing.
        assert_eq!(packet_pts_ns(None, P, CAP, NOW), NOW - 10_000_000);
    }

    #[test]
    fn a_full_buffer_keeps_its_old_timestamps() {
        // A stalled reader: the buffer holds old audio, within the buffer
        // length plus tolerance. It stays old (the mixer drops it) instead
        // of landing at `now`.
        assert_eq!(
            packet_pts_ns(Some(NOW - 190_000_000), CAP, CAP, NOW),
            NOW - 190_000_000
        );
        // A stale timestamp far older than the buffer is wrong: the
        // estimate wins, or the mixer would drop fresh audio as late.
        assert_eq!(
            packet_pts_ns(Some(NOW - 3_700_000_000), CAP, CAP, NOW),
            NOW - 100_000_000
        );
        assert_eq!(
            packet_pts_ns(Some(NOW + 500_000_000), CAP, CAP, NOW),
            NOW - 100_000_000
        );
    }
}
