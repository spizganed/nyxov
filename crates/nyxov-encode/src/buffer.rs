//! Replay buffer of encoded packets (RAM by default, optional disk spill).

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

use crate::frame::{EncodedPacket, TIME_BASE_DEN};

/// A copy of the buffer at one moment. Packet data is shared (`Arc`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Packets in decode order. The first packet is a keyframe of the
    /// reference stream.
    pub packets: Vec<EncodedPacket>,
}

impl Snapshot {
    /// Content length in time-base units (microseconds).
    pub fn duration(&self) -> i64 {
        let Some(first) = self.packets.first() else {
            return 0;
        };
        let end = self
            .packets
            .iter()
            .map(|p| p.pts + p.duration)
            .max()
            .unwrap_or(first.pts);
        end - first.pts
    }
}

/// Default byte cap of the buffer (2 GiB). A profile sizes the bitrate for
/// the buffer time, but a busy scene or a high rate control value can run
/// far above it, and the buffer lives in RAM.
pub const DEFAULT_MAX_BYTES: usize = 2 << 30;

/// Keeps a spilled GOP file alive until the last packet or snapshot using it drops.
#[derive(Debug)]
struct DiskFile {
    path: PathBuf,
}

impl Drop for DiskFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Debug, Clone)]
enum Payload {
    Ram(Arc<[u8]>),
    Disk {
        file: Arc<DiskFile>,
        offset: u64,
        len: usize,
    },
}

impl Payload {
    fn len(&self) -> usize {
        match self {
            Self::Ram(data) => data.len(),
            Self::Disk { len, .. } => *len,
        }
    }
}

#[derive(Debug, Clone)]
struct StoredPacket {
    stream_index: usize,
    payload: Payload,
    pts: i64,
    dts: i64,
    duration: i64,
    keyframe: bool,
}

impl StoredPacket {
    fn from_encoded(p: EncodedPacket) -> Self {
        Self {
            stream_index: p.stream_index,
            payload: Payload::Ram(p.data),
            pts: p.pts,
            dts: p.dts,
            duration: p.duration,
            keyframe: p.keyframe,
        }
    }

    fn into_encoded(self, cache: &mut Option<(PathBuf, std::fs::File)>) -> Option<EncodedPacket> {
        let data = match self.payload {
            Payload::Ram(d) => d,
            Payload::Disk { file, offset, len } => {
                let f = match cache {
                    Some((p, f)) if *p == file.path => f,
                    _ => {
                        let opened = match std::fs::File::open(&file.path) {
                            Ok(f) => f,
                            Err(e) => {
                                log::warn!(
                                    "buffer: failed to open spilled GOP {}: {e}",
                                    file.path.display()
                                );
                                return None;
                            }
                        };
                        &mut cache.insert((file.path.clone(), opened)).1
                    }
                };
                if let Err(e) = f.seek(SeekFrom::Start(offset)) {
                    log::warn!("buffer: seek failed in {}: {e}", file.path.display());
                    return None;
                }
                let mut buf = vec![0u8; len];
                if let Err(e) = f.read_exact(&mut buf) {
                    log::warn!("buffer: read failed in {}: {e}", file.path.display());
                    return None;
                }
                Arc::from(buf)
            }
        };
        Some(EncodedPacket {
            stream_index: self.stream_index,
            data,
            pts: self.pts,
            dts: self.dts,
            duration: self.duration,
            keyframe: self.keyframe,
        })
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// Packets of other streams that came before the first keyframe.
    /// The first keyframe takes those that are not older than itself.
    pending: VecDeque<EncodedPacket>,
    packets: VecDeque<StoredPacket>,
    bytes: usize,
    /// Largest `pts + duration` in the buffer.
    newest_end: i64,
    /// Next sequence number for spilled `gop-<seq>.bin` files.
    next_gop: u64,
    /// Gets a copy of each pushed packet (see [`ReplayBuffer::set_tap`]).
    tap: Option<SyncSender<EncodedPacket>>,
}

/// Ring of encoded packets for the last `buffer_seconds`.
///
/// Packets carry a stream index, so audio tracks share the ring with video.
/// GOP alignment uses keyframes of the reference stream (video).
#[derive(Debug)]
pub struct ReplayBuffer {
    keep: i64,
    max_bytes: usize,
    reference_stream: usize,
    disk_dir: Option<PathBuf>,
    inner: Mutex<Inner>,
}

impl ReplayBuffer {
    /// `reference_stream` is the stream index of the video track. The byte
    /// cap is `DEFAULT_MAX_BYTES`.
    pub fn new(buffer_seconds: u32, reference_stream: usize) -> Self {
        Self::with_max_bytes(buffer_seconds, reference_stream, DEFAULT_MAX_BYTES)
    }

