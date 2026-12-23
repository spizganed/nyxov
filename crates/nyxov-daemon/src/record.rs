//! Full recording: the encoded packets that go into the replay buffer
//! also stream to an MKV file on disk. No second encode runs.
//!
//! A recording taps the buffer of the live pipeline (see
//! [`nyxov_encode::ReplayBuffer::set_tap`]) and writes from the last video
//! keyframe before the start on, so nothing after the key press is missing. The header of the file lists the streams that exist when
//! it opens: video, the fixed audio tracks (`All` and `Mic`, or `Desktop`
//! and `Mic`) and the app tracks that played so far. MKV cannot add a
//! stream after the header, so an app that starts to play later goes to a
//! file of its own next to the recording (`<name>.track<N>.mka`, with the
//! same start). At the end of the file a stream copy merges those into
//! it; a failed merge leaves them in place. The audio comes about 120 ms
//! after the video of the same time, so the video waits for it and a
//! stop waits until the audio reaches the end of the video: all tracks
//! end together, as in a clip.
//!
//! The file ends, and the next one starts (a new name, as for a clip),
//! when the stream changes under the recording: the pipeline stops (pause,
//! failure, allowlist app gone) or the video encoder opens again (the
//! frame kind changes). The recording stays on through a pause and goes on in a new
//! file when the buffer runs again. Bytes go to disk every few seconds, so
//! a crash leaves a playable file without an index. A stop, and a daemon
//! stop, write the trailer.
//!
//! Each [`Recording::mark`] becomes a Matroska chapter: the muxer writes
//! the chapters that came after the header in the trailer.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nyxov_core::ContainerKind;
use nyxov_encode::{Container, EncodedPacket, StreamParams, StreamWriter, TIME_BASE_DEN};

use crate::pipeline::BufferHandle;

/// Packets that wait for the writer: about a minute of video and audio.
/// A writer that falls this far behind (a stalled disk) ends the file.
const TAP_QUEUE: usize = 16_384;
/// How often the writer looks at the stop flag and for a live buffer.
const POLL: Duration = Duration::from_millis(200);
/// How often the writer checks that its buffer is still the live one.
const ALIVE_CHECK: Duration = Duration::from_secs(1);
/// How often all packets go to the file. A crash loses about this much.
const FLUSH: Duration = Duration::from_secs(1);

/// The live pipeline buffer, `None` while no pipeline runs.
pub type Live = Box<dyn Fn() -> Option<BufferHandle> + Send>;

/// Called once when a write error ends the recording (disk full).
pub type OnError = Box<dyn Fn(&str) + Send>;

/// Counts background late-track merge threads so daemon exit can wait
/// for them without blocking [`Recording::stop`].
#[derive(Default)]
pub struct Merges {
    active: Mutex<usize>,
    done: Condvar,
    /// The daemon exits: do not wait for a player any more.
    stop: AtomicBool,
}

impl Merges {
    fn start(self: &Arc<Self>) -> MergeGuard {
        *lock(&self.active) += 1;
        MergeGuard(Arc::clone(self))
    }

    /// For the exit: wait until all running merges finish, at most `timeout`.
    pub fn wait(&self, timeout: Duration) {
        self.stop.store(true, Ordering::Relaxed);
        let n = lock(&self.active);
        let (n, res) = self
            .done
            .wait_timeout_while(n, timeout, |n| *n > 0)
            .unwrap_or_else(|e| e.into_inner());
        if res.timed_out() {
            log::warn!(
                "shutdown: {} late-track merge(s) did not finish in {} s; side files kept",
                *n,
                timeout.as_secs()
            );
        }
    }
}

struct MergeGuard(Arc<Merges>);

impl Drop for MergeGuard {
    fn drop(&mut self) {
        *lock(&self.0.active) -= 1;
        self.0.done.notify_all();
    }
}

fn spawn_merge(merges: &Arc<Merges>, f: impl FnOnce() + Send + 'static) {
    let guard = merges.start();
    if let Err(e) = std::thread::Builder::new()
        .name("nyxov-record-merge".into())
        .spawn(move || {
            let _guard = guard;
            f();
        })
    {
        log::error!("recording: merge thread: {e}");
    }
}

/// What the writer thread shares with [`Recording`].
#[derive(Default)]
struct Shared {
    /// The file being written, or the last one.
    path: Mutex<Option<PathBuf>>,
    /// The marks of the open file (ns on the packet clock). `None` while
    /// no file is open.
    marks: Mutex<Option<Vec<i64>>>,
}

