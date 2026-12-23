//! Replay buffer of encoded packets: in RAM, with the part above 2 GiB on
//! disk, or all on disk.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use crate::frame::{EncodedPacket, TIME_BASE_DEN};

/// A copy of the buffer at one moment. Packet data is shared (`Arc`), and
/// spilled data stays on disk until [`crate::save`] reads it.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// Packets in decode order. The first packet is a keyframe of the
    /// reference stream.
    pub packets: Vec<StoredPacket>,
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

    /// Drop what is older than the newest keyframe of the reference stream
    /// at or before `from`. Other streams keep their packets from that
    /// keyframe on, as in an eviction. Nothing changes when the first
    /// keyframe is newer than `from`.
    pub fn keep_from(&mut self, from: i64) {
        let Some(reference) = self.packets.first().map(|p| p.stream_index) else {
            return;
        };
        let Some(key) = self
            .packets
            .iter()
            .rposition(|p| p.keyframe && p.stream_index == reference && p.pts <= from)
        else {
            return;
        };
        let start = self.packets[key].pts;
        // The keyframe comes first. The muxer interleaves by time.
        self.packets[..=key].rotate_right(1);
        let mut i = 0;
        self.packets.retain(|p| {
            i += 1;
            i == 1 || i > key + 1 || (p.stream_index != reference && p.pts >= start)
        });
    }
}

/// Default byte cap of a buffer in RAM (2 GiB). A profile sizes the bitrate
/// for the buffer time, but a busy scene or a high rate control value can
/// run far above it.
pub const DEFAULT_MAX_BYTES: usize = 2 << 30;

/// The disk space that a buffer on disk leaves free (5 GiB).
const DISK_RESERVE: u64 = 5 << 30;

/// The byte limits of a buffer.
#[derive(Debug, Clone, Copy, Default)]
struct Limits {
    /// Above this much in RAM the oldest finished GOPs move to disk.
    spill_above: usize,
    /// RAM and disk together. The spill thread sets it from the free space.
    total: usize,
    /// The most that stays in RAM while the disk is slow or fails.
    ram: usize,
    /// GOPs may go to disk (see [`may_spill`]).
    disk: bool,
}

/// `Limits::total` for `on_disk` bytes in the files of the buffer and `free`
/// bytes left on that disk. Without free space above the reserve the disk
/// part stops to grow. It does not shrink then: a file system can take a
/// while to count deleted files as free. The total never goes below the cap
/// of a buffer in RAM.
fn total_limit(spill_above: usize, on_disk: usize, free: u64) -> usize {
    let room = usize::try_from(free.saturating_sub(DISK_RESERVE)).unwrap_or(usize::MAX);
    spill_above
        .saturating_add(on_disk)
        .saturating_add(room)
        .max(DEFAULT_MAX_BYTES)
}

/// Whether a GOP may go to disk: there is free space above the reserve, or
/// the files already hold more than the smallest `total`, so that a new one
/// replaces an old one. Else the buffer stays in RAM.
fn may_spill(total: usize, free: u64) -> bool {
    free > DISK_RESERVE || total > DEFAULT_MAX_BYTES
}

/// Next id for `gop-<id>.bin`. One counter for the process: a kept old
/// buffer or a running save can still read files while a new buffer writes
/// to the same directory.
static NEXT_GOP: AtomicU64 = AtomicU64::new(0);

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

/// The most a tap gets from before its start. Keyframes can be 60 s apart,
/// and a recording must not begin that long before the key press.
const TAP_LEAD_MAX: i64 = 10 * crate::TIME_BASE_DEN as i64;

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

/// The GOP file that [`StoredPacket::load`] read last, kept open.
pub(crate) type GopReader = Option<(PathBuf, std::fs::File)>;

/// An [`EncodedPacket`] whose payload is in RAM or in a spilled GOP file.
#[derive(Debug, Clone)]
pub struct StoredPacket {
    pub stream_index: usize,
    payload: Payload,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub keyframe: bool,
}

impl From<EncodedPacket> for StoredPacket {
    fn from(p: EncodedPacket) -> Self {
        Self {
            stream_index: p.stream_index,
            payload: Payload::Ram(p.data),
            pts: p.pts,
            dts: p.dts,
            duration: p.duration,
            keyframe: p.keyframe,
        }
    }
}

impl StoredPacket {
    /// Payload bytes.
    pub fn size(&self) -> usize {
        self.payload.len()
    }

