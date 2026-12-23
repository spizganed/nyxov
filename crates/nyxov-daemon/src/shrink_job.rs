//! Shrink in a child process.
//!
//! NVIDIA driver 620 has a use-after-free in libnvcuvid: freeing a young
//! NVENC session while another NVENC session is open in the same process
//! crashes. The daemon records with NVENC, so every Shrink job runs in its
//! own process: the daemon starts itself again with `--shrink-job`.
//!
//! Protocol: the parent writes one [`JobSpec`] as JSON to the child stdin.
//! The child writes one [`JobMsg`] as JSON per line to stdout. The last
//! message is `done` or `error`.

#[cfg(windows)]
use std::io::Read;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use nyxov_core::GpuProfile;
use nyxov_core::ipc::{ShrinkEdit, ShrinkFormat};
use nyxov_encode::shrink::{ShrinkOptions, ShrinkTarget};
use nyxov_encode::{BackendPreference, Container, TrackEdit, TrimSegment};
use serde::{Deserialize, Serialize};

/// The argument that starts the daemon binary as a Shrink job.
pub const JOB_ARG: &str = "--shrink-job";

/// How often the parent looks at the stop flag and the client.
const POLL: Duration = Duration::from_millis(100);
/// After SIGTERM the child gets this long to remove its temporary file.
const KILL_GRACE: Duration = Duration::from_secs(10);

/// What the child needs for one job.
#[derive(Debug, Serialize, Deserialize)]
pub struct JobSpec {
    pub input: PathBuf,
    pub output: PathBuf,
    pub target_mb: u32,
    /// Kept parts, track gains, the 2-pass choice and the output format.
    #[serde(default)]
    pub edit: ShrinkEdit,
    pub profile: GpuProfile,
    pub software: bool,
    /// PCI `(vendor, device)` of the GPU that encodes.
    #[serde(default)]
    pub gpu: Option<(u16, u16)>,
}

/// One line from the child.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobMsg {
    Progress(f32),
    Done { bytes: u64, encoder: String },
    Error(String),
}

fn send(msg: &JobMsg) {
    if let Ok(line) = serde_json::to_string(msg) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

/// The child side. On Unix, SIGTERM and SIGINT cancel the job; on Windows,
/// closing stdin cancels the job, so the shrink code removes its temporary file.
pub fn run_child() -> ExitCode {
    let mut reader = BufReader::new(std::io::stdin());
    let mut text = String::new();
    if let Err(e) = reader.read_line(&mut text) {
        send(&JobMsg::Error(format!("job spec: {e}")));
        return ExitCode::FAILURE;
    }
    let spec: JobSpec = match serde_json::from_str(&text) {
        Ok(s) => s,
        Err(e) => {
            send(&JobMsg::Error(format!("job spec: {e}")));
            return ExitCode::FAILURE;
        }
    };
    let cancel = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        if let Err(e) = signal_hook::flag::register(sig, Arc::clone(&cancel)) {
            send(&JobMsg::Error(format!("signal handler: {e}")));
            return ExitCode::FAILURE;
        }
    }
    #[cfg(windows)]
    {
        let c = Arc::clone(&cancel);
        if let Err(e) = std::thread::Builder::new()
            .name("nyxov-shrink-cancel".into())
            .spawn(move || {
                let mut buf = [0u8; 64];
                while matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
                c.store(true, Ordering::Relaxed);
            })
        {
            send(&JobMsg::Error(format!("cancel watcher: {e}")));
            return ExitCode::FAILURE;
        }
    }
    nyxov_encode::gpu::set_render_gpu(spec.gpu);
    let mut opts = ShrinkOptions::new(
        spec.profile,
        ShrinkTarget::SizeMb(f64::from(spec.target_mb)),
    );
    opts.backend = if spec.software {
        BackendPreference::Software
    } else {
        BackendPreference::Auto
    };
    opts.high_efficiency = spec.edit.high_efficiency;
    opts.container = match spec.edit.format {
        ShrinkFormat::Mp4 => Container::Mp4,
        ShrinkFormat::Mkv => Container::Mkv,
        ShrinkFormat::WebM => Container::WebM,
    };
    opts.segments = spec
        .edit
        .segments_ns
        .iter()
        .map(|&(a, b)| TrimSegment::from_ns(a, b))
        .collect();
    // The editor caps a track at 200 %.
    opts.audio = spec
        .edit
        .tracks
        .iter()
        .map(|&(stream, pct)| TrackEdit {
            stream: stream as usize,
            gain: f32::from(pct.min(200)) / 100.0,
        })
        .collect();
    opts.effects = spec.edit.effects.clone();
    let mut last = -1.0f32;
    let mut progress = |p: f32| {
        if p - last >= 0.01 || p >= 1.0 {
            last = p;
            send(&JobMsg::Progress(p));
        }
    };
    match nyxov_encode::shrink::shrink(&spec.input, &spec.output, &opts, &mut progress, &cancel) {
        Ok(r) => {
            send(&JobMsg::Done {
                bytes: r.output_bytes,
                encoder: r.encoder.to_string(),
            });
            ExitCode::SUCCESS
        }
        Err(e) => {
            send(&JobMsg::Error(e.to_string()));
            ExitCode::FAILURE
        }
    }
}

