//! Full recording: the encoded packets that go into the replay buffer
//! also stream to an MKV file on disk. No second encode runs.
//!
//! A recording taps the buffer of the live pipeline (see
//! [`revry_encode::ReplayBuffer::set_tap`]) and writes from the next video
//! keyframe on. The streams of the file are those that exist when it
//! opens: video, the fixed audio tracks (`All` and `Mic`, or `Desktop`
//! and `Mic`) and the app tracks that played so far. MKV needs all streams
//! in its header, so an app that starts to play later gets no track of
//! its own in this file; its sound is in `All` (or `Desktop`) all the same.
//!
//! The file ends, and the next one starts (a new name, as for a clip),
//! when the stream changes under the recording: the pipeline stops (pause,
//! failure, allowlist app gone) or the video encoder opens again (a new
//! size). The recording stays on through a pause and goes on in a new
//! file when the buffer runs again. Bytes go to disk every few seconds, so
//! a crash leaves a playable file without an index. A stop, and a daemon
//! stop, write the trailer.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use revry_core::ContainerKind;
use revry_encode::{Container, EncodedPacket, StreamParams, StreamWriter};

use crate::pipeline::BufferHandle;

/// Packets that wait for the writer: about a minute of video and audio.
/// A writer that falls this far behind (a stalled disk) ends the file.
const TAP_QUEUE: usize = 16_384;
/// How often the writer looks at the stop flag and for a live buffer.
const POLL: Duration = Duration::from_millis(200);
/// How often the writer checks that its buffer is still the live one.
const ALIVE_CHECK: Duration = Duration::from_secs(1);
/// How often written bytes go to disk.
const FLUSH: Duration = Duration::from_secs(5);

/// The live pipeline buffer, `None` while no pipeline runs.
pub type Live = Box<dyn Fn() -> Option<BufferHandle> + Send>;

/// A running recording. Stop it with [`Recording::stop`]; a drop stops it
/// too.
pub struct Recording {
    stop: Arc<AtomicBool>,
    /// The file being written, or the last one.
    path: Arc<Mutex<Option<PathBuf>>>,
    started: Instant,
    thread: Option<JoinHandle<()>>,
}

impl Recording {
    /// Start writing the buffers that `live` gives into files in `dir`.
    pub fn start(dir: PathBuf, live: Live) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let path = Arc::new(Mutex::new(None));
        let (s, p) = (Arc::clone(&stop), Arc::clone(&path));
        let thread = std::thread::Builder::new()
            .name("revry-record".into())
            .spawn(move || run(&dir, &live, &s, &p))?;
        log::info!("recording: started");
        Ok(Self {
            stop,
            path,
            started: Instant::now(),
            thread: Some(thread),
        })
    }

    /// The file being written, or the last one. `None` before the first
    /// keyframe.
    pub fn path(&self) -> Option<PathBuf> {
        lock(&self.path).clone()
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
fn run(dir: &Path, live: &Live, stop: &AtomicBool, path: &Mutex<Option<PathBuf>>) {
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
        let r = write_file(dir, &streams, &rx, stop, &alive, path);
        handle.buffer.set_tap(None);
        if let Err(e) = r {
            log::error!("recording: {e}; recording stopped");
            return;
        }
    }
}

/// Write the tapped packets into a new file from the next video keyframe
/// on, until the tap closes, the buffer is no longer live, or the stop.
/// No keyframe in that time: no file.
fn write_file(
    dir: &Path,
    streams: &[StreamParams],
    rx: &Receiver<EncodedPacket>,
    stop: &AtomicBool,
    alive: &dyn Fn() -> bool,
    path: &Mutex<Option<PathBuf>>,
) -> Result<(), String> {
    let mut out: Option<(StreamWriter, PathBuf)> = None;
    let (mut checked, mut flushed) = (Instant::now(), Instant::now());
    let mut result = Ok(());
    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(POLL) {
            Ok(p) => {
                if out.is_none() {
                    if p.stream_index != 0 || !p.keyframe {
                        continue;
                    }
                    match open_file(dir, streams, &p) {
                        Ok((w, file)) => {
                            log::info!(
                                "recording: writing {} ({} streams)",
                                file.display(),
                                streams.len()
                            );
                            *lock(path) = Some(file.clone());
                            out = Some((w, file));
                        }
                        Err(e) => return Err(e),
                    }
                }
                if let Some((w, file)) = &mut out
                    && let Err(e) = w.write(&p)
                {
                    result = Err(format!("cannot write {}: {e}", file.display()));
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
        if let Some((w, _)) = &mut out
            && flushed.elapsed() >= FLUSH
        {
            flushed = Instant::now();
            w.flush();
        }
    }
    let Some((mut w, file)) = out else {
        return result;
    };
    if result.is_ok() {
        // The packets that came before the end.
        for p in rx.try_iter() {
            if let Err(e) = w.write(&p) {
                result = Err(format!("cannot write {}: {e}", file.display()));
                break;
            }
        }
    }
    match w.finish() {
        Ok(()) => log::info!(
            "recording: {} ({} bytes)",
            file.display(),
            std::fs::metadata(&file).map_or(0, |m| m.len())
        ),
        Err(e) if result.is_ok() => {
            result = Err(format!("cannot finish {}: {e}", file.display()));
        }
        Err(_) => {}
    }
    result
}

/// Reserve a new file in `dir` and open the writer on it.
fn open_file(
    dir: &Path,
    streams: &[StreamParams],
    first: &EncodedPacket,
) -> Result<(StreamWriter, PathBuf), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let file = revry_core::config::reserve_clip_path(dir, ContainerKind::Mkv)
        .map_err(|e| format!("cannot create a file in {}: {e}", dir.display()))?;
    match StreamWriter::create(&file, streams, Container::Mkv, first) {
        Ok(w) => Ok((w, file)),
        Err(e) => {
            let _ = std::fs::remove_file(&file);
            Err(format!("cannot open {}: {e}", file.display()))
        }
    }
}