    /// The packet with its payload: shared from RAM, or read from the file.
    pub(crate) fn load(&self, reader: &mut GopReader) -> std::io::Result<EncodedPacket> {
        let data = match &self.payload {
            Payload::Ram(d) => Arc::clone(d),
            Payload::Disk { file, offset, len } => {
                let f = match reader {
                    Some((p, f)) if *p == file.path => f,
                    _ => {
                        let opened = std::fs::File::open(&file.path)?;
                        &mut reader.insert((file.path.clone(), opened)).1
                    }
                };
                f.seek(SeekFrom::Start(*offset))?;
                let mut buf = vec![0u8; *len];
                f.read_exact(&mut buf)?;
                Arc::from(buf)
            }
        };
        Ok(EncodedPacket {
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
    /// The part of `bytes` that is in RAM.
    ram_bytes: usize,
    limits: Limits,
    /// The last eviction was for a byte limit: the buffer holds less than
    /// its time.
    capped: bool,
    /// The log has the line about `capped`.
    capped_told: bool,
    /// Largest `pts + duration` in the buffer.
    newest_end: i64,
    /// Files of packets that left the buffer. The spill thread drops them:
    /// a delete can wait for the disk, and `push` must not.
    retired: Vec<Arc<DiskFile>>,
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
    reference_stream: usize,
    inner: Arc<Mutex<Inner>>,
    /// Not for a buffer that stays in RAM.
    spill: Option<Spill>,
}

/// The spill thread. It ends when `wake` drops.
#[derive(Debug)]
struct Spill {
    wake: SyncSender<()>,
    thread: JoinHandle<()>,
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
            reference_stream,
            inner: Arc::new(Mutex::new(Inner {
                limits: Limits {
                    spill_above: 0,
                    total: max_bytes,
                    ram: usize::MAX,
                    disk: true,
                },
                ..Inner::default()
            })),
            spill: None,
        }
    }

    /// Like `new`, spilling completed GOPs to temporary `gop-*.bin` files
    /// inside `dir`. Any stale `gop-*.bin` files left in `dir` are removed
    /// on startup. The newest (incomplete) GOP stays in RAM until the next
    /// keyframe arrives. A thread writes the files, so `push` never waits
    /// for the disk; a GOP that cannot be written stays in RAM. The byte cap
    /// follows the free space of the disk (see [`total_limit`]).
    pub fn with_disk_dir(buffer_seconds: u32, reference_stream: usize, dir: PathBuf) -> Self {
        Self::spilling(buffer_seconds, reference_stream, 0, DEFAULT_MAX_BYTES, dir)
    }

    /// Like `with_disk_dir`, but only what does not fit into 2 GiB of RAM
    /// goes to `dir`, the oldest GOPs first. Until then the spill thread
    /// sleeps and nothing touches the disk. While the disk is slow, 1/8 more
    /// can wait in RAM.
    pub fn with_overflow_dir(buffer_seconds: u32, reference_stream: usize, dir: PathBuf) -> Self {
        let (limit, slack) = (DEFAULT_MAX_BYTES, DEFAULT_MAX_BYTES / 8);
        Self::spilling(buffer_seconds, reference_stream, limit, limit + slack, dir)
    }

    fn spilling(
        buffer_seconds: u32,
        reference_stream: usize,
        spill_above: usize,
        ram: usize,
        dir: PathBuf,
    ) -> Self {
        cleanup_stale_gops(&dir);
        let mut buf = Self::new(buffer_seconds, reference_stream);
        match start_spill_thread(&buf.inner, reference_stream, dir) {
            Ok(spill) => {
                buf.lock().limits = Limits {
                    spill_above,
                    // The thread sets it before the first write.
                    total: usize::MAX,
                    ram,
                    disk: true,
                };
                buf.spill = Some(spill);
            }
            Err(e) => log::warn!("buffer: no spill thread, the buffer stays in RAM: {e}"),
        }
        buf
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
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
        let gop_done = !g.packets.is_empty() && self.is_ref_key(&packet);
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
            Self::append(&mut g, packet.into());
            for p in held.into_iter().filter(|p| p.pts >= start) {
                Self::append(&mut g, p.into());
            }
        } else {
            Self::append(&mut g, packet.into());
        }
        // Drop the oldest GOP while the rest still holds `keep` of content,
        // or while the payload is above a byte limit. The newest GOP stays.
        // Too much in RAM means that the disk does not take the GOPs. The
        // files of the oldest part go first then: a clip has no gap.
        while let Some(next) = g
            .packets
            .iter()
            .skip(1)
            .position(|p| self.is_stored_ref_key(p))
            .map(|i| i + 1)
        {
            let start = g.packets[next].pts;
            let short = g.newest_end - start < self.keep;
            if short && g.bytes <= g.limits.total && g.ram_bytes <= g.limits.ram {
                break;
            }
            g.capped = short;
            if short && !std::mem::replace(&mut g.capped_told, true) {
                log::warn!(
                    "buffer: no room for the full {} s; it holds {} s now ({} MiB in RAM, {} MiB on disk)",
                    self.keep / i64::from(TIME_BASE_DEN),
                    (g.newest_end - start) / i64::from(TIME_BASE_DEN),
                    g.ram_bytes >> 20,
                    (g.bytes - g.ram_bytes) >> 20
                );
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
                    if matches!(p.payload, Payload::Ram(_)) {
                        g.ram_bytes -= p.payload.len();
                    }
                    Self::retire(&mut g, p);
                }
            }
            // The keyframe stays first. The muxer interleaves by time.
            let key = g.packets.pop_front().expect("keyframe at the front");
            for p in kept.into_iter().rev() {
                g.packets.push_front(p);
            }
            g.packets.push_front(key);
        }
        // `capped`: the thread looks if the disk has room again.
        let wake =
            !g.retired.is_empty() || gop_done && (g.capped || g.ram_bytes > g.limits.spill_above);
        drop(g);
        if wake {
            self.wake_spill();
        }
    }

    fn wake_spill(&self) {
        if let Some(spill) = &self.spill {
            // Full: the thread has a wake-up to come and sees this work too.
            let _ = spill.wake.try_send(());
        }
    }

    /// Let the spill thread finish its work, then end it.
    fn stop_spill(&mut self) {
        if let Some(Spill { wake, thread }) = self.spill.take() {
            drop(wake);
            let _ = thread.join();
        }
    }

    /// Leave the file of a removed packet to the spill thread.
    fn retire(g: &mut Inner, packet: StoredPacket) {
        if let Payload::Disk { file, .. } = packet.payload {
            g.retired.push(file);
        }
    }

    fn append(g: &mut Inner, packet: StoredPacket) {
        g.newest_end = g.newest_end.max(packet.pts + packet.duration);
        // New packets are always in RAM.
        g.bytes += packet.payload.len();
        g.ram_bytes += packet.payload.len();
        g.packets.push_back(packet);
    }

    /// Copy the packet list, not the payloads. A spilled GOP file stays
    /// until the last snapshot that uses it drops, also after an eviction.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            packets: self.lock().packets.iter().cloned().collect(),
        }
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

    /// True when a byte limit keeps the buffer shorter than its time.
    pub fn capped(&self) -> bool {
        self.lock().capped
    }

    /// Remove all packets. The tap closes too: the next packets belong
    /// to a new stream (see [`ReplayBuffer::set_tap`]).
    pub fn clear(&self) {
        let mut g = self.lock();
        let old = std::mem::take(&mut *g);
        g.retired = old.retired;
        g.limits = old.limits;
        g.capped_told = old.capped_told;
        for p in old.packets {
            Self::retire(&mut g, p);
        }
        drop(g);
        self.wake_spill();
    }

    /// Send the packets since the last reference keyframe, then a copy of
    /// each packet that `push` gets from now on, to `tap`, in push order: a
    /// reader does not wait for the next keyframe, unless the last one is
    /// older than [`TAP_LEAD_MAX`]. `None` closes the tap. The
    /// buffer closes it itself when the receiver is gone, when the channel
    /// is full (the reader cannot keep up), and on `clear`. The packet data
    /// is shared, so a tap costs no copy.
    pub fn set_tap(&self, tap: Option<SyncSender<EncodedPacket>>) {
        let mut g = self.lock();
        let last_key = g
            .packets
            .iter()
            .rposition(|p| self.is_stored_ref_key(p))
            .filter(|&i| g.newest_end - g.packets[i].pts <= TAP_LEAD_MAX);
        g.tap = tap.filter(|tap| {
            // The GOP that is still growing is never on disk.
            g.packets
                .range(last_key.unwrap_or(g.packets.len())..)
                .all(|p| p.load(&mut None).is_ok_and(|p| tap.try_send(p).is_ok()))
        });
    }

    /// `true` while a tap is open.
    pub fn has_tap(&self) -> bool {
        self.lock().tap.is_some()
    }
}

