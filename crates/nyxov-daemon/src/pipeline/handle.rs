//! The buffer handle, the drop report and the rate-limited log.

use super::*;
use nyxov_audio::rules::clip_subjects;

/// Logs at most once in each period and counts the rest.
pub struct RateLog {
    period: Duration,
    last: Option<Instant>,
    pub(super) suppressed: u64,
}

impl RateLog {
    pub fn new(period: Duration) -> Self {
        Self {
            period,
            last: None,
            suppressed: 0,
        }
    }

    /// Calls `f` with the count of suppressed events if the period passed.
    pub fn log(&mut self, f: impl FnOnce(u64)) {
        let now = Instant::now();
        if self
            .last
            .is_none_or(|l| now.duration_since(l) >= self.period)
        {
            f(self.suppressed);
            self.last = Some(now);
            self.suppressed = 0;
        } else {
            self.suppressed += 1;
        }
    }
}

/// The buffer and the stream list of a pipeline.
#[derive(Clone)]
pub struct BufferHandle {
    pub buffer: Arc<ReplayBuffer>,
    /// Index 0 is video (empty until the first frame), then audio tracks.
    pub(super) streams: Arc<Mutex<Vec<Option<StreamParams>>>>,
    /// Pts of the last audible packet of each stream; `i64::MAX` for the
    /// fixed streams, so only dynamic tracks are left out when silent.
    pub(super) audible: Arc<Mutex<Vec<i64>>>,
    /// Recent loudness (mean square, smoothed over about a second) of
    /// each stream. Only dynamic app tracks update it.
    pub(super) levels: Arc<Mutex<Vec<f32>>>,
    /// Packet time up to which a clip of the whole buffer is on disk (see
    /// [`BufferHandle::mark_saved`]).
    pub(super) saved_to: Arc<AtomicI64>,
    /// The last field, so it drops after `buffer`.
    _trim: Arc<TrimOnDrop>,
}

/// Gives the free heap memory back to the system when the last handle of
/// a buffer drops (see [`trim_heap`]).
struct TrimOnDrop;

impl Drop for TrimOnDrop {
    fn drop(&mut self) {
        trim_heap();
    }
}

/// How often the video thread gives free heap memory back to the system.
pub(super) const TRIM_PERIOD: Duration = Duration::from_secs(10);

/// Gives the free pages of all malloc arenas back to the system.
///
/// The encode threads allocate the packets in their malloc arenas, and the
/// buffer frees the oldest packets as new ones come. glibc keeps freed
/// pages resident, and the holes between live packets of other sizes
/// stay. Thus RSS rises above the live data by a varying amount. After a
/// restart (a pause and a resume) the kept old buffer and the new buffer
/// live together for some seconds, and RSS stays at that peak. A trim
/// after each buffer drop and every `TRIM_PERIOD` keeps RSS at the live
/// data.
pub(super) fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only releases free heap pages.
    unsafe {
        libc::malloc_trim(0);
    }
}

impl BufferHandle {
    pub(crate) fn new(buffer: Arc<ReplayBuffer>, streams: Vec<Option<StreamParams>>) -> Self {
        Self {
            buffer,
            audible: Arc::new(Mutex::new(vec![i64::MAX; streams.len()])),
            levels: Arc::new(Mutex::new(vec![0.0; streams.len()])),
            streams: Arc::new(Mutex::new(streams)),
            saved_to: Arc::new(AtomicI64::new(0)),
            _trim: Arc::new(TrimOnDrop),
        }
    }

    /// True once the buffer holds a packet.
    pub fn has_output(&self) -> bool {
        !self.buffer.is_empty()
    }

    /// A copy of the buffer and its stream list, or `None` before the
    /// video encoder opened. Dynamic audio tracks with no audible packet in
    /// the clip window are pruned and stream indices remapped cleanly.
    /// `last` keeps that many seconds, back to the keyframe before them;
    /// all of the buffer if it holds less.
    pub fn snapshot(&self, last: Option<u32>) -> Option<(Snapshot, Vec<StreamParams>)> {
        // Snapshot packets FIRST, then lock `streams`: `audio_loop` always
        // pushes a new dynamic `StreamParams` before pushing packets with
        // that `stream_index`, so every packet in `snap` is guaranteed to
        // have a matching entry in `streams`.
        let mut snap = self.buffer.snapshot();
        if snap.packets.is_empty() {
            return None;
        }
        if let Some(seconds) = last {
            // Count back from the end that `trim_end` leaves, or the clip
            // would be too short.
            let mut trimmed = snap.packets.clone();
            trim_end(&mut trimmed);
            let end = trimmed
                .iter()
                .filter(|p| p.stream_index == 0)
                .map(|p| p.pts + p.duration)
                .max()
                .unwrap_or(0);
            snap.keep_from(end - i64::from(seconds) * i64::from(nyxov_encode::TIME_BASE_DEN));
        }
        let streams: Vec<StreamParams> =
            lock(&self.streams).iter().cloned().collect::<Option<_>>()?;
        if streams.is_empty() {
            return Some((snap, streams));
        }
        let mut present = vec![false; streams.len()];
        if let Some(video) = present.first_mut() {
            *video = true;
        }
        let start = snap.packets.iter().map(|p| p.pts).min().unwrap_or(0);
        let audible = lock(&self.audible);
        for p in &snap.packets {
            if let Some(slot) = present.get_mut(p.stream_index)
                && audible.get(p.stream_index).is_none_or(|&t| t >= start)
            {
                *slot = true;
            }
        }
        drop(audible);
        let mut remap = vec![0usize; streams.len()];
        let mut kept = Vec::with_capacity(streams.len());
        for (old, (sp, &keep)) in streams.into_iter().zip(&present).enumerate() {
            if keep {
                remap[old] = kept.len();
                kept.push(sp);
            }
        }
        if kept.len() < present.len() {
            log::info!(
                "clip: {} silent audio track(s) left out",
                present.len() - kept.len()
            );
        }
        snap.packets
            .retain(|p| present.get(p.stream_index).is_some_and(|&keep| keep));
        for p in &mut snap.packets {
            p.stream_index = remap[p.stream_index];
        }
        trim_end(&mut snap.packets);
        Some((snap, kept))
    }