/// Remove the files `nyxov_encode::shrink::shrink` of process `pid` writes
/// before the rename: `.<name>.<pid>.<seq>.part` next to `output`.
fn remove_part_files(output: &Path, pid: u32) {
    let name = output.file_name().map_or_else(
        || "shrink".to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let prefix = format!(".{name}.{pid}.");
    let dir = output
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with(&prefix) && n.ends_with(".part") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The parent side. Run the job in a child process. On stop or `gone`
/// send SIGTERM; after [`KILL_GRACE`] send SIGKILL and remove the
/// temporary file of the child. Returns the output size and the encoder.
/// The caller removes the reserved output on error.
pub fn run_in_child(
    exe: &Path,
    spec: &JobSpec,
    stop: &AtomicBool,
    gone: &dyn Fn() -> bool,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(u64, String), String> {
    let mut cmd = Command::new(exe);
    // Keep the name of the daemon: an exe of `/proc/self/exe` gives none.
    #[cfg(unix)]
    if let Some(arg0) = std::env::args_os().next() {
        std::os::unix::process::CommandExt::arg0(&mut cmd, arg0);
    }
    let mut child = cmd
        .arg(JOB_ARG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
    let pid = child.id();
    let spec_json = serde_json::to_vec(spec).map_err(|e| format!("job spec: {e}"))?;
    let mut child_stdin = child.stdin.take();
    let wrote = child_stdin
        .as_mut()
        .map_or(Err(std::io::ErrorKind::BrokenPipe.into()), |s| {
            s.write_all(&spec_json)
                .and_then(|()| s.write_all(b"\n"))
                .and_then(|()| s.flush())
        });
    if let Err(e) = wrote {
        drop(child_stdin);
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("cannot send the job: {e}"));
    }
    // On Unix, close stdin immediately; cancellation uses SIGTERM.
    // On Windows, keep stdin open and drop it to signal cancellation.
    #[cfg(unix)]
    drop(child_stdin.take());
    let stdout = child.stdout.take().ok_or("no child stdout")?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("nyxov-shrink-io".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(msg) = serde_json::from_str::<JobMsg>(&line) {
                    let _ = tx.send(msg);
                }
            }
        })
        .map_err(|e| format!("reader thread: {e}"))?;

    let mut result = None;
    let mut asked: Option<Instant> = None;
    let mut killed = false;
    loop {
        match rx.recv_timeout(POLL) {
            Ok(JobMsg::Progress(p)) => {
                log::debug!("shrink: {:.0} %", p * 100.0);
                on_progress(p);
            }
            Ok(msg) => result = Some(msg),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // The child closed stdout: it ended.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        match asked {
            None => {
                if stop.load(Ordering::Relaxed) || gone() {
                    #[cfg(unix)]
                    // SAFETY: plain signal to our own child.
                    unsafe {
                        libc::kill(pid.cast_signed(), libc::SIGTERM);
                    }
                    #[cfg(windows)]
                    drop(child_stdin.take());
                    asked = Some(Instant::now());
                }
            }
            Some(t) if !killed && t.elapsed() > KILL_GRACE => {
                log::warn!("shrink: child {pid} ignored cancel, kill");
                let _ = child.kill();
                killed = true;
            }
            Some(_) => {}
        }
    }
    let status = child.wait();
    // A child that was killed or crashed could not clean up.
    if !matches!(result, Some(JobMsg::Done { .. })) {
        remove_part_files(&spec.output, pid);
    }
    match result {
        Some(JobMsg::Done { bytes, encoder }) => Ok((bytes, encoder)),
        Some(JobMsg::Error(e)) => Err(e),
        _ => Err(format!(
            "the shrink process ended without a result ({})",
            status.map_or_else(|e| e.to_string(), |s| s.to_string())
        )),
    }
}