/// Waits for the spill thread (at most one GOP write), so no `gop-*.bin`
/// file stays after the buffer and its snapshots.
impl Drop for ReplayBuffer {
    fn drop(&mut self) {
        self.clear();
        self.stop_spill();
    }
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    // A panic while the lock is held leaves a valid deque. Keep going.
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

/// Start the thread that moves completed GOPs to `dir`, one at a time and
/// oldest first, and deletes retired files, each time it is woken. It
/// sets the total limit before each write.
fn start_spill_thread(
    inner: &Arc<Mutex<Inner>>,
    reference_stream: usize,
    dir: PathBuf,
) -> std::io::Result<Spill> {
    let inner = Arc::clone(inner);
    let (wake, rx) = sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("nyxov-spill".into())
        .spawn(move || {
            let mut failing = false;
            let mut low = false;
            // Without a known free space the write shows the error.
            let set_limits = |free: Option<u64>| {
                let mut g = lock(&inner);
                let on_disk = g.bytes - g.ram_bytes;
                g.limits.total = total_limit(g.limits.spill_above, on_disk, free.unwrap_or(0));
                g.limits.disk = free.is_none_or(|free| may_spill(g.limits.total, free));
                g.limits.disk
            };
            while rx.recv().is_ok() {
                // The free space needs a folder. An error shows at the write.
                let _ = std::fs::create_dir_all(&dir);
                loop {
                    let disk = set_limits(nyxov_core::config::free_space(&dir));
                    if !disk && !low {
                        log::warn!(
                            "buffer: less than {} GiB free for {}; new parts stay in RAM",
                            DISK_RESERVE >> 30,
                            dir.display()
                        );
                    }
                    low = !disk;
                    match spill_next_gop(&inner, reference_stream, &dir) {
                        Ok(true) => failing = false,
                        Ok(false) => break,
                        Err(e) => {
                            // Once for each run of failures: a full disk
                            // fails at every GOP.
                            if !failing {
                                log::warn!(
                                    "buffer: cannot write to {}: {e}; the buffer stays in RAM until a write works",
                                    dir.display()
                                );
                            }
                            failing = true;
                            // Drop the oldest part instead of growing in RAM.
                            set_limits(Some(0));
                            break;
                        }
                    }
                }
            }
        })?;
    Ok(Spill { wake, thread })
}

/// Delete the retired files, then move one GOP to disk. The lock is not
/// held for either. `Ok(false)` when there is no GOP to move: the rest fits
/// into RAM, or the disk has no room (`push` drops the oldest GOP then). After an
/// error the GOP stays in RAM, and the next wake-up tries it again.
fn spill_next_gop(
    inner: &Mutex<Inner>,
    reference_stream: usize,
    dir: &Path,
) -> std::io::Result<bool> {
    let (retired, gop) = {
        let mut g = lock(inner);
        let retired = std::mem::take(&mut g.retired);
        let gop = if g.limits.disk && g.ram_bytes > g.limits.spill_above {
            oldest_ram_gop(&g, reference_stream)
        } else {
            Vec::new()
        };
        (retired, gop)
    };
    drop(retired);
    if gop.is_empty() {
        return Ok(false);
    }
    let spilled = write_gop(&gop, dir)?;
    use_spilled(&mut lock(inner), reference_stream, &spilled);
    Ok(true)
}

/// The payloads of the oldest completed GOP that is in RAM.
fn oldest_ram_gop(g: &Inner, reference_stream: usize) -> Vec<Arc<[u8]>> {
    let mut gop = Vec::new();
    for p in &g.packets {
        if !gop.is_empty() && p.keyframe && p.stream_index == reference_stream {
            return gop;
        }
        if let Payload::Ram(data) = &p.payload {
            gop.push(Arc::clone(data));
        }
    }
    // No keyframe after it: the GOP is not complete.
    Vec::new()
}

/// Write `gop` to a new file. Returns the place of each payload by its RAM
/// address, which stays unique while `gop` holds the data. On an error the
/// partial file is removed.
fn write_gop(gop: &[Arc<[u8]>], dir: &Path) -> std::io::Result<HashMap<*const u8, Payload>> {
    std::fs::create_dir_all(dir)?;
    let id = NEXT_GOP.fetch_add(1, Ordering::Relaxed);
    let file = Arc::new(DiskFile {
        path: dir.join(format!("gop-{id:08}.bin")),
    });
    let mut writer = std::io::BufWriter::new(std::fs::File::create(&file.path)?);
    let mut spilled = HashMap::with_capacity(gop.len());
    let mut offset = 0;
    for data in gop {
        writer.write_all(data)?;
        let (file, len) = (Arc::clone(&file), data.len());
        spilled.insert(data.as_ptr(), Payload::Disk { file, offset, len });
        offset += len as u64;
    }
    writer.flush()?;
    Ok(spilled)
}

/// Point the packets that are still in the buffer to their spilled payload.
/// Packets evicted during the write are gone; the file goes with `spilled`
/// when no packet uses it. Later GOPs can share a payload (silent audio)
/// and keep it: else they would hold this file.
fn use_spilled(g: &mut Inner, reference_stream: usize, spilled: &HashMap<*const u8, Payload>) {
    for p in &mut g.packets {
        let Payload::Ram(data) = &p.payload else {
            continue;
        };
        if let Some(on_disk) = spilled.get(&data.as_ptr()) {
            g.ram_bytes -= data.len();
            p.payload = on_disk.clone();
        } else if p.keyframe && p.stream_index == reference_stream {
            break;
        }
    }
}

/// Remove `gop-*.bin` files left behind by a previous process, not those
/// that another buffer of this process wrote.
fn cleanup_stale_gops(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("gop-")?.strip_suffix(".bin"))
        else {
            continue;
        };
        let ours = id
            .parse::<u64>()
            .is_ok_and(|id| id < NEXT_GOP.load(Ordering::Relaxed));
        if !ours {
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

    /// All packets of `s` with their payloads.
    fn loaded(s: &Snapshot) -> Vec<EncodedPacket> {
        let mut reader = None;
        s.packets
            .iter()
            .map(|p| p.load(&mut reader).unwrap())
            .collect()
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
    fn capped_only_while_the_byte_cap_cuts_the_time() {
        let buf = ReplayBuffer::with_max_bytes(10, 0, 7000);
        fill(&buf, 30 * 6 + 1);
        assert!(buf.capped());
        buf.clear();
        assert!(!buf.capped());
        fill(&buf, 30 * 2);
        assert!(!buf.capped(), "not full yet");
        buf.clear();
        fill(&buf, 30 * 6 + 1);
        assert!(buf.bytes() <= 7000, "a clear keeps the cap");
        // The time is the limit.
        let buf = ReplayBuffer::new(1, 0);
        fill(&buf, 30 * 6 + 1);
        assert!(!buf.capped());
    }

    #[test]
    fn the_total_limit_follows_the_free_space() {
        const GIB: usize = 1 << 30;
        let disk = |on_disk: usize, free: u64| total_limit(0, on_disk * GIB, free << 30);
        assert_eq!(disk(0, 100), 95 * GIB);
        assert_eq!(disk(20, 80), 95 * GIB, "the own files do not count");
        assert_eq!(disk(20, 5), 20 * GIB, "no growth into the reserve");
        assert_eq!(disk(20, 0), 20 * GIB);
        assert_eq!(disk(0, 0), 2 * GIB);
        // 2 GiB in RAM and the rest on disk.
        let both = |on_disk: usize, free: u64| total_limit(2 * GIB, on_disk * GIB, free << 30);
        assert_eq!(both(0, 100), 97 * GIB);
        assert_eq!(both(20, 5), 22 * GIB);
        assert_eq!(both(0, 5), 2 * GIB, "RAM only");
        // A nearly full disk gets nothing, also when all goes to disk. Files
        // above the smallest total are replaced one by one.
        let spill = |total, free: u64| may_spill(total, free << 30);
        assert!(spill(disk(0, 6), 6));
        assert!(!spill(disk(0, 5), 5));
        assert!(!spill(disk(1, 5), 5));
        assert!(spill(disk(20, 5), 5));
        assert!(!spill(both(0, 5), 5));
        assert!(spill(both(1, 5), 5));
    }

    /// Wait until the spill thread has done its work and `files` are left.
    fn settle(buf: &ReplayBuffer, dir: &Path, files: usize) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while {
            let g = buf.lock();
            g.ram_bytes > g.limits.spill_above || !g.retired.is_empty()
        } || count_gop_files(dir) != files
        {
            assert!(
                std::time::Instant::now() < end,
                "{} files, not {files}",
                count_gop_files(dir)
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn only_the_part_above_the_ram_limit_goes_to_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("over");
        // A GOP has 3000 B. Room for four in RAM.
        let buf = ReplayBuffer::spilling(8, 0, 12_000, 1 << 20, dir.clone());
        let ram = ReplayBuffer::new(8, 0);
        let push = |frames: std::ops::Range<i64>| {
            for i in frames {
                buf.push(pkt(0, i, i % 30 == 0, 100));
                ram.push(pkt(0, i, i % 30 == 0, 100));
            }
        };
        push(0..30 * 4);
        assert!(!dir.exists(), "it fits into RAM");
        // Over the limit: the oldest GOP goes.
        push(30 * 4..30 * 5 + 1);
        settle(&buf, &dir, 2);
        let s = buf.snapshot();
        assert!(s.packets[..60].iter().all(on_disk));
        assert!(!s.packets[60..].iter().any(on_disk));
        assert_eq!(loaded(&s), loaded(&ram.snapshot()));
        // Full by time: 8 GOPs, 5 of them on disk. The rest of the files is
        // gone, but the clip in `s` keeps its two.
        push(30 * 5 + 1..30 * 20 + 1);
        settle(&buf, &dir, 2 + 5);
        assert!(!buf.capped());
        assert_eq!(loaded(&buf.snapshot()), loaded(&ram.snapshot()));
        assert_eq!(loaded(&s)[0].pts, 0);
        assert_eq!(buf.bytes(), ram.bytes());
        assert!(buf.lock().ram_bytes <= 12_000);
        drop(s);
        assert_eq!(count_gop_files(&dir), 5);
        buf.clear();
        settle(&buf, &dir, 0);
        assert_eq!((buf.bytes(), buf.lock().ram_bytes), (0, 0));
    }

    #[test]
    fn a_failing_disk_drops_the_oldest_part_and_keeps_recording() {
        let tmp = tempfile::tempdir().unwrap();
        // A file in place of the directory: every write fails.
        let dir = tmp.path().join("blocked");
        std::fs::write(&dir, b"").unwrap();
        let buf = ReplayBuffer::spilling(60, 0, 6000, 12_000, dir);
        fill(&buf, 30 * 20 + 1);
        assert!(buf.capped());
        assert!(buf.bytes() <= 12_000, "{}", buf.bytes());
        let s = buf.snapshot();
        assert!(s.packets[0].keyframe);
        assert_eq!(s.packets.last().unwrap().pts, 30 * 20 * FRAME);
    }

    #[test]
    fn without_room_on_the_disk_the_buffer_stays_in_ram() {
        let tmp = tempfile::tempdir().unwrap();
        let buf = ReplayBuffer::new(60, 0);
        fill(&buf, 30 * 4);
        let set = |disk| {
            buf.lock().limits = Limits {
                spill_above: 6000,
                total: usize::MAX,
                ram: usize::MAX,
                disk,
            }
        };
        set(false);
        assert!(!spill_next_gop(&buf.inner, 0, tmp.path()).unwrap());
        assert_eq!(count_gop_files(tmp.path()), 0);
        set(true);
        assert!(spill_next_gop(&buf.inner, 0, tmp.path()).unwrap());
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
        let bytes: usize = s.packets.iter().map(|p| p.size()).sum();
        assert_eq!(buf.bytes(), bytes);
    }

    #[test]
    fn keep_from_starts_at_the_keyframe_before() {
        let buf = ReplayBuffer::new(20, 0);
        // Video packets come out 5 frames after the audio of the same time.
        for i in 0..300 {
            buf.push(pkt(1, i + 5, true, 10));
            buf.push(pkt(0, i, i % 30 == 0, 100));
        }
        let full = buf.snapshot();
        for (from, start) in [(150, 150), (151, 150), (179, 150), (180, 180), (299, 270)] {
            let mut s = full.clone();
            s.keep_from(from * FRAME);
            assert!(s.packets[0].keyframe && s.packets[0].stream_index == 0);
            assert_eq!(s.packets[0].pts, start * FRAME, "from {from}");
            let of = |stream| {
                let mut pts: Vec<i64> = s
                    .packets
                    .iter()
                    .filter(|p| p.stream_index == stream)
                    .map(|p| p.pts / FRAME)
                    .collect();
                pts.sort_unstable();
                pts
            };
            assert_eq!(of(0), (start..300).collect::<Vec<_>>());
            assert_eq!(of(1), (start..305).collect::<Vec<_>>());
        }
        // Older than the buffer: all of it stays.
        let mut s = full.clone();
        s.keep_from(-FRAME);
        assert_eq!(loaded(&s), loaded(&full));
        let mut none = Snapshot::default();
        none.keep_from(0);
        assert!(none.packets.is_empty());
    }

    #[test]
    fn snapshot_independent_of_later_pushes() {
        let buf = ReplayBuffer::new(1, 0);
        fill(&buf, 45);
        let s = buf.snapshot();
        let before = loaded(&s);
        fill(&buf, 300);
        buf.clear();
        assert_eq!(loaded(&s), before);
        assert!(s.duration() > 0);
    }

    #[test]
    fn tap_starts_at_the_last_keyframe() {
        let buf = ReplayBuffer::new(10, 0);
        buf.push(pkt(0, 0, true, 100));
        buf.push(pkt(0, 1, false, 100));
        buf.push(pkt(0, 2, true, 100));
        buf.push(pkt(1, 2, true, 10));
        buf.push(pkt(0, 3, false, 100));
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        buf.set_tap(Some(tx));
        buf.push(pkt(0, 4, false, 100));
        let got: Vec<_> = rx
            .try_iter()
            .map(|p| (p.stream_index, p.pts, p.keyframe))
            .collect();
        let want: Vec<_> = [(0, 2, true), (1, 2, true), (0, 3, false), (0, 4, false)]
            .map(|(s, i, k)| (s, pkt(s, i, k, 1).pts, k))
            .to_vec();
        assert_eq!(got, want);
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

    fn on_disk(p: &StoredPacket) -> bool {
        matches!(p.payload, Payload::Disk { .. })
    }

    /// The payload of packet `i`. It starts as an Opus packet with one
    /// frame does: the MKV demuxer drops packets that are not valid Opus.
    fn pattern(i: i64, size: usize) -> Vec<u8> {
        let mut data = vec![(i % 251) as u8; size];
        data[0] = 0xfc;
        data
    }

    fn fill_patterned(buf: &ReplayBuffer, frames: i64, size: usize) {
        for i in 0..frames {
            buf.push(EncodedPacket {
                stream_index: 0,
                data: Arc::from(pattern(i, size)),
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
        let mut disk = ReplayBuffer::with_disk_dir(2, 0, dir.clone());
        assert!(!stale.exists(), "stale gop file should be cleaned on start");

        fill_patterned(&ram, 30 * 6 + 7, 128);
        fill_patterned(&disk, 30 * 6 + 7, 128);

        assert_eq!(disk.len(), ram.len());
        assert_eq!(disk.bytes(), ram.bytes());
        assert_eq!(disk.duration(), ram.duration());
        // Completed GOPs are on disk, old GOPs were evicted (2 s keep + 1 active GOP).
        disk.stop_spill();
        assert_eq!(count_gop_files(&dir), 2);
        let s = disk.snapshot();
        assert!(s.packets[..60].iter().all(on_disk));
        assert!(!s.packets[60..].iter().any(on_disk));
        assert_eq!(loaded(&s), loaded(&ram.snapshot()));
        drop(s);

        // Byte cap evicts old GOP files too.
        let cap_dir = tmp.path().join("cap");
        let capped = ReplayBuffer::with_max_bytes(10, 0, 7000);
        let done = || while spill_next_gop(&capped.inner, 0, &cap_dir).unwrap() {};
        fill_patterned(&capped, 30 * 6 + 1, 100);
        assert!(capped.bytes() <= 7000, "{}", capped.bytes());
        done();
        assert_eq!(count_gop_files(&cap_dir), 2);

        // Drop cleans up all remaining GOP files.
        drop(disk);
        assert_eq!(count_gop_files(&dir), 0);
        drop(capped);
        assert_eq!(count_gop_files(&cap_dir), 0);
    }

    #[test]
    fn disk_snapshot_survives_eviction_and_a_new_buffer() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("inflight");
        let mut buf = ReplayBuffer::with_disk_dir(1, 0, dir.clone());
        // Push 2 full GOPs so GOP 0 is spilled to disk.
        fill_patterned(&buf, 30 * 2, 256);
        buf.stop_spill();
        let s = buf.snapshot();
        assert!(on_disk(&s.packets[0]));
        buf.spill = Some(start_spill_thread(&buf.inner, 0, dir.clone()).unwrap());

        // Evict everything in the live buffer, clear it and fill it again,
        // then start a second buffer in the same directory (a resume).
        fill_patterned(&buf, 30 * 5, 256);
        buf.clear();
        fill_patterned(&buf, 30 * 2, 128);
        drop(buf);
        assert_eq!(count_gop_files(&dir), 1, "only the file that `s` holds");
        let mut next = ReplayBuffer::with_disk_dir(1, 0, dir.clone());
        fill_patterned(&next, 30 * 2, 64);

        // The files that `s` holds must still be there and intact.
        let recovered = loaded(&s);
        assert_eq!(recovered.len(), 60);
        for (i, p) in recovered.iter().enumerate() {
            assert_eq!(p.data[..], pattern(i as i64, 256));
        }
        drop(s);
        next.stop_spill();
        assert_eq!(count_gop_files(&dir), 1);
        drop(next);
        assert_eq!(count_gop_files(&dir), 0);
    }

    /// The steps of the spill thread by hand, with the races between them.
    #[test]
    fn snapshot_and_eviction_during_a_spill() {
        let tmp = tempfile::tempdir().unwrap();
        let buf = ReplayBuffer::new(1, 0);
        fill_patterned(&buf, 30 * 2, 64);
        let want = loaded(&buf.snapshot());

        // A snapshot between the write and the swap reads from RAM, a later
        // one from the file. Both have the same content.
        let gop = oldest_ram_gop(&buf.lock(), 0);
        assert_eq!(gop.len(), 30);
        let spilled = write_gop(&gop, tmp.path()).unwrap();
        let during = buf.snapshot();
        use_spilled(&mut buf.lock(), 0, &spilled);
        let after = buf.snapshot();
        assert!(!during.packets.iter().any(on_disk));
        assert_eq!(after.packets.iter().filter(|p| on_disk(p)).count(), 30);
        assert_eq!(loaded(&during), want);
        assert_eq!(loaded(&after), want);
        drop((spilled, during, after));
        assert!(oldest_ram_gop(&buf.lock(), 0).is_empty());

        // A clear during the write: the swap changes nothing, the file goes.
        buf.clear();
        assert!(!spill_next_gop(&buf.inner, 0, tmp.path()).unwrap());
        assert_eq!(count_gop_files(tmp.path()), 0);
        fill_patterned(&buf, 30 * 2, 64);
        let gop = oldest_ram_gop(&buf.lock(), 0);
        let spilled = write_gop(&gop, tmp.path()).unwrap();
        buf.clear();
        fill_patterned(&buf, 10, 64);
        use_spilled(&mut buf.lock(), 0, &spilled);
        assert!(!buf.snapshot().packets.iter().any(on_disk));
        assert_eq!(count_gop_files(tmp.path()), 1);
        drop(spilled);
        assert_eq!(count_gop_files(tmp.path()), 0);
    }

    #[test]
    fn a_failed_spill_stays_in_ram_and_is_tried_again() {
        let tmp = tempfile::tempdir().unwrap();
        // A file in place of the directory: every write fails.
        let dir = tmp.path().join("blocked");
        std::fs::write(&dir, b"").unwrap();
        let buf = ReplayBuffer::new(10, 0);
        fill_patterned(&buf, 30 * 3, 64);
        let want = loaded(&buf.snapshot());
        assert!(spill_next_gop(&buf.inner, 0, &dir).is_err());
        assert_eq!(loaded(&buf.snapshot()), want);

        std::fs::remove_file(&dir).unwrap();
        assert!(spill_next_gop(&buf.inner, 0, &dir).unwrap());
        assert!(spill_next_gop(&buf.inner, 0, &dir).unwrap());
        // The newest GOP stays.
        assert!(!spill_next_gop(&buf.inner, 0, &dir).unwrap());
        let s = buf.snapshot();
        assert_eq!(s.packets.iter().filter(|p| on_disk(p)).count(), 60);
        assert_eq!(loaded(&s), want);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_keeps_the_gop_in_ram_and_leaves_no_file() {
        let tmp = tempfile::tempdir().unwrap();
        // The next GOP file, whatever its id, opens /dev/full. Other tests
        // take ids at the same time.
        let next = NEXT_GOP.load(Ordering::Relaxed);
        for id in next..next + 5000 {
            let link = tmp.path().join(format!("gop-{id:08}.bin"));
            std::os::unix::fs::symlink("/dev/full", link).unwrap();
        }
        let buf = ReplayBuffer::new(10, 0);
        fill_patterned(&buf, 30 * 2, 64);
        let want = loaded(&buf.snapshot());
        let e = spill_next_gop(&buf.inner, 0, tmp.path()).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::StorageFull);
        assert!(!buf.snapshot().packets.iter().any(on_disk));
        assert_eq!(loaded(&buf.snapshot()), want);
        assert_eq!(count_gop_files(tmp.path()), 4999);
    }

    /// `push` and `clear` run on the encode threads: they never delete.
    #[test]
    fn eviction_and_clear_leave_the_delete_to_the_spill_thread() {
        let tmp = tempfile::tempdir().unwrap();
        let buf = ReplayBuffer::new(1, 0);
        let spill = || while spill_next_gop(&buf.inner, 0, tmp.path()).unwrap() {};
        fill_patterned(&buf, 30 * 2, 64);
        spill();
        assert_eq!(count_gop_files(tmp.path()), 1);
        buf.push(pkt(0, 60, true, 64));
        buf.push(pkt(0, 61, false, 64));
        assert_eq!(buf.snapshot().packets[0].pts, 30 * FRAME, "GOP 0 is out");
        assert_eq!(count_gop_files(tmp.path()), 1);
        spill();
        assert_eq!(count_gop_files(tmp.path()), 1, "GOP 1 only");
        buf.clear();
        assert_eq!(count_gop_files(tmp.path()), 1);
        spill();
        assert_eq!(count_gop_files(tmp.path()), 0);
    }

    /// The disk is slower than the encoder: the ring moves on during each
    /// write. Order and content stay those of RAM mode, within the cap.
    #[test]
    fn a_slow_disk_keeps_the_order_and_the_byte_cap() {
        const CAP: usize = 30 * 100 * 4;
        let tmp = tempfile::tempdir().unwrap();
        let ram = ReplayBuffer::with_max_bytes(10, 0, CAP);
        let disk = ReplayBuffer::with_max_bytes(10, 0, CAP);
        // Silent audio shares one payload between all its packets.
        let silence: Arc<[u8]> = Arc::from([7u8; 3]);
        let push_gops = |gops: std::ops::Range<i64>| {
            for i in gops.start * 30..gops.end * 30 {
                let video = EncodedPacket {
                    data: Arc::from(vec![(i % 251) as u8; 90]),
                    ..pkt(0, i, i % 30 == 0, 0)
                };
                let audio = EncodedPacket {
                    data: Arc::clone(&silence),
                    ..pkt(1, i + 5, true, 0)
                };
                for p in [audio, video] {
                    ram.push(p.clone());
                    disk.push(p);
                }
            }
        };
        push_gops(0..3);
        for step in 1..8 {
            let gop = oldest_ram_gop(&disk.lock(), 0);
            let spilled = write_gop(&gop, tmp.path()).unwrap();
            push_gops(step * 3..step * 3 + 3);
            use_spilled(&mut disk.lock(), 0, &spilled);
            assert!(disk.bytes() <= CAP);
            assert_eq!(disk.bytes(), ram.bytes());
            assert_eq!(loaded(&disk.snapshot()), loaded(&ram.snapshot()));
        }
        while spill_next_gop(&disk.inner, 0, tmp.path()).unwrap() {}
        assert!(on_disk(&disk.snapshot().packets[0]));
        assert_eq!(loaded(&disk.snapshot()), loaded(&ram.snapshot()));
    }

    /// Save `s` as an Opus track and read the pattern byte of each packet.
    fn save_and_read(s: &Snapshot, clip: &Path) -> Result<Vec<u8>, crate::EncodeError> {
        let stream = crate::AudioEncoder::open(128_000, 0, "t")?
            .stream_params()
            .clone();
        crate::save_mkv(s, &[stream], clip)?;
        let mut input = ffmpeg_next::format::input(clip)?;
        let bytes = input.packets().map(|(_, p)| p.data().unwrap()[1]);
        Ok(bytes.collect())
    }

    fn gop_path(p: &StoredPacket) -> &Path {
        let Payload::Disk { file, .. } = &p.payload else {
            panic!("the packet is not on disk");
        };
        &file.path
    }

    #[test]
    fn an_unreadable_gop_cuts_the_saved_clip() {
        let tmp = tempfile::tempdir().unwrap();
        let clip = tmp.path().join("clip.mkv");
        let mut buf = ReplayBuffer::with_disk_dir(10, 0, tmp.path().join("lost"));
        fill_patterned(&buf, 30 * 3 + 5, 64);
        buf.stop_spill();
        let s = buf.snapshot();
        // A short GOP 1: the clip starts after it.
        let gop1 = std::fs::OpenOptions::new()
            .write(true)
            .open(gop_path(&s.packets[30]))
            .unwrap();
        gop1.set_len(64 * 10).unwrap();
        assert_eq!(
            save_and_read(&s, &clip).unwrap(),
            (60..95).collect::<Vec<u8>>()
        );
        // No keyframe after the lost packet: the clip ends before it.
        let mut cut = s.clone();
        cut.packets.truncate(60);
        assert_eq!(
            save_and_read(&cut, &clip).unwrap(),
            (0..40).collect::<Vec<u8>>()
        );
        // Nothing can be read: an error, not an empty clip.
        std::fs::remove_file(gop_path(&s.packets[0])).unwrap();
        cut.packets.truncate(30);
        assert!(matches!(
            save_and_read(&cut, &clip),
            Err(crate::EncodeError::Empty)
        ));
    }

    #[test]
    fn parallel_saves_survive_a_clear_and_the_end_of_the_buffer() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("buffer");
        let mut buf = ReplayBuffer::with_disk_dir(10, 0, dir.clone());
        fill_patterned(&buf, 30 * 6 + 5, 64);
        buf.stop_spill();
        let snaps = [buf.snapshot(), buf.snapshot(), buf.snapshot()];
        std::thread::scope(|scope| {
            for (i, s) in snaps.into_iter().enumerate() {
                let clip = tmp.path().join(format!("{i}.mkv"));
                scope.spawn(move || {
                    assert_eq!(
                        save_and_read(&s, &clip).unwrap(),
                        (0..185).collect::<Vec<u8>>()
                    );
                });
            }
            buf.clear();
            drop(buf);
        });
        assert_eq!(count_gop_files(&dir), 0);
    }

    #[test]
    fn snapshots_stay_intact_while_gops_spill_and_evict() {
        let tmp = tempfile::tempdir().unwrap();
        let buf = ReplayBuffer::with_disk_dir(1, 0, tmp.path().join("race"));
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                for _ in 0..20 {
                    fill_patterned(&buf, 30 * 20, 2048);
                    buf.clear();
                }
            });
            while !writer.is_finished() {
                let snap = buf.snapshot();
                std::thread::yield_now();
                for p in loaded(&snap) {
                    assert_eq!(p.data[..], pattern(p.pts / FRAME, 2048));
                }
            }
        });
    }
}