    /// A clip with the whole buffer up to packet time `end` is on disk.
    /// The encoder may then open again at a larger picture size.
    pub fn mark_saved(&self, end: i64) {
        self.saved_to.fetch_max(end, Ordering::Relaxed);
    }

    /// The title of the loudest app track that played in about the last
    /// second, if any. The game fallback when no focused window is known.
    pub fn loudest_app(&self) -> Option<String> {
        /// Mean square of about -60 dBFS.
        const AUDIBLE: f32 = 1e-6;
        let levels = lock(&self.levels).clone();
        let streams = lock(&self.streams);
        let heard: Vec<(&str, f32)> = (levels.iter().enumerate())
            .filter(|(_, l)| **l > AUDIBLE)
            .filter_map(|(i, l)| Some((streams.get(i)?.as_ref()?.title.as_deref()?, *l)))
            .collect();
        let subjects = clip_subjects(heard.iter().map(|(t, _)| *t).collect());
        (heard.iter().filter(|(t, _)| subjects.contains(t)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(t, _)| t.to_string())
    }

    /// The stream list (index 0 video, then audio) once the video encoder
    /// opened, else `None`.
    pub fn stream_list(&self) -> Option<Vec<StreamParams>> {
        lock(&self.streams).iter().cloned().collect()
    }

    /// Seconds of content in the buffer.
    pub fn seconds(&self) -> u32 {
        u32::try_from(self.buffer.duration() / 1_000_000).unwrap_or(u32::MAX)
    }
}

/// The causes of [`drop_counts`], in its order.
const DROP_CAUSES: [&str; 6] = [
    "acquire_timeout",
    "pacer_late",
    "channel_full",
    "dmabuf_import_fail",
    "encoder_err",
    "capture_skip",
];

/// How often the video thread logs the new drops.
pub(super) const DROP_LOG_PERIOD: Duration = Duration::from_secs(30);

/// Dropped video frames since the start, by cause ([`DROP_CAUSES`]).
pub(super) fn drop_counts(flags: &Flags, capture: Option<&Mutex<CaptureSource>>) -> [u64; 6] {
    let d = capture.map(|c| lock(c).diagnostics()).unwrap_or_default();
    let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let skip = d.dropped.saturating_sub(d.channel_full);
    [
        n(&flags.acquire_timeout),
        n(&flags.pacer_late),
        d.channel_full + n(&flags.channel_full),
        n(&flags.import_fail),
        n(&flags.encoder_err),
        skip,
    ]
}

/// The drops between two [`drop_counts`], or `None` when there are none.
pub(super) fn drop_report(old: &[u64; 6], new: &[u64; 6]) -> Option<String> {
    let parts: Vec<String> = DROP_CAUSES
        .iter()
        .zip(old.iter().zip(new))
        .filter(|(_, (o, n))| n > o)
        .map(|(cause, (o, n))| format!("{cause}={}", n - o))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Cuts every stream to the shortest end so audio and video finish together.
/// Stream ends are `max(pts + duration)`. Audio streams whose end trails the
/// newest by over 1 s (a dynamic app track gone quiet) are ignored, or
/// they would cut the whole clip. Audio at or past the cut is dropped. Video
/// is dropped from the decode-order tail while its pts is at or past the cut,
/// which never removes a reference of a kept packet. Does nothing without
/// video, or if the cut would leave no video.
pub(super) fn trim_end(packets: &mut Vec<StoredPacket>) {
    // Times use the fixed time base: TIME_BASE_DEN ticks per second.
    let stale = i64::from(nyxov_encode::TIME_BASE_DEN);
    let mut ends: HashMap<usize, i64> = HashMap::new();
    for p in packets.iter() {
        let end = ends.entry(p.stream_index).or_insert(i64::MIN);
        *end = (*end).max(p.pts + p.duration);
    }
    let (Some(&video_end), Some(&newest)) = (ends.get(&0), ends.values().max()) else {
        return;
    };
    let cut = ends
        .iter()
        .filter(|&(&i, &end)| i == 0 || end >= newest - stale)
        .map(|(_, &end)| end)
        .min()
        .unwrap_or(video_end);
    let video_drop: Vec<usize> = packets
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, p)| p.stream_index == 0)
        .take_while(|(_, p)| p.pts >= cut)
        .map(|(i, _)| i)
        .collect();
    if video_drop.len() == packets.iter().filter(|p| p.stream_index == 0).count() {
        return;
    }
    let mut i = 0;
    packets.retain(|p| {
        i += 1;
        if p.stream_index == 0 {
            !video_drop.contains(&(i - 1))
        } else {
            p.pts < cut
        }
    });
}