    /// Like `new`, with a byte cap. When the payload is above the cap, the
    /// buffer evicts the oldest GOPs, also when it then holds less than
    /// `buffer_seconds`. It always keeps the newest GOP.
    pub fn with_max_bytes(buffer_seconds: u32, reference_stream: usize, max_bytes: usize) -> Self {
        Self {
            keep: i64::from(buffer_seconds) * i64::from(TIME_BASE_DEN),
            max_bytes,
            reference_stream,
            disk_dir: None,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Like `new`, spilling completed GOPs to temporary `gop-*.bin` files
    /// inside `dir`. Any stale `gop-*.bin` files left in `dir` are removed
    /// on startup. The newest (incomplete) GOP stays in RAM until the next
    /// keyframe arrives.
    pub fn with_disk_dir(buffer_seconds: u32, reference_stream: usize, dir: PathBuf) -> Self {
        Self::with_max_bytes_and_disk_dir(buffer_seconds, reference_stream, DEFAULT_MAX_BYTES, dir)
    }

    /// Like `with_disk_dir`, with an explicit byte cap.
    pub fn with_max_bytes_and_disk_dir(
        buffer_seconds: u32,
        reference_stream: usize,
        max_bytes: usize,
        dir: PathBuf,
    ) -> Self {
        cleanup_stale_gops(&dir);
        Self {
            keep: i64::from(buffer_seconds) * i64::from(TIME_BASE_DEN),
            max_bytes,
            reference_stream,
            disk_dir: Some(dir),
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A panic while the lock is held leaves a valid deque. Keep going.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_ref_key(&self, p: &EncodedPacket) -> bool {
        p.keyframe && p.stream_index == self.reference_stream
    }

    fn is_stored_ref_key(&self, p: &StoredPacket) -> bool {
        p.keyframe && p.stream_index == self.reference_stream
    }

    /// Add a packet in decode order, then evict old GOPs.
    ///
    /// An empty buffer starts at a reference keyframe. Packets of other
    /// streams before that keyframe wait. The buffer keeps those that are
    /// not older than the keyframe: a video encoder with delay outputs the
    /// keyframe after the audio of the same time.
    pub fn push(&self, packet: EncodedPacket) {
        let mut g = self.lock();
        if let Some(tap) = &g.tap
            && tap.try_send(packet.clone()).is_err()
        {
            // The reader is gone or too slow: it sees the end of the tap.
            g.tap = None;
        }
        let is_new_gop = !g.packets.is_empty() && self.is_ref_key(&packet);
        if g.packets.is_empty() {
            if !self.is_ref_key(&packet) {
                if packet.stream_index != self.reference_stream {
                    let newest = packet.pts;
                    g.pending.push_back(packet);
                    while g
                        .pending
                        .front()
                        .is_some_and(|p| p.pts + self.keep < newest)
                    {
                        g.pending.pop_front();
                    }
                }
                return;
            }
            let start = packet.pts;
            let held: Vec<EncodedPacket> = g.pending.drain(..).collect();
            Self::append(&mut g, StoredPacket::from_encoded(packet));
            for p in held.into_iter().filter(|p| p.pts >= start) {
                Self::append(&mut g, StoredPacket::from_encoded(p));
            }
        } else {
            if is_new_gop && let Some(dir) = &self.disk_dir {
                spill_previous_gop(&mut g, dir);
            }
            Self::append(&mut g, StoredPacket::from_encoded(packet));
        }
        // Drop the oldest GOP while the rest still holds `keep` of content,
        // or while the payload is above the byte cap. The newest GOP stays.
        while let Some(next) = g
            .packets
            .iter()
            .skip(1)
            .position(|p| self.is_stored_ref_key(p))
            .map(|i| i + 1)
        {
            let start = g.packets[next].pts;
            if g.newest_end - start < self.keep && g.bytes <= self.max_bytes {
                break;
            }
            // A video encoder with delay pushes the keyframe after audio
            // of the same time. Other streams thus keep their packets at
            // or after the new start.
            let old: Vec<StoredPacket> = g.packets.drain(..next).collect();
            let mut kept = Vec::new();
            for p in old {
                if p.stream_index != self.reference_stream && p.pts >= start {
                    kept.push(p);
                } else {
                    g.bytes -= p.payload.len();
                }
            }
            // The keyframe stays first. The muxer interleaves by time.
            let key = g.packets.pop_front().expect("keyframe at the front");
            for p in kept.into_iter().rev() {
                g.packets.push_front(p);
            }
            g.packets.push_front(key);
        }
    }

    fn append(g: &mut Inner, packet: StoredPacket) {
        g.newest_end = g.newest_end.max(packet.pts + packet.duration);
        g.bytes += packet.payload.len();
        g.packets.push_back(packet);
    }

    /// Copy the packet list. In RAM mode data is shared (no payload copy).
    /// In Disk mode payloads are read outside the lock while holding `Arc<DiskFile>`,
    /// so concurrent evictions cannot delete files out from under a snapshot.
    pub fn snapshot(&self) -> Snapshot {
        let raw: Vec<StoredPacket> = self.lock().packets.iter().cloned().collect();
        let mut cache: Option<(PathBuf, std::fs::File)> = None;
        // A packet that fails to read cuts the clip: keep what follows the
        // next reference keyframe, so the clip has no holes and starts on a keyframe.
        let mut packets = Vec::with_capacity(raw.len());
        let mut lost = false;
        for p in raw {
            if lost && !self.is_stored_ref_key(&p) {
                continue;
            }
            match p.into_encoded(&mut cache) {
                Some(e) => {
                    lost = false;
                    packets.push(e);
                }
                None => {
                    lost = true;
                    packets.clear();
                }
            }
        }
        Snapshot { packets }
    }

    /// Payload bytes in the buffer.
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Packet count.
    pub fn len(&self) -> usize {
        self.lock().packets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().packets.is_empty()
    }

    /// Content length in time-base units (microseconds).
    pub fn duration(&self) -> i64 {
        let g = self.lock();
        g.packets.front().map_or(0, |f| g.newest_end - f.pts)
    }

    /// Remove all packets. The tap closes too: the next packets belong
    /// to a new stream (see [`ReplayBuffer::set_tap`]).
    pub fn clear(&self) {
        *self.lock() = Inner::default();
    }

    /// Send a copy of each packet that `push` gets from now on to `tap`
    /// (the payload is shared), in push order. `None` closes the tap. The
    /// buffer closes it itself when the receiver is gone, when the channel
    /// is full (the reader cannot keep up), and on `clear`. The packet data
    /// is shared, so a tap costs no copy.
    pub fn set_tap(&self, tap: Option<SyncSender<EncodedPacket>>) {
        self.lock().tap = tap;
    }
}

/// Spill any RAM-resident packets at the tail of `g.packets` (the just-finished
/// GOP) into a single `gop-<seq>.bin` file inside `dir`. On I/O failure, the
/// packets stay in RAM and the partial file is removed.
fn spill_previous_gop(g: &mut Inner, dir: &Path) {
    let mut to_spill = Vec::new();
    for (i, p) in g.packets.iter().enumerate().rev() {
        if matches!(p.payload, Payload::Ram(_)) {
            to_spill.push(i);
        } else {
            break;
        }
    }
    if to_spill.is_empty() {
        return;
    }
    to_spill.reverse();

    if let Err(e) = std::fs::create_dir_all(dir) {
        log::warn!("buffer: cannot create disk dir {}: {e}", dir.display());
        return;
    }
    let seq = g.next_gop;
    g.next_gop = g.next_gop.wrapping_add(1);
    let path = dir.join(format!("gop-{seq:08}.bin"));
    let disk = Arc::new(DiskFile { path: path.clone() });

    let mut file = match std::fs::File::create(&path) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("buffer: cannot create {}: {e}", path.display());
            return;
        }
    };
    let mut writer = std::io::BufWriter::new(&mut file);
    let mut spans = Vec::with_capacity(to_spill.len());
    let mut offset = 0u64;
    for &idx in &to_spill {
        let Payload::Ram(data) = &g.packets[idx].payload else {
            continue;
        };
        if let Err(e) = writer.write_all(data) {
            log::warn!("buffer: write failed for {}: {e}", path.display());
            return;
        }
        let len = data.len();
        spans.push((idx, offset, len));
        offset += len as u64;
    }
    if let Err(e) = writer.flush() {
        log::warn!("buffer: flush failed for {}: {e}", path.display());
        return;
    }
    drop(writer);
    drop(file);

    for (idx, offset, len) in spans {
        g.packets[idx].payload = Payload::Disk {
            file: Arc::clone(&disk),
            offset,
            len,
        };
    }
}

/// Remove stale `gop-*.bin` files left behind by a previous process.
fn cleanup_stale_gops(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.starts_with("gop-") && s.ends_with(".bin") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const FRAME: i64 = 33_333;

    fn pkt(stream: usize, i: i64, key: bool, size: usize) -> EncodedPacket {
        EncodedPacket {
            stream_index: stream,
            data: Arc::from(vec![0u8; size]),
            pts: i * FRAME,
            dts: i * FRAME,
            duration: FRAME,
            keyframe: key,
        }
    }

    /// 30 fps video, GOP of 30 frames (1 s).
    fn fill(buf: &ReplayBuffer, frames: i64) {
        for i in 0..frames {
            buf.push(pkt(0, i, i % 30 == 0, 100));
        }
    }

    #[test]
    fn eviction_keeps_keyframe_start() {
        let buf = ReplayBuffer::new(2, 0);
        fill(&buf, 30 * 10 + 7);
        let s = buf.snapshot();
        assert!(s.packets[0].keyframe);
        assert_eq!(s.packets[0].pts % (30 * FRAME), 0);
    }

    #[test]
    fn duration_bound() {
        let buf = ReplayBuffer::new(2, 0);
        for n in [60, 61, 89, 90, 91, 300, 317] {
            buf.clear();
            fill(&buf, n);
            let d = buf.duration();
            let expect_full = n * FRAME >= 2 * i64::from(TIME_BASE_DEN);
            if expect_full {
                assert!(d >= 2 * i64::from(TIME_BASE_DEN), "n={n} d={d}");
            }
            // At most `keep` plus one GOP.
            assert!(d < 3 * i64::from(TIME_BASE_DEN) + FRAME, "n={n} d={d}");
            assert_eq!(buf.bytes(), buf.len() * 100);
        }
    }

    #[test]
    fn empty_buffer_waits_for_keyframe() {
        let buf = ReplayBuffer::new(2, 0);
        buf.push(pkt(1, 0, true, 10)); // audio first
        buf.push(pkt(0, 1, false, 10));
        assert!(buf.is_empty());
        buf.push(pkt(0, 2, true, 10));
        buf.push(pkt(1, 2, true, 10));
        assert_eq!(buf.len(), 2);
    }

    #[test]
    fn audio_before_the_first_keyframe_stays_when_not_older() {
        let buf = ReplayBuffer::new(5, 0);
        // The video encoder delays by 3 frames: audio of frames 0..=3 comes
        // before the keyframe of frame 2.
        for i in 0..4 {
            buf.push(pkt(1, i, true, 10));
        }
        buf.push(pkt(0, 1, false, 10)); // a video delta frame never waits
        buf.push(pkt(0, 2, true, 100));
        buf.push(pkt(0, 3, false, 100));
        let s = buf.snapshot();
        assert_eq!(s.packets[0].stream_index, 0);
        assert!(s.packets[0].keyframe);
        let audio: Vec<i64> = s
            .packets
            .iter()
            .filter(|p| p.stream_index == 1)
            .map(|p| p.pts / FRAME)
            .collect();
        assert_eq!(audio, vec![2, 3]);
        assert_eq!(buf.bytes(), 100 + 100 + 10 + 10);
    }

    #[test]
    fn packets_before_the_first_keyframe_are_bounded() {
        let buf = ReplayBuffer::new(1, 0);
        for i in 0..1000 {
            buf.push(pkt(1, i, true, 10));
        }
        assert!(buf.lock().pending.len() < 40);
    }

    #[test]
    fn byte_cap_evicts_whole_gops_and_keeps_one() {
        // 10 s would fit in time, but each GOP has 3000 B and the cap 7000 B.
        let buf = ReplayBuffer::with_max_bytes(10, 0, 7000);
        fill(&buf, 30 * 6 + 1);
        let s = buf.snapshot();
        assert!(buf.bytes() <= 7000, "{}", buf.bytes());
        assert!(s.packets[0].keyframe);
        assert_eq!(s.packets[0].pts % (30 * FRAME), 0);
        assert!(buf.len() > 30);
        // A cap below one GOP keeps the newest GOP.
        let buf = ReplayBuffer::with_max_bytes(10, 0, 10);
        fill(&buf, 30 * 3 + 5);
        let s = buf.snapshot();
        assert!(s.packets[0].keyframe);
        assert_eq!(s.packets[0].pts, 30 * 3 * FRAME);
        assert_eq!(buf.len(), 5);
    }

    #[test]
    fn audio_packets_evict_with_their_gop() {
        let buf = ReplayBuffer::new(1, 0);
        for i in 0..300 {
            buf.push(pkt(0, i, i % 30 == 0, 100));
            buf.push(pkt(1, i, true, 10));
        }
        let s = buf.snapshot();
        assert_eq!(s.packets[0].stream_index, 0);
        assert!(s.packets[0].keyframe);
        let first = s.packets[0].pts;
        assert!(s.packets.iter().all(|p| p.pts >= first));
    }

    #[test]
    fn audio_before_delayed_keyframe_stays() {
        let buf = ReplayBuffer::new(1, 0);
        // Video packets come out 5 frames after the audio of the same time.
        for i in 0..300 {
            buf.push(pkt(1, i + 5, true, 10));
            buf.push(pkt(0, i, i % 30 == 0, 100));
        }
        let s = buf.snapshot();
        assert_eq!(s.packets[0].stream_index, 0);
        assert!(s.packets[0].keyframe);
        let start = s.packets[0].pts;
        let first_audio = s.packets.iter().find(|p| p.stream_index == 1).unwrap().pts;
        assert_eq!(first_audio, start);
        assert!(s.packets.iter().all(|p| p.pts >= start));
        let bytes: usize = s.packets.iter().map(|p| p.data.len()).sum();
        assert_eq!(buf.bytes(), bytes);
    }

    #[test]
    fn snapshot_independent_of_later_pushes() {
        let buf = ReplayBuffer::new(1, 0);
        fill(&buf, 45);
        let s = buf.snapshot();
        let before = s.clone();
        fill(&buf, 300);
        buf.clear();
        assert_eq!(s, before);
        assert!(Arc::strong_count(&s.packets[0].data) >= 1);
        assert!(s.duration() > 0);
    }

    #[test]
    fn tap_gets_every_push_until_it_closes() {
        let buf = ReplayBuffer::new(1, 0);
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        buf.set_tap(Some(tx));
        // Audio before the first keyframe too: the tap sees all pushes.
        buf.push(pkt(1, 0, true, 10));
        buf.push(pkt(0, 0, true, 100));
        let got: Vec<_> = rx.try_iter().map(|p| p.stream_index).collect();
        assert_eq!(got, [1, 0]);
        // `clear` closes the tap.
        buf.clear();
        buf.push(pkt(0, 1, true, 100));
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
        // A full channel closes it: the reader cannot keep up.
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        buf.set_tap(Some(tx));
        fill(&buf, 3);
        assert_eq!(rx.try_iter().count(), 1);
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
        // The buffer itself is not affected.
        assert_eq!(buf.len(), 4);
    }

    fn count_gop_files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_str()
                            .is_some_and(|n| n.starts_with("gop-") && n.ends_with(".bin"))
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    fn fill_patterned(buf: &ReplayBuffer, frames: i64, size: usize) {
        for i in 0..frames {
            let byte = (i % 251) as u8;
            buf.push(EncodedPacket {
                stream_index: 0,
                data: Arc::from(vec![byte; size]),
                pts: i * FRAME,
                dts: i * FRAME,
                duration: FRAME,
                keyframe: i % 30 == 0,
            });
        }
    }

    #[test]
    fn disk_mode_matches_ram_and_evicts_and_cleans_up() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("nyxov-buffer");
        // Seed a stale gop file to verify startup cleanup.
        std::fs::create_dir_all(&dir).unwrap();
        let stale = dir.join("gop-stale.bin");
        std::fs::write(&stale, b"stale").unwrap();

        let ram = ReplayBuffer::new(2, 0);
        let disk = ReplayBuffer::with_disk_dir(2, 0, dir.clone());
        assert!(!stale.exists(), "stale gop file should be cleaned on start");

        fill_patterned(&ram, 30 * 6 + 7, 128);
        fill_patterned(&disk, 30 * 6 + 7, 128);

        assert_eq!(disk.len(), ram.len());
        assert_eq!(disk.bytes(), ram.bytes());
        assert_eq!(disk.duration(), ram.duration());
        assert_eq!(disk.snapshot(), ram.snapshot());

        // Completed GOPs are on disk, old GOPs were evicted (2 s keep + 1 active GOP).
        let files = count_gop_files(&dir);
        assert!(
            (2..=3).contains(&files),
            "unexpected gop file count: {files}"
        );

        // Byte cap evicts old GOP files too.
        let cap_dir = tmp.path().join("cap");
        let capped = ReplayBuffer::with_max_bytes_and_disk_dir(10, 0, 7000, cap_dir.clone());
        fill_patterned(&capped, 30 * 6 + 1, 100);
        assert!(capped.bytes() <= 7000, "{}", capped.bytes());
        assert_eq!(count_gop_files(&cap_dir), 2);

        // Drop cleans up all remaining GOP files.
        drop(disk);
        assert_eq!(count_gop_files(&dir), 0);
        drop(capped);
        assert_eq!(count_gop_files(&cap_dir), 0);
    }

    #[test]
    fn disk_inflight_snapshot_survives_eviction() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("inflight");
        let buf = ReplayBuffer::with_disk_dir(1, 0, dir.clone());
        // Push 2 full GOPs so GOP 0 is spilled to disk.
        fill_patterned(&buf, 30 * 2, 256);
        assert_eq!(count_gop_files(&dir), 1);

        // Hold cloned StoredPackets referencing the spilled DiskFile (what snapshot()
        // holds after releasing the lock and before reading from disk).
        let raw: Vec<StoredPacket> = buf.lock().packets.iter().cloned().collect();
        assert!(matches!(raw[0].payload, Payload::Disk { .. }));

        // Evict everything in the live buffer and clear it.
        fill_patterned(&buf, 30 * 5, 256);
        buf.clear();

        // The DiskFile held by `raw` must still be readable and intact.
        let mut cache = None;
        let recovered: Vec<EncodedPacket> = raw
            .into_iter()
            .filter_map(|p| p.into_encoded(&mut cache))
            .collect();
        assert_eq!(recovered.len(), 60);
        for (i, p) in recovered.iter().enumerate() {
            assert_eq!(p.data.len(), 256);
            assert!(p.data.iter().all(|&b| b == (i % 251) as u8));
        }
        drop(cache);
        drop(recovered);
        assert_eq!(count_gop_files(&dir), 0);
    }
}