/// A running recording. Stop it with [`Recording::stop`]; a drop stops it
/// too.
pub struct Recording {
    stop: Arc<AtomicBool>,
    shared: Arc<Shared>,
    started: Instant,
    thread: Option<JoinHandle<()>>,
}

impl Recording {
    /// Start writing the buffers that `live` gives into files in `dir`,
    /// tagged `game` (the app that owned the time before the start).
    /// Late-track merge threads are tracked in `merges` so [`Self::stop`]
    /// returns as soon as the file is closed.
    pub fn start(
        dir: PathBuf,
        game: Option<String>,
        live: Live,
        merges: Arc<Merges>,
        on_error: OnError,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared::default());
        let (s, p) = (Arc::clone(&stop), Arc::clone(&shared));
        let thread = std::thread::Builder::new()
            .name("nyxov-record".into())
            .spawn(move || run(&dir, game.as_deref(), &live, &s, &p, &merges, &on_error))?;
        log::info!("recording: started");
        Ok(Self {
            stop,
            shared,
            started: Instant::now(),
            thread: Some(thread),
        })
    }

    /// The file being written, or the last one. `None` before the first
    /// keyframe.
    pub fn path(&self) -> Option<PathBuf> {
        lock(&self.shared.path).clone()
    }

    /// Mark this moment in the file being written. An error while no file
    /// is open (a paused buffer, or before the first keyframe).
    pub fn mark(&self) -> Result<(), String> {
        let now = nyxov_audio::monotonic_ns();
        lock(&self.shared.marks)
            .as_mut()
            .ok_or("the recording writes no file now (paused, or it just started)")?
            .push(now);
        log::info!("recording: marker set");
        Ok(())
    }

    /// Seconds since the start.
    pub fn seconds(&self) -> u32 {
        u32::try_from(self.started.elapsed().as_secs()).unwrap_or(u32::MAX)
    }

    /// True after the stop, and when the writer ended by itself (a write
    /// error).
    pub fn ended(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Finish the file and end the recording. The path stays readable.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
            log::info!("recording: stopped after {} s", self.seconds());
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.stop();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Write one file for each stretch of one live buffer until the stop.
/// Late-track merges keep running in the background (see [`Out::finish`]).
fn run(
    dir: &Path,
    game: Option<&str>,
    live: &Live,
    stop: &AtomicBool,
    shared: &Shared,
    merges: &Arc<Merges>,
    on_error: &OnError,
) {
    while !stop.load(Ordering::Relaxed) {
        let ready = live()
            .filter(BufferHandle::has_output)
            .and_then(|h| Some((h.stream_list()?, h)));
        let Some((streams, handle)) = ready else {
            std::thread::sleep(POLL);
            continue;
        };
        let (tx, rx) = mpsc::sync_channel(TAP_QUEUE);
        handle.buffer.set_tap(Some(tx));
        let alive = || live().is_some_and(|h| Arc::ptr_eq(&h.buffer, &handle.buffer));
        let params = |i: usize| handle.stream_list()?.get(i).cloned();
        let r = write_file(
            dir, game, &streams, &params, &rx, stop, &alive, shared, merges,
        );
        handle.buffer.set_tap(None);
        if let Err(e) = r {
            log::error!("recording: {e}; recording stopped");
            on_error(&e);
            break;
        }
    }
}

/// Write the tapped packets into a new file from their first video keyframe
/// on, until the tap closes, the buffer is no longer live, or the stop.
/// No keyframe in that time: no file. `params` gives the parameters of a
/// stream that starts after the file opened (an app that starts to play).
#[allow(clippy::too_many_arguments)]
fn write_file(
    dir: &Path,
    game: Option<&str>,
    streams: &[StreamParams],
    params: &dyn Fn(usize) -> Option<StreamParams>,
    rx: &Receiver<EncodedPacket>,
    stop: &AtomicBool,
    alive: &dyn Fn() -> bool,
    shared: &Shared,
    merges: &Arc<Merges>,
) -> Result<(), String> {
    let mut out: Option<Out> = None;
    let mut align = Align::default();
    let mut ready = Vec::new();
    let (mut checked, mut flushed) = (Instant::now(), Instant::now());
    let mut stopped: Option<Instant> = None;
    let mut result = Ok(());
    loop {
        if stopped.is_none() && stop.load(Ordering::Relaxed) {
            // The audio runs behind the video (mixer latency, encoder
            // delay): wait until it reaches the end of the video.
            stopped = Some(Instant::now());
            align.stop();
        }
        if out.is_none() && stopped.is_some()
            || stopped.is_some_and(|t| align.done() || t.elapsed() >= TAIL_WAIT)
        {
            break;
        }
        match rx.recv_timeout(POLL) {
            Ok(p) => {
                if out.is_none() {
                    if p.stream_index != 0 || !p.keyframe {
                        continue;
                    }
                    let o = Out::open(dir, game, streams, &p)?;
                    log::info!(
                        "recording: writing {} ({} streams)",
                        o.file.display(),
                        streams.len()
                    );
                    // Before the path: who sees the file can mark it.
                    *lock(&shared.marks) = Some(Vec::new());
                    *lock(&shared.path) = Some(o.file.clone());
                    out = Some(o);
                }
                align.push(p, &mut ready);
                if let Some(o) = &mut out
                    && let Err(e) = o.write_all(&mut ready, params)
                {
                    result = Err(e);
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if checked.elapsed() >= ALIVE_CHECK {
            checked = Instant::now();
            if !alive() {
                break;
            }
        }
        if let Some(o) = &mut out
            && flushed.elapsed() >= FLUSH
        {
            flushed = Instant::now();
            o.flush();
        }
    }
    let Some(mut o) = out else {
        return result;
    };
    if result.is_ok() {
        // The packets that came before the end.
        for p in rx.try_iter() {
            align.push(p, &mut ready);
        }
        align.finish(&mut ready);
        result = o.write_all(&mut ready, params);
    }
    let marks = lock(&shared.marks).take().unwrap_or_default();
    o.finish(result, &marks, merges)
}

/// How long a stop waits for the audio to reach the end of the video.
/// The audio comes about 120 ms after the video of the same time (mixer
/// latency and encoder delay).
const TAIL_WAIT: Duration = Duration::from_secs(1);
/// Video waits at most this long (packet time) for the audio.
const HOLD_MAX: i64 = TIME_BASE_DEN as i64;
/// An audio stream whose end trails the newest audio end by more is not
/// waited for (as in a clip save).
const STALE: i64 = TIME_BASE_DEN as i64;

/// Holds back the video until the audio of the same time came, so that a
/// file ends with all tracks together, as a clip save does with
/// `trim_end`. Audio goes through at once. Times are packet times (all
/// streams share [`TIME_BASE_DEN`]).
#[derive(Default)]
struct Align {
    /// Video in decode order that waits for the audio.
    held: VecDeque<EncodedPacket>,
    /// End (pts + duration) of each audio stream so far.
    audio_end: HashMap<usize, i64>,
    /// End of the video so far; after the stop, the end of the file.
    video_end: Option<i64>,
    stopping: bool,
    /// True once a video packet went out.
    released: bool,
}

impl Align {
    /// The end of the slowest audio stream that is not stale. `None`
    /// without audio.
    fn audio_cut(&self) -> Option<i64> {
        let newest = *self.audio_end.values().max()?;
        self.audio_end
            .values()
            .copied()
            .filter(|&e| e >= newest - STALE)
            .min()
    }

    /// Take one packet. The packets that can be written go to `out`.
    fn push(&mut self, p: EncodedPacket, out: &mut Vec<EncodedPacket>) {
        let end = p.pts + p.duration;
        if p.stream_index == 0 {
            match self.video_end {
                // After the stop only the frames shown before the end
                // (B-frames that come out of the encoder late).
                Some(v) if self.stopping && p.pts >= v => return,
                Some(_) if self.stopping => {}
                v => self.video_end = Some(v.map_or(end, |v| v.max(end))),
            }
            self.held.push_back(p);
        } else {
            if self.stopping && self.video_end.is_some_and(|v| p.pts >= v) {
                return;
            }
            let e = self.audio_end.entry(p.stream_index).or_insert(end);
            *e = (*e).max(end);
            out.push(p);
        }
        let cut = self.audio_cut();
        let newest = self.held.back().map_or(0, |b| b.pts);
        while let Some(f) = self.held.front()
            && (cut.is_none_or(|c| f.pts < c) || f.pts + HOLD_MAX < newest)
        {
            out.extend(self.held.pop_front());
            self.released = true;
        }
    }

    /// The stop: the video ends here.
    fn stop(&mut self) {
        self.stopping = true;
    }

    /// True once the audio reached the end of the video.
    fn done(&self) -> bool {
        match (self.audio_cut(), self.video_end) {
            (Some(c), Some(v)) => c >= v,
            _ => true,
        }
    }

    /// The end of the file: the held video that no audio reached goes
    /// from the decode-order tail (that removes no reference of a kept
    /// frame); the rest goes to `out`.
    fn finish(mut self, out: &mut Vec<EncodedPacket>) {
        if self.released
            && let Some(cut) = self.audio_cut()
        {
            while self.held.back().is_some_and(|p| p.pts >= cut) {
                self.held.pop_back();
            }
        }
        out.extend(self.held);
    }
}

/// An open recording file. Streams that start after its header (apps
/// that start to play) go to a file of their own next to it, and
/// [`Out::finish`] merges them in.
struct Out {
    main: StreamWriter,
    /// Streams in the header of `main`.
    streams: usize,
    file: PathBuf,
    /// The start: pts of the first keyframe.
    start: i64,
    /// `(stream index, writer, file)` of each late stream.
    late: Vec<(usize, StreamWriter, PathBuf)>,
}

impl Out {
    fn open(
        dir: &Path,
        game: Option<&str>,
        streams: &[StreamParams],
        first: &EncodedPacket,
    ) -> Result<Self, String> {
        let (main, file) = open_file(dir, game, streams, first)?;
        Ok(Self {
            main,
            streams: streams.len(),
            file,
            start: first.pts,
            late: Vec::new(),
        })
    }

    /// Write and empty `packets`.
    fn write_all(
        &mut self,
        packets: &mut Vec<EncodedPacket>,
        params: &dyn Fn(usize) -> Option<StreamParams>,
    ) -> Result<(), String> {
        for p in packets.drain(..) {
            self.write(p, params)?;
        }
        Ok(())
    }

    fn write(
        &mut self,
        mut p: EncodedPacket,
        params: &dyn Fn(usize) -> Option<StreamParams>,
    ) -> Result<(), String> {
        if p.stream_index < self.streams {
            return self
                .main
                .write(&p)
                .map_err(|e| format!("cannot write {}: {e}", self.file.display()));
        }
        let i = match self.late.iter().position(|(s, ..)| *s == p.stream_index) {
            Some(i) => i,
            None => {
                let Some(sp) = params(p.stream_index) else {
                    return Ok(());
                };
                let file = late_path(&self.file, p.stream_index);
                let start_ns = self.start * (1_000_000_000 / i64::from(TIME_BASE_DEN));
                let w = StreamWriter::create_at(&file, &[sp], Container::Mkv, start_ns)
                    .map_err(|e| format!("cannot open {}: {e}", file.display()))?;
                log::info!(
                    "recording: stream {} starts late, into {} until the end",
                    p.stream_index,
                    file.display()
                );
                self.late.push((p.stream_index, w, file));
                self.late.len() - 1
            }
        };
        let (_, w, file) = &mut self.late[i];
        p.stream_index = 0;
        w.write(&p)
            .map_err(|e| format!("cannot write {}: {e}", file.display()))
    }

    fn flush(&mut self) {
        self.main.flush();
        for (_, w, _) in &mut self.late {
            w.flush();
        }
    }

    /// Write the trailers, with a chapter for each of `marks`. With late
    /// streams, a background thread tracked in `merges` merges them into
    /// the file.
    fn finish(
        mut self,
        mut result: Result<(), String>,
        marks: &[i64],
        merges: &Arc<Merges>,
    ) -> Result<(), String> {
        if let Err(e) = self.main.add_chapters(marks) {
            log::error!("recording: markers of {}: {e}", self.file.display());
        }
        let mut check = |r: Result<(), nyxov_encode::EncodeError>, file: &Path| {
            if let Err(e) = r
                && result.is_ok()
            {
                result = Err(format!("cannot finish {}: {e}", file.display()));
            }
        };
        check(self.main.finish(), &self.file);
        let mut late = Vec::with_capacity(self.late.len());
        for (_, w, file) in self.late {
            check(w.finish(), &file);
            late.push(file);
        }
        log::info!(
            "recording: {} ({} bytes)",
            self.file.display(),
            std::fs::metadata(&self.file).map_or(0, |m| m.len())
        );
        // After an error (a full disk) the merge would write it all again.
        if result.is_ok() && !late.is_empty() {
            let file = self.file;
            let m = Arc::clone(merges);
            spawn_merge(merges, move || merge_late(&file, &late, &m.stop));
        }
        result
    }
}

/// The file of late stream `index` next to the recording `file`. Not a
/// clip extension, so the library does not list it.
fn late_path(file: &Path, index: usize) -> PathBuf {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    file.with_file_name(format!("{stem}.track{index}.mka"))
}

/// Put the merged file in the place of `file`. On Windows a player or the
/// library can hold it open: try for about 30 s, or until `stop`. Not when
/// `file` is no longer the one of `was`: the user deleted, renamed or cut it.
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
fn publish(tmp: &Path, file: &Path, was: Stamp, stop: &AtomicBool) -> std::io::Result<()> {
    let rename = || match stamp(file) == was {
        true => std::fs::rename(tmp, file),
        false => Err(std::io::Error::other(
            "the recording was changed or is gone",
        )),
    };
    #[cfg(target_os = "windows")]
    for _ in 0..30 {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION
        let in_use = |e: &std::io::Error| matches!(e.raw_os_error(), Some(5 | 32));
        match nyxov_encode::retry_in_use(rename, in_use) {
            Err(e) if in_use(&e) => {}
            r => return r,
        }
    }
    rename()
}

/// Length and time of a file, `None` when it is gone.
type Stamp = Option<(u64, Option<std::time::SystemTime>)>;

fn stamp(file: &Path) -> Stamp {
    let m = std::fs::metadata(file).ok()?;
    Some((m.len(), m.modified().ok()))
}

/// Merge the late stream files into `file` (a stream copy) and remove
/// them. On a failure they stay next to it, so no sound is lost.
fn merge_late(file: &Path, late: &[PathBuf], stop: &AtomicBool) {
    let tmp = file.with_extension("mkv.part");
    let was = stamp(file);
    let mut inputs = vec![file];
    inputs.extend(late.iter().map(PathBuf::as_path));
    let r = nyxov_encode::merge(&inputs, &tmp)
        .map_err(|e| e.to_string())
        .and_then(|()| publish(&tmp, file, was, stop).map_err(|e| e.to_string()));
    match r {
        Ok(()) => {
            for f in late {
                let _ = std::fs::remove_file(f);
            }
            log::info!(
                "recording: {} late track(s) merged into {}",
                late.len(),
                file.display()
            );
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            log::error!(
                "recording: cannot merge the late tracks into {}: {e}; they stay in {late:?}",
                file.display()
            );
        }
    }
}

/// Reserve a new file in `dir` and open the writer on it.
fn open_file(
    dir: &Path,
    game: Option<&str>,
    streams: &[StreamParams],
    first: &EncodedPacket,
) -> Result<(StreamWriter, PathBuf), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let file = nyxov_core::config::reserve_clip_path(dir, ContainerKind::Mkv)
        .map_err(|e| format!("cannot create a file in {}: {e}", dir.display()))?;
    // No `nyxov_version` tag: it marks a saved clip, and "Delete old clips"
    // takes files that have it.
    let tags: Vec<(&str, &str)> = game.map(|g| ("game", g)).into_iter().collect();
    match StreamWriter::create_tagged(&file, streams, Container::Mkv, first, &tags) {
        Ok(w) => Ok((w, file)),
        Err(e) => {
            let _ = std::fs::remove_file(&file);
            Err(format!("cannot open {}: {e}", file.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyxov_encode::{
        AUDIO_CHANNELS, AUDIO_FRAME, AudioEncoder, BackendPreference, Encoder, PixelFormat, Plane,
        VideoFrame, candidates,
    };

    const MS: i64 = 1000;

    fn pkt(stream_index: usize, pts: i64, duration: i64) -> EncodedPacket {
        EncodedPacket {
            stream_index,
            data: Arc::from(vec![0u8; 1]),
            pts,
            dts: pts,
            duration,
            keyframe: stream_index == 0,
        }
    }

    fn pts(out: &[EncodedPacket], stream: usize) -> Vec<i64> {
        out.iter()
            .filter(|p| p.stream_index == stream)
            .map(|p| p.pts)
            .collect()
    }

    #[test]
    fn a_merge_does_not_bring_a_deleted_recording_back() {
        let dir = tempfile::tempdir().unwrap();
        let (tmp, file) = (dir.path().join("a.part"), dir.path().join("a.mkv"));
        std::fs::write(&tmp, "merged").unwrap();
        std::fs::write(&file, "old").unwrap();
        let (was, stop) = (stamp(&file), AtomicBool::new(false));
        std::fs::remove_file(&file).unwrap();
        assert!(publish(&tmp, &file, was, &stop).is_err() && !file.exists());
        // Replace Original wrote a shorter one.
        std::fs::write(&file, "cut by the user").unwrap();
        assert!(publish(&tmp, &file, was, &stop).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "cut by the user");
    }

    #[test]
    fn a_merged_recording_waits_for_a_player_that_has_it_open() {
        let dir = tempfile::tempdir().unwrap();
        let (tmp, file) = (dir.path().join("a.part"), dir.path().join("a.mkv"));
        std::fs::write(&tmp, "merged").unwrap();
        std::fs::write(&file, "old").unwrap();
        let mut open = std::fs::OpenOptions::new();
        open.read(true);
        // As the C runtime opens it: others may read and write, not delete.
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut open, 3);
        let player = open.open(&file).unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(2500));
            drop(player);
        });
        #[cfg(windows)]
        assert!(std::fs::rename(&tmp, &file).is_err());
        publish(&tmp, &file, stamp(&file), &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "merged");
        t.join().unwrap();
    }

    #[test]
    fn video_waits_for_the_audio_of_its_time() {
        let (mut a, mut out) = (Align::default(), Vec::new());
        a.push(pkt(1, 0, 20 * MS), &mut out);
        a.push(pkt(0, 0, 10 * MS), &mut out);
        a.push(pkt(0, 10 * MS, 10 * MS), &mut out);
        a.push(pkt(0, 20 * MS, 10 * MS), &mut out);
        assert_eq!(pts(&out, 0), [0, 10 * MS]);
        a.push(pkt(1, 20 * MS, 20 * MS), &mut out);
        assert_eq!(pts(&out, 0), [0, 10 * MS, 20 * MS]);
    }

    #[test]
    fn a_stop_ends_the_audio_with_the_video() {
        let (mut a, mut out) = (Align::default(), Vec::new());
        for i in 0..10 {
            a.push(pkt(0, i * 10 * MS, 10 * MS), &mut out);
        }
        a.push(pkt(1, 0, 20 * MS), &mut out);
        a.stop();
        assert!(!a.done());
        // A late B-frame before the end still goes in, a newer frame not.
        a.push(pkt(0, 95 * MS, 5 * MS), &mut out);
        a.push(pkt(0, 100 * MS, 10 * MS), &mut out);
        for i in 1..8 {
            a.push(pkt(1, i * 20 * MS, 20 * MS), &mut out);
        }
        assert!(a.done());
        a.finish(&mut out);
        let video = pts(&out, 0);
        assert_eq!(video.len(), 11);
        assert!(!video.contains(&(100 * MS)));
        assert_eq!(pts(&out, 1).last(), Some(&(80 * MS)));
    }

    #[test]
    fn the_end_drops_the_video_no_audio_reached() {
        let (mut a, mut out) = (Align::default(), Vec::new());
        a.push(pkt(1, 0, 25 * MS), &mut out);
        for i in 0..5 {
            a.push(pkt(0, i * 10 * MS, 10 * MS), &mut out);
        }
        a.finish(&mut out);
        assert_eq!(pts(&out, 0), [0, 10 * MS, 20 * MS]);
    }

    #[test]
    fn a_stale_or_missing_audio_stream_does_not_hold_the_video() {
        let (mut a, mut out) = (Align::default(), Vec::new());
        a.push(pkt(0, 0, 10 * MS), &mut out);
        assert_eq!(pts(&out, 0), [0]);
        a.push(pkt(2, 0, 20 * MS), &mut out);
        a.push(pkt(1, 2000 * MS, 20 * MS), &mut out);
        a.push(pkt(0, 1500 * MS, 10 * MS), &mut out);
        assert_eq!(pts(&out, 0), [0, 1500 * MS]);
    }

    /// The start of each chapter in seconds.
    fn chapters(path: &Path) -> Vec<f64> {
        let out = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-of", "json", "-show_chapters"])
            .arg(path)
            .output()
            .expect("ffprobe runs");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        let start = |c: &serde_json::Value| c["start_time"].as_str()?.parse().ok();
        let list = v["chapters"].as_array().expect("chapters");
        list.iter().map(|c| start(c).expect("a start")).collect()
    }

    /// One recorded stream as ffprobe reads it.
    struct Probed {
        title: Option<String>,
        start: f64,
        end: f64,
    }

    fn probe(path: &Path) -> Vec<Probed> {
        let run = |args: &[&str]| {
            let out = std::process::Command::new("ffprobe")
                .args(["-v", "error", "-of", "json"])
                .args(args)
                .arg(path)
                .output()
                .expect("ffprobe runs");
            assert!(out.status.success(), "{out:?}");
            serde_json::from_slice::<serde_json::Value>(&out.stdout).expect("json")
        };
        let streams = run(&["-show_entries", "stream=index:stream_tags=title"]);
        let packets = run(&[
            "-show_entries",
            "packet=stream_index,pts_time,duration_time",
        ]);
        let f = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse::<f64>().ok());
        streams["streams"]
            .as_array()
            .expect("streams")
            .iter()
            .map(|s| {
                let i = s["index"].as_u64().expect("index");
                let times: Vec<(f64, f64)> = packets["packets"]
                    .as_array()
                    .expect("packets")
                    .iter()
                    .filter(|p| p["stream_index"].as_u64() == Some(i))
                    .filter_map(|p| Some((f(&p["pts_time"])?, f(&p["duration_time"])?)))
                    .collect();
                Probed {
                    title: s["tags"]["title"].as_str().map(str::to_string),
                    start: times.iter().map(|t| t.0).fold(f64::MAX, f64::min),
                    end: times.iter().map(|t| t.0 + t.1).fold(f64::MIN, f64::max),
                }
            })
            .collect()
    }

    /// Packets as the pipeline pushes them, with the time they come in
    /// (µs): 3 s of 320x240 30 fps video, the tracks `All` and `Mic` from
    /// the start and the app track `Late` from 1.5 s. Audio comes 120 ms
    /// after its block time, as in the pipeline.
    fn live_packets() -> (Vec<(i64, EncodedPacket)>, Vec<StreamParams>) {
        let profile = nyxov_core::GpuProfile::from_toml(
            r#"
            [architecture]
            vendor = "nvidia"
            generation = "dev"
            [recommended]
            codec = "h264"
            rate_control = "cqp"
            cqp_value = 30
            b_frames = 2
            keyframe_interval_sec = 1
            max_resolution = "720p"
            fps = 30
            buffer_seconds = 10
            buffer_storage = "ram"
            "#,
        )
        .expect("profile");
        let c = candidates(&profile, u32::MAX, BackendPreference::Software).expect("candidates");
        let (w, h, fps) = (320u32, 240u32, 30u32);
        let mut venc = Encoder::open(&c, w, h, fps).expect("libx264 opens");
        let titles = ["All", "Mic", "Late"];
        let mut aenc: Vec<AudioEncoder> = titles
            .iter()
            .enumerate()
            .map(|(i, t)| AudioEncoder::open(128_000, i + 1, t).expect("libopus opens"))
            .collect();
        let mut out = Vec::new();
        let frame_us = 1_000_000 / i64::from(fps);
        for i in 0..3 * i64::from(fps) {
            let y = vec![(i * 4 % 256) as u8; (w * h) as usize];
            let uv = vec![128u8; (w * h / 2) as usize];
            let f = VideoFrame {
                width: w,
                height: h,
                format: PixelFormat::Nv12,
                pts_ns: i * frame_us * 1000,
                planes: vec![
                    Plane {
                        data: &y,
                        stride: w as usize,
                    },
                    Plane {
                        data: &uv,
                        stride: w as usize,
                    },
                ],
            };
            for p in venc.encode(&f).expect("encode") {
                out.push((i * frame_us, p));
            }
        }
        let block_us = 20 * MS;
        for b in 0..3_000 * MS / block_us {
            let t = b * block_us;
            let samples = vec![0.1f32; AUDIO_FRAME * AUDIO_CHANNELS];
            for (k, e) in aenc.iter_mut().enumerate() {
                if k == 2 && t < 1_500 * MS {
                    continue;
                }
                for p in e.encode(t * 1000, &samples).expect("audio encode") {
                    out.push((t + 120 * MS, p));
                }
            }
        }
        out.sort_by_key(|(t, _)| *t);
        let mut params = vec![venc.stream_params().clone()];
        params.extend(aenc.iter().map(|e| e.stream_params().clone()));
        (out, params)
    }

    #[test]
    fn a_crash_loses_only_what_came_after_the_last_flush() {
        let dir = tempfile::tempdir().unwrap();
        let (file, crashed) = (dir.path().join("a.mkv"), dir.path().join("b.mkv"));
        let (packets, params) = live_packets();
        let packets: Vec<_> = packets
            .into_iter()
            .filter(|p| p.1.stream_index < 3)
            .collect();
        let first = &packets.iter().find(|p| p.1.keyframe).unwrap().1;
        let mut w =
            StreamWriter::create_tagged(&file, &params[..3], Container::Mkv, first, &[]).unwrap();
        for (_, p) in &packets {
            w.write(p).unwrap();
        }
        w.flush();
        std::fs::copy(&file, &crashed).unwrap();
        for s in probe(&crashed) {
            assert!(s.end > 2.7, "{:?} ends at {} of 3 s", s.title, s.end);
        }
        w.finish().unwrap();
        for s in probe(&file) {
            assert!(s.end > 2.9, "{:?} ends at {} of 3 s", s.title, s.end);
        }
    }

    #[test]
    fn a_recording_has_late_app_tracks_and_ends_all_tracks_together() {
        let dir = tempfile::tempdir().unwrap();
        let (packets, params) = live_packets();
        // The header knows video, `All` and `Mic`; `Late` starts later.
        let header = params[..3].to_vec();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel(0);
        let (d, s) = (dir.path().to_path_buf(), Arc::clone(&stop));
        let shared = Arc::new(Shared::default());
        let sh = Arc::clone(&shared);
        let writer = std::thread::spawn(move || {
            let merges = Arc::new(Merges::default());
            let late = |i: usize| params.get(i).cloned();
            let r = write_file(&d, None, &header, &late, &rx, &s, &|| true, &sh, &merges);
            merges.wait(Duration::from_secs(30));
            assert_eq!(*lock(&merges.active), 0);
            r.map(|()| lock(&sh.path).clone().expect("a file"))
        });
        // The stop comes at 2.5 s; the audio of the last 120 ms comes after.
        let mut marks = vec![1_000 * MS, 2_000 * MS];
        for (t, p) in packets {
            if marks.first().is_some_and(|m| t > *m) {
                let ns = marks.remove(0) * 1000;
                lock(&shared.marks).as_mut().expect("an open file").push(ns);
            }
            if t > 2_500 * MS && !stop.swap(true, Ordering::Relaxed) {
                std::thread::sleep(POLL * 2);
            }
            if tx.send(p).is_err() {
                break;
            }
        }
        drop(tx);
        let file = writer.join().unwrap().expect("written");

        // The marks stay in the merged file.
        assert_eq!(chapters(&file), [1.0, 2.0]);
        assert!(lock(&shared.marks).is_none(), "no file is open");
        let streams = probe(&file);
        let titles: Vec<_> = streams.iter().map(|s| s.title.as_deref()).collect();
        assert_eq!(titles[1..], [Some("All"), Some("Mic"), Some("Late")]);
        let video = &streams[0];
        assert!(video.end > 2.4, "video ends at {}", video.end);
        for a in &streams[1..] {
            // One audio frame.
            assert!(
                (a.end - video.end).abs() <= 0.021,
                "{:?} ends at {}, video at {}",
                a.title,
                a.end,
                video.end
            );
        }
        let late = &streams[3];
        assert!(
            (late.start - 1.5).abs() < 0.05,
            "late starts at {}",
            late.start
        );
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
    }

    #[test]
    fn stop_does_not_wait_for_a_slow_merge_and_wait_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let merges = Arc::new(Merges::default());
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let m = Arc::clone(&merges);
        let live: Live = Box::new(|| None);
        let mut rec = Recording::start(
            dir.path().to_path_buf(),
            None,
            live,
            Arc::clone(&merges),
            Box::new(|_| {}),
        )
        .expect("recording starts");
        spawn_merge(&m, move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
        });
        started_rx.recv().expect("merge started");
        assert_eq!(*lock(&merges.active), 1);

        let t0 = Instant::now();
        rec.stop();
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "stop waited {:?}",
            t0.elapsed()
        );
        assert_eq!(*lock(&merges.active), 1);

        // Wait is bounded while the merge is still running.
        let t1 = Instant::now();
        merges.wait(Duration::from_millis(50));
        assert!(t1.elapsed() >= Duration::from_millis(40));
        assert_eq!(*lock(&merges.active), 1);

        // Releasing lets wait finish immediately.
        drop(release_tx);
        merges.wait(Duration::from_secs(5));
        assert_eq!(*lock(&merges.active), 0);
    }
}
