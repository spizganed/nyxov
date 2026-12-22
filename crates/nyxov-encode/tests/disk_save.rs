//! A save of a disk-backed buffer must not load the whole buffer into RAM.
//! Alone in its file: the peak RSS is of the whole process.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use nyxov_encode::{AudioEncoder, Container, EncodedPacket, ReplayBuffer, save};

/// 40 Mbps at 60 fps with a GOP of 2 s.
const PACKET: usize = 83_333;
const GOP: i64 = 120;
const SECONDS: i64 = 30;

fn status_mib(field: &str) -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = s.lines().find(|l| l.starts_with(field)).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        / 1024
}

#[test]
fn disk_save_keeps_the_payloads_out_of_ram() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("buffer");
    let buf = ReplayBuffer::with_disk_dir(SECONDS as u32, 0, dir.clone());
    let frames = SECONDS * 60;
    for i in 0..=frames {
        buf.push(EncodedPacket {
            stream_index: 0,
            data: Arc::from(vec![(i % 251) as u8; PACKET]),
            pts: i * 16_667,
            dts: i * 16_667,
            duration: 16_667,
            keyframe: i % GOP == 0,
        });
    }
    let spilled = || std::fs::read_dir(&dir).unwrap().count() as i64;
    let end = Instant::now() + Duration::from_secs(60);
    while spilled() < frames / GOP {
        assert!(Instant::now() < end, "only {} GOPs on disk", spilled());
        std::thread::sleep(Duration::from_millis(5));
    }
    // The muxer does not look into Opus payloads, so any bytes do.
    let stream = AudioEncoder::open(128_000, 0, "t")
        .unwrap()
        .stream_params()
        .clone();
    let clip = tmp.path().join("clip.mkv");
    // Free heap pages would hide the growth. The daemon trims them too.
    // SAFETY: malloc_trim only releases free heap pages.
    unsafe { libc::malloc_trim(0) };
    // Reset the peak (VmHWM) to the RSS of now.
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let before = status_mib("VmRSS:");
    save(&buf.snapshot(), &[stream], &clip, Container::Mkv).unwrap();
    let peak = status_mib("VmHWM:");
    let payload = buf.bytes() as u64 >> 20;
    println!("payload {payload} MiB, RSS before {before} MiB, peak during save {peak} MiB");
    assert!(std::fs::metadata(&clip).unwrap().len() >= buf.bytes() as u64);
    assert!(
        // The kernel counts in batches: without growth the peak may read lower.
        peak.saturating_sub(before) < payload / 2,
        "peak {peak} MiB, before {before} MiB"
    );
}
