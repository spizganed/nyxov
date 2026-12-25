//! Nyxov daemon: the pipeline owner, the IPC server, the capture-mode
//! controller, hotkeys, the tray and the save cue.

pub mod allowlist;
pub mod backoff;
#[cfg(target_os = "linux")]
pub mod cleanup;
pub mod convert;
pub mod cue;
pub mod focus;
pub mod hotkey;
mod mic;
pub mod monitor;
pub mod overlay;
pub mod pipeline;
pub mod record;
mod session;
pub mod shrink_job;
pub mod tray;

#[cfg(unix)]
use std::ffi::OsString;
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock, Weak};
#[cfg(target_os = "linux")]
use std::time::SystemTime;
use std::time::{Duration, Instant};

use nyxov_audio::{AudioScope, RoutingRules};
use nyxov_core::gpu::EncoderCaps;
use nyxov_core::i18n::{t, tf};
use nyxov_core::ipc::{
    self, DaemonInfo, DirectCapture, HotkeyInfo, IpcListener, IpcStream, RecordAction, Request,
    Response, ShrinkEdit, StatusInfo,
};
use nyxov_core::{
    AudioPreset, BufferStorage, CaptureMode, Config, ContainerKind, CueSound, EncodeOverrides,
    GpuProfile, LiveSettings, ProfileSet,
};
use nyxov_encode::{BackendPreference, Container, DEFAULT_AUDIO_BITRATE, Snapshot, StreamParams};

use backoff::Backoff;
use cue::KeyCue;
use overlay::Note;
use pipeline::{BufferHandle, Cancel, Pipeline, PipelineSpec, Source, StartError, SyntheticVideo};

/// "Delete old clips" keeps a clip this long after its save.
#[cfg(target_os = "linux")]
const RECENT: Duration = Duration::from_secs(24 * 3600);
/// How often the allowlist watcher reads `/proc`.
pub const ALLOWLIST_POLL: Duration = Duration::from_secs(2);
/// How often a blocked pipeline start looks at the stop flag and the state.
const START_POLL: Duration = Duration::from_millis(100);
/// After this time without an answer to the dialog of the screen share, the
/// user hears about it.
#[cfg(target_os = "linux")]
const SHARE_DIALOG_WAIT: Duration = Duration::from_secs(10);
/// How long the controller sleeps between two reconciles, unless woken.
const CONTROL_PERIOD: Duration = Duration::from_millis(500);
/// A client must send its next request within this time, else the
/// daemon closes the connection.
const CLIENT_IDLE: Duration = Duration::from_secs(30);
/// The longest time that one answer may wait for a client that does not
/// read.
const CLIENT_WRITE: Duration = Duration::from_secs(10);
/// Fallback path for the running binary when no file exists on disk.
#[cfg(unix)]
pub const SELF_EXE: &str = "/proc/self/exe";

/// Return the on-disk binary path for `exe` (stripping Linux's `" (deleted)"`
/// suffix when that file exists), or [`SELF_EXE`] when no file is on disk.
///
/// Inside an AppImage, `current_exe` points to the mounted `nyxov-daemon`
/// binary; the `.AppImage` entry point runs the `nyxov` CLI (see
/// `packaging/linux/Packager.toml`), so `APPIMAGE` is not exec'd directly.
#[cfg(unix)]
pub fn resolve_exe(exe: Option<&Path>) -> PathBuf {
    if let Some(path) = exe {
        let bytes = path.as_os_str().as_bytes();
        let candidate = match bytes.strip_suffix(b" (deleted)") {
            Some(stripped) => PathBuf::from(OsString::from_vec(stripped.to_vec())),
            None => path.to_path_buf(),
        };
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(SELF_EXE)
}

/// Starts this program again in place of this process, also with threads that
/// hang. It returns only when that fails.
#[cfg(unix)]
pub fn exec_again() -> std::io::Error {
    // Same PID, so a service manager keeps supervising the daemon. Prefer the
    // on-disk binary so a self-update runs the new version.
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args_os();
    let mut cmd = std::process::Command::new(self_exe());
    if let Some(arg0) = args.next() {
        cmd.arg0(arg0);
    }
    cmd.args(args).exec()
}

/// After a hang. The end of the process also ends its hanging threads.
fn start_again() -> ! {
    #[cfg(unix)]
    log::error!("restart: cannot start again: {}", exec_again());
    // It waits until this process is gone.
    #[cfg(windows)]
    if let Err(e) = std::process::Command::new(self_exe())
        .arg("--after-crash")
        .spawn()
    {
        log::error!("restart: cannot start again: {e}");
    }
    std::process::abort()
}

/// The daemon binary on disk, or [`SELF_EXE`] when missing.
pub fn self_exe() -> PathBuf {
    #[cfg(unix)]
    {
        resolve_exe(std::env::current_exe().ok().as_deref())
    }
    #[cfg(not(unix))]
    {
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("nyxov-daemon.exe"))
    }
}
/// Shutdown waits this long for Shrink jobs to clean up.
const JOB_WAIT: Duration = Duration::from_secs(30);
// The next version waits for both waits of `shutdown` and the thread joins.
const _: () = assert!(ipc::STOP_WAIT.as_secs() >= 2 * JOB_WAIT.as_secs() + 10);
/// A new pipeline must hold this many seconds (at most) before the start
/// counts as good. A shorter run that fails keeps the backoff growing.
const PROVEN_MAX_SECONDS: u32 = 10;
/// Less free space than this in the clip folder after a save gives a warning.
const LOW_DISK: u64 = 2_000_000_000;
/// A halt is told to the user after this time. At logout the screen share
/// can end before the daemon gets its SIGTERM; that stays silent.
const HALT_GRACE: Duration = Duration::from_secs(5);
/// A lock this soon after the end of the share is its cause.
const LOCK_GRACE: Duration = Duration::from_secs(2);

/// Daemon start options.
#[derive(Debug, Clone)]
pub struct Options {
    pub config: Config,
    /// Use the synthetic source and libx264 (development).
    pub synthetic: Option<SyntheticVideo>,
    /// Override of `config.buffer_seconds` and the profile value.
    pub buffer_seconds: Option<u32>,
    /// Start the tray and the hotkey backends.
    pub desktop: bool,
    /// The binary that runs Shrink jobs (see [`shrink_job`]). `None` is the
    /// running executable. A test binary sets the daemon binary here.
    pub job_exe: Option<PathBuf>,
}

/// The development profile: H.264, 1 s GOP, no B-frames.
pub fn dev_profile(fps: u32) -> GpuProfile {
    GpuProfile::from_toml(&format!(
        r#"
        [architecture]
        vendor = "nvidia"
        generation = "dev"
        [recommended]
        codec = "h264"
        rate_control = "cqp"
        cqp_value = 28
        b_frames = 0
        keyframe_interval_sec = 1
        max_resolution = "1080p"
        fps = {fps}
        buffer_seconds = 30
        buffer_storage = "ram"
        "#
    ))
    .expect("dev profile parses")
}

/// The profile without a known GPU (a VM, an unknown or very old GPU, no
/// GPU): libx264 at 1080p30, so the replay buffer still runs. The status
/// warns that it encodes on the CPU.
fn cpu_profile() -> GpuProfile {
    GpuProfile::from_toml(
        r#"
        [architecture]
        vendor = "intel"
        generation = "cpu"
        [recommended]
        codec = "h264"
        rate_control = "cqp"
        cqp_value = 24
        b_frames = 0
        keyframe_interval_sec = 2
        max_resolution = "1080p"
        fps = 30
        buffer_seconds = 60
        buffer_storage = "ram"
        "#,
    )
    .expect("cpu profile parses")
}

/// The profile the recorder uses: the `[encode]` overrides first, then the
/// limits of the probe, so a user value never exceeds them. `caps` is
/// `None` when there is no probe.
fn finalize_profile(
    mut p: GpuProfile,
    overrides: &EncodeOverrides,
    caps: Option<&EncoderCaps>,
) -> GpuProfile {
    overrides.apply(&mut p.recommended);
    if let Some(caps) = caps {
        caps.limit(&mut p.recommended);
    }
    p
}

/// Build the pipeline spec from the options, and the `Info` answer without
/// the hotkey. The spec error says why no pipeline can run (for example no
/// supported GPU).
pub fn pipeline_spec(opts: &Options) -> (Result<PipelineSpec, String>, DaemonInfo) {
    let none = EncodeOverrides::default();
    let (profile, info, preference, source) = match opts.synthetic {
        Some(v) => {
            let info = DaemonInfo {
                gpu: None,
                vendor: None,
                recommended: Some(dev_profile(v.fps)),
                active: Some(finalize_profile(
                    dev_profile(v.fps),
                    &opts.config.encode,
                    None,
                )),
                profile_error: None,
                hotkey: HotkeyInfo::default(),
            };
            (
                Ok(info.active.clone().expect("set above")),
                info,
                BackendPreference::Software,
                Source::Synthetic(v),
            )
        }
        None => {
            let set = ProfileSet::builtin();
            let gpus = nyxov_core::gpu::probe_system();
            let choice = nyxov_core::gpu::GpuChoice::parse(opts.config.gpu.as_deref());
            // The probe opens real encoders: run it once here, before the
            // recording encoder opens. Both profiles below use this result.
            // A GPU where no encoder opens hands over to the next one; VA-API
            // import, upload and encode then open the GPU that encodes.
            let first = nyxov_core::gpu::choose_gpu(&gpus, choice);
            nyxov_core::logger::startup_mark("gpus");
            let (gpu, caps) = if opts.config.encode.software {
                nyxov_encode::select_gpu(&gpus, first, true)
            } else {
                nyxov_encode::select_gpu_patiently(&gpus, first)
            };
            nyxov_core::logger::startup_mark("encoder probe");
            let gpu = gpu.as_ref();
            let list: Vec<String> = gpus
                .iter()
                .map(|g| match g.vram_bytes {
                    Some(b) => format!("{} ({} MiB)", g.pci_id(), b >> 20),
                    None => g.pci_id(),
                })
                .collect();
            log::info!(
                "GPUs: [{}], selected {}",
                list.join(", "),
                gpu.map_or_else(|| "none".into(), |g| g.pci_id())
            );
            let chosen = gpu.map(std::slice::from_ref).unwrap_or_default();
            let forced = opts.config.profile.as_deref();
            // No profile for the GPU (a VM, an unknown vendor, no GPU) and
            // none forced: record on the CPU instead of not at all.
            let cpu_only = forced.is_none()
                && nyxov_core::gpu::resolve_profile(&set, chosen, None, caps.as_ref()).is_none();
            if cpu_only {
                log::warn!("no GPU profile for {list:?}: recording with libx264 on the CPU");
            }
            let resolve = |forced: Option<&str>| match cpu_only {
                true => Some(cpu_profile()),
                false => {
                    nyxov_core::gpu::resolve_profile(&set, chosen, forced, caps.as_ref()).cloned()
                }
            };
            let active = resolve(forced)
                .map(|p| finalize_profile(p, &opts.config.encode, caps.as_ref()))
                .ok_or_else(|| {
                    format!(
                        "no profile {:?} (see `profile` in {})",
                        forced.unwrap_or_default(),
                        nyxov_core::config::config_path().display()
                    )
                });
            if let Ok(p) = &active {
                log::info!("profile: {}", p.architecture.generation);
            }
            // Every encoder open (recording and Shrink) takes the profile
            // from the spec.
            let info = DaemonInfo {
                gpu: gpu.map(|g| g.pci_id()),
                vendor: gpu.and_then(|g| g.vendor()),
                recommended: resolve(None).map(|p| finalize_profile(p, &none, caps.as_ref())),
                active: active.as_ref().ok().cloned(),
                profile_error: active.as_ref().err().cloned(),
                hotkey: HotkeyInfo::default(),
            };
            // `[encode] software = true`, or no GPU encoder opened: libx264.
            let preference =
                if opts.config.encode.software || cpu_only || (gpu.is_some() && caps.is_none()) {
                    BackendPreference::Software
                } else {
                    BackendPreference::Auto
                };
            (active, info, preference, Source::Capture)
        }
    };
    let spec = profile.map(|profile| {
        let buffer_seconds = opts
            .buffer_seconds
            .or(opts.config.buffer_seconds)
            .unwrap_or(profile.recommended.buffer_seconds)
            .max(1);
        let (split, mic, scope, single_track) = match opts.config.audio_preset {
            AudioPreset::Separate => (
                opts.config.audio_split,
                opts.config.record_mic,
                AudioScope::All,
                false,
            ),
            AudioPreset::GameDiscordMic => (
                opts.config.audio_split,
                opts.config.record_mic,
                AudioScope::GameAndVoice,
                false,
            ),
            AudioPreset::GameMic => (
                opts.config.audio_split,
                opts.config.record_mic,
                AudioScope::GameOnly,
                false,
            ),
            AudioPreset::GameOnly => (opts.config.audio_split, false, AudioScope::GameOnly, false),
            AudioPreset::SingleTrack => (false, opts.config.record_mic, AudioScope::All, true),
        };
        let routing = RoutingRules {
            split,
            mic,
            exclude: opts.config.audio_exclude.clone(),
            scope,
            single_track,
        };
        let buffer_storage = opts.config.buffer_storage.unwrap_or_else(|| {
            if profile
                .recommended
                .buffer_storage
                .eq_ignore_ascii_case("disk")
            {
                BufferStorage::Disk
            } else {
                BufferStorage::Ram
            }
        });
        PipelineSpec {
            profile,
            preference,
            buffer_seconds,
            buffer_storage,
            routing,
            mic_noise_suppression: opts.config.mic_noise_suppression,
            audio_bitrate: DEFAULT_AUDIO_BITRATE,
            source,
            monitor: match &opts.config.capture {
                CaptureMode::Desktop { monitor } => monitor::parse_select(monitor),
                _ => monitor::MonitorSelect::Active,
            },
            direct: opts
                .config
                .direct_capture
                .then(|| match &opts.config.capture {
                    CaptureMode::Desktop { monitor } => monitor.clone(),
                    _ => String::new(),
                }),
        }
    });
    (spec, info)
}

#[derive(Default)]
struct Inner {
    /// The user paused the buffer.
    paused: bool,
    /// The host is suspending (`PrepareForSleep(true)`). Separate from
    /// `paused` so waking up never unpauses a user-paused or halted buffer.
    sleeping: bool,
    /// The sources that report the session locked or idle (bits, see
    /// [`session`]). Separate from `paused` for the same reason.
    away: u8,
    /// The capture mode wants the pipeline (allowlist: an app runs).
    wanted: bool,
    pipeline: Option<Pipeline>,
    /// The buffer of the last stopped pipeline. A clip uses it while the
    /// live buffer is empty (paused, restart) and it is not too old. It is
    /// set before the old pipeline stops and cleared when the new buffer
    /// is proven (see [`Inner::settle`]).
    retained: Option<Retained>,
    /// Drops of stopped pipelines.
    old_drops: u64,
    /// Delay between failed starts. Resets when a new pipeline is proven.
    backoff: Backoff,
    /// The user cancelled the portal dialog or stopped the screen share.
    /// No start until the user resumes, so the dialog does not come back
    /// by itself.
    halted: bool,
    /// When to tell the user about the halt. `None`: told, or not halted.
    halt_notice: Option<Instant>,
    /// The end of the screen share that halted the buffer.
    share_ended: Option<Instant>,
    /// The lock of the session ended the share (GNOME does it): the unlock
    /// takes the halt back.
    halted_by_lock: bool,
    mic: mic::MicWatch,
    /// The user knows that no sound is recorded.
    deaf_told: bool,
    /// A pipeline was proven since the start of the daemon.
    recorded: bool,
    /// The user was told that the config gives no pipeline.
    spec_told: bool,
}

/// A kept buffer and the time it was kept.
struct Retained {
    handle: BufferHandle,
    at: Instant,
}

impl Inner {
    /// True when the state wants a running pipeline. A locked or idle session
    /// pauses with `pause_when_locked`, but not while a recording runs.
    fn wants_pipeline(&self, pause_when_locked: bool, recording: bool) -> bool {
        !self.paused
            && !self.sleeping
            && (self.wanted || recording)
            && !self.halted
            && !(pause_when_locked && !recording && self.away != 0)
    }

    /// No start until the user resumes. The user hears of it after
    /// [`HALT_GRACE`].
    fn halt(&mut self, now: Instant) {
        self.halted = true;
        self.halt_notice = Some(now + HALT_GRACE);
    }

    /// After a halt or a lock: true when the lock ended the share.
    fn check_lock_halt(&mut self, now: Instant) -> bool {
        let soon = |at: Instant| now.saturating_duration_since(at) <= LOCK_GRACE;
        if !self.halted || self.away == 0 || !self.share_ended.is_some_and(soon) {
            return false;
        }
        self.halted_by_lock = true;
        self.halt_notice = None;
        true
    }

    /// Keep `h` for clips if it has content. A fresh kept buffer that is
    /// longer than `h` stays: a short failed run must not replace it.
    fn retain(&mut self, h: &BufferHandle, now: Instant, max_age: Duration) {
        if !h.has_output() {
            return;
        }
        let keep_old = self
            .fresh_retained(now, max_age)
            .is_some_and(|old| old.seconds() > h.seconds());
        if !keep_old {
            self.retained = Some(Retained {
                handle: h.clone(),
                at: now,
            });
        }
    }

    /// The kept buffer, if its newest packet is not older than `max_age`.
    /// The newest packet is from the time it was kept.
    fn fresh_retained(&self, now: Instant, max_age: Duration) -> Option<&BufferHandle> {
        self.retained
            .as_ref()
            .filter(|r| now.saturating_duration_since(r.at) <= max_age)
            .map(|r| &r.handle)
    }

    /// Take the kept buffer out when it is too old for a clip.
    fn take_stale(&mut self, now: Instant, max_age: Duration) -> Option<Retained> {
        let fresh = self.fresh_retained(now, max_age).is_some();
        self.retained.take_if(|_| !fresh)
    }

    /// Update the retained timestamp once the pipeline finishes stopping so
    /// thread-join latency does not count against `max_age`.
    fn refresh_retained(&mut self, h: &BufferHandle, now: Instant) {
        if let Some(r) = &mut self.retained
            && Arc::ptr_eq(&r.handle.buffer, &h.buffer)
        {
            r.at = now;
        }
    }

    /// Call at each reconcile. When the live buffer holds `proven_seconds`
    /// or more, the start is good: reset the backoff and drop the kept
    /// buffer. A pipeline with fewer seconds changes nothing.
    fn settle(&mut self, proven_seconds: u32) {
        let live = self.pipeline.as_ref().map(|p| p.handle().seconds());
        self.settle_live(live, proven_seconds);
    }

    fn settle_live(&mut self, live_seconds: Option<u32>, proven_seconds: u32) {
        if live_seconds.is_some_and(|s| s >= proven_seconds) {
            self.backoff.reset();
            self.recorded = true;
            self.retained = None;
        }
    }
}

/// The snapshot of the live buffer, or of the retained one when the live
/// buffer is empty.
fn first_snapshot(
    live: Option<&BufferHandle>,
    retained: Option<&BufferHandle>,
    last: Option<u32>,
) -> Option<(Snapshot, Vec<StreamParams>)> {
    live.and_then(|h| h.snapshot(last))
        .or_else(|| retained.and_then(|h| h.snapshot(last)))
}

/// A clip save in flight: its length (see [`Daemon::clip_last`]) and its
/// result once it is done.
type Save = (Option<u32>, Arc<OnceLock<Result<PathBuf, String>>>);

/// The daemon. Share it as `Arc<Daemon>`.
pub struct Daemon {
    /// This daemon, for the threads it starts.
    me: Weak<Daemon>,
    config: Config,
    /// The settings that `Request::SetLive` changes.
    live: Mutex<LiveSettings>,
    spec: Result<PipelineSpec, String>,
    /// The `Info` answer. The hotkey part is in `hotkey`.
    info: DaemonInfo,
    /// Written by the hotkey backends when they bind.
    hotkey: Arc<Mutex<HotkeyInfo>>,
    /// Handle to open the desktop shortcut picker (Wayland portal).
    hotkey_configure: hotkey::ConfigureHandle,
    /// `Restart` was requested: `main` starts the process again.
    restart: AtomicBool,
    inner: Mutex<Inner>,
    /// Serializes pipeline starts and stops. A start can take long (the
    /// portal dialog), so `inner` is not held for it.
    control: Mutex<()>,
    /// The user knows that the dialog of the screen share waits.
    share_told: AtomicBool,
    stop: Arc<AtomicBool>,
    /// Set to wake the controller before its next period.
    wake: Mutex<bool>,
    woken: Condvar,
    job_exe: Option<PathBuf>,
    /// Number of running Shrink jobs and clip saves. Shutdown waits for 0.
    jobs: Mutex<usize>,
    jobs_done: Condvar,
    /// The clip saves in flight, one for each length.
    saving: Mutex<Vec<Save>>,
    /// The full recording, if one runs.
    recording: Mutex<Option<record::Recording>>,
    /// Held while a recording starts or stops. Two at once would share the
    /// tap of the buffer: the end of the old one would close the tap of the
    /// new one, and a shutdown would not wait for the end of the file.
    record_control: Mutex<()>,
    /// Tracks background late-track merges so shutdown can wait for them.
    record_merges: Arc<record::Merges>,
    /// The focused app once per second, for the game of a clip.
    focus: Mutex<focus::FocusRing>,
    /// Starts the [`session`] watchers when `pause_when_locked` is first on.
    session_watch: Once,
    /// The free space was under [`LOW_DISK`] after the last save.
    low_disk: AtomicBool,
    /// Held by the run of [`Self::clean_up`], one at a time.
    #[cfg(target_os = "linux")]
    cleanup_seen: Mutex<cleanup::Seen>,
    /// The clips of the last [`RECENT`] that this process saved.
    #[cfg(target_os = "linux")]
    recent_clips: Mutex<Vec<(PathBuf, Instant)>>,
    /// The warnings that [`Daemon::warn`] would show.
    #[cfg(test)]
    warned: Mutex<Vec<(&'static str, String)>>,
    /// The warnings with the error sound.
    #[cfg(test)]
    chimes: std::sync::atomic::AtomicUsize,
    /// The sounds that [`Daemon::key_cue`] would play.
    #[cfg(test)]
    key_cues: Mutex<Vec<KeyCue>>,
}

/// Encoded bytes per app audio track in `snap`: the cheapest measure of
/// how much an app played (silence encodes small). The `All`, `Mic` and
/// `Desktop` tracks are no app.
fn audio_share(snap: &Snapshot, streams: &[StreamParams]) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = Vec::new();
    for p in snap.packets.iter().filter(|p| p.stream_index > 0) {
        let Some(title) = streams.get(p.stream_index).and_then(|s| s.title.as_deref()) else {
            continue;
        };
        if ["All", "Mic", "Desktop"].contains(&title) {
            continue;
        }
        let n = p.size() as u64;
        match out.iter_mut().find(|(t, _)| t == title) {
            Some((_, b)) => *b += n,
            None => out.push((title.to_string(), n)),
        }
    }
    out
}

/// A running Shrink job or clip save. The drop ends it and wakes shutdown.
struct JobGuard<'a>(&'a Daemon);

impl Drop for JobGuard<'_> {
    fn drop(&mut self) {
        *lock(&self.0.jobs) -= 1;
        self.0.jobs_done.notify_all();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Daemon {
    pub fn new(opts: &Options, stop: Arc<AtomicBool>) -> Arc<Self> {
        let (spec, info) = pipeline_spec(opts);
        if let Err(e) = &spec {
            log::error!("pipeline: {e}");
        }
        let inner = Inner {
            paused: matches!(opts.config.capture, CaptureMode::Manual),
            wanted: !matches!(opts.config.capture, CaptureMode::Allowlist { .. }),
            ..Inner::default()
        };
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            live: Mutex::new(opts.config.live()),
            config: opts.config.clone(),
            spec,
            info,
            hotkey: Arc::new(Mutex::new(HotkeyInfo::default())),
            hotkey_configure: hotkey::ConfigureHandle::default(),
            restart: AtomicBool::new(false),
            inner: Mutex::new(inner),
            control: Mutex::new(()),
            share_told: AtomicBool::new(false),
            stop,
            wake: Mutex::new(false),
            woken: Condvar::new(),
            job_exe: opts.job_exe.clone(),
            jobs: Mutex::new(0),
            jobs_done: Condvar::new(),
            saving: Mutex::default(),
            recording: Mutex::new(None),
            record_control: Mutex::new(()),
            record_merges: Arc::new(record::Merges::default()),
            // The longest buffer there is: about 3.6k samples, under 100 kB.
            focus: Mutex::new(focus::FocusRing::new(Duration::from_secs(u64::from(
                *nyxov_core::config::BUFFER_SECONDS.end(),
            )))),
            session_watch: Once::new(),
            low_disk: AtomicBool::new(false),
            #[cfg(target_os = "linux")]
            cleanup_seen: Mutex::default(),
            #[cfg(target_os = "linux")]
            recent_clips: Mutex::default(),
            #[cfg(test)]
            warned: Mutex::default(),
            #[cfg(test)]
            chimes: Default::default(),
            #[cfg(test)]
            key_cues: Mutex::default(),
        })
    }

    pub fn stop_flag(&self) -> &Arc<AtomicBool> {
        &self.stop
    }

    /// Ask the daemon to exit.
    pub fn request_stop(&self) {
        #[cfg(target_os = "windows")]
        nyxov_core::crash::no_restart();
        self.stop.store(true, Ordering::Relaxed);
        self.wake_controller();
    }

    /// Make the controller reconcile now.
    fn wake_controller(&self) {
        *lock(&self.wake) = true;
        self.woken.notify_all();
    }

    /// Sleep until [`CONTROL_PERIOD`] passed or the controller is woken.
    fn wait_for_wake(&self) {
        let g = lock(&self.wake);
        let (mut g, _) = self
            .woken
            .wait_timeout_while(g, CONTROL_PERIOD, |woken| !*woken)
            .unwrap_or_else(|e| e.into_inner());
        *g = false;
    }

    /// True after a `Restart` request. The caller starts the process again
    /// when `run` returns.
    pub fn restart_requested(&self) -> bool {
        self.restart.load(Ordering::Relaxed)
    }

    fn info(&self) -> DaemonInfo {
        DaemonInfo {
            hotkey: lock(&self.hotkey).clone(),
            ..self.info.clone()
        }
    }

    pub fn save_dir(&self) -> PathBuf {
        lock(&self.live).save_dir.clone()
    }

    /// The folder for a new clip or recording: `save_dir`, or with
    /// `organize_by_game` its subfolder for `game` (`Desktop` if none).
    fn target_dir(&self, game: Option<&str>) -> PathBuf {
        let (save_dir, organize) = {
            let live = lock(&self.live);
            (live.save_dir.clone(), live.organize_by_game)
        };
        if organize {
            save_dir.join(focus::folder_name(game.unwrap_or_default()))
        } else {
            save_dir
        }
    }

    /// The app that owned the last `span` of the live `buffer`: the
    /// winner of the focus samples and the audio of `clip` (see
    /// [`focus::clip_winner`]); else the focused app now, the running
    /// allowlist app, the loudest app track.
    fn game(
        &self,
        buffer: Option<&BufferHandle>,
        span: Duration,
        clip: Option<(&Snapshot, &[StreamParams])>,
    ) -> Option<String> {
        let end = Instant::now();
        let focus = match (buffer, end.checked_sub(span)) {
            (Some(_), Some(from)) => lock(&self.focus).counts(from, end),
            _ => Vec::new(),
        };
        let audio = clip.map(|(s, st)| audio_share(s, st)).unwrap_or_default();
        let game = focus::clip_winner(&focus, &audio)
            .or_else(|| focus::Sampler::default().game())
            .or_else(|| match &self.config.capture {
                CaptureMode::Allowlist { apps } => {
                    let names = allowlist::system_process_names();
                    focus::running_allowlist_app(apps, names.iter().map(String::as_str))
                        .as_deref()
                        .and_then(focus::game_name)
                }
                _ => None,
            })
            .or_else(|| buffer.and_then(BufferHandle::loudest_app));
        log::info!("game: {}", game.as_deref().unwrap_or("none"));
        game
    }

    /// True when the state wants a running pipeline.
    fn should_run(&self) -> bool {
        let recording = self.recording();
        let when_locked = lock(&self.live).pause_when_locked;
        lock(&self.inner).wants_pipeline(when_locked, recording)
            && !self.stop.load(Ordering::Relaxed)
    }

    /// True when a locked or idle session pauses the buffer: the setting is
    /// on, and no recording needs the capture.
    fn pause_away(&self) -> bool {
        lock(&self.live).pause_when_locked && !self.recording()
    }

    /// The age limit of a kept buffer: the buffer length.
    fn max_age(&self) -> Duration {
        self.spec.as_ref().map_or(Duration::ZERO, |s| {
            Duration::from_secs(u64::from(s.buffer_seconds))
        })
    }

    /// Start a pipeline (see [`run_start`]). `None`: the state stopped
    /// wanting it before the start ended.
    fn start_pipeline(&self, spec: &PipelineSpec) -> Option<Result<Pipeline, StartError>> {
        let spec = spec.clone();
        run_start(
            move |cancel| Pipeline::start(&spec, cancel),
            || {
                self.check_share_dialog();
                self.should_run()
            },
        )
    }

    /// Tell the user once when the desktop waits for a screen to share: its
    /// dialog can be behind a game, and nothing is recorded meanwhile.
    fn check_share_dialog(&self) {
        if !share_dialog_waits() {
            if self.share_told.swap(false, Ordering::Relaxed) {
                cue::close_warning(t("Nothing is being recorded"));
            }
        } else if !self.share_told.swap(true, Ordering::Relaxed) {
            let recorded = lock(&self.inner).recorded;
            self.warn(recorded, || {
                (t("Nothing is being recorded"), share_dialog_text().into())
            });
        }
    }

    /// Start or stop the pipeline to match the state.
    pub fn reconcile(&self) {
        let _control = lock(&self.control);
        self.check_share_dialog();
        // A long pause must not hold a buffer that no clip can use. The drop
        // frees gigabytes or deletes files, so not under the lock.
        let stale = lock(&self.inner).take_stale(Instant::now(), self.max_age());
        drop(stale);
        let mut g = lock(&self.inner);
        // The start counts as good only after some seconds of content.
        let proven = self.spec.as_ref().map_or(PROVEN_MAX_SECONDS, |s| {
            s.buffer_seconds.min(PROVEN_MAX_SECONDS)
        });
        g.settle(proven);
        let mic = g.pipeline.as_ref().map(Pipeline::mic_status);
        if let Some(status) = g.mic.check(mic.unwrap_or_default(), Instant::now()) {
            self.warn(true, move || (mic::title(), mic::warning(status).into()));
        } else if g.mic.recovered() {
            cue::close_warning(mic::title());
        }
        let deaf = g.pipeline.as_ref().is_some_and(Pipeline::audio_failing);
        if deaf && !std::mem::replace(&mut g.deaf_told, deaf) {
            self.warn(true, || {
                let body = t(
                    "The sound system is not responding, so clips have no sound. Nyxov keeps trying. Run nyxov doctor to find the cause.",
                );
                (t("Sound not recorded"), body.into())
            });
        } else if g.deaf_told && !deaf {
            cue::close_warning(t("Sound not recorded"));
        }
        g.deaf_told = deaf;
        let quiet = g.paused || g.sleeping || self.stop.load(Ordering::Relaxed);
        if !quiet && g.halt_notice.is_some_and(|at| Instant::now() >= at) {
            g.halt_notice = None;
            self.warn(false, || {
                let body = t("The screen share was cancelled. Start recording to pick a screen.");
                (t("Capture stopped"), body.into())
            });
        }
        // A thread that is stuck in the GPU driver cannot be stopped, and it is
        // not safe next to a new pipeline. The replay is older than the hang.
        if g.pipeline.as_ref().is_some_and(Pipeline::hangs) {
            log::error!("video: the thread hangs (GPU driver?); the recorder starts again");
            start_again();
        }
        if g.pipeline.as_ref().is_some_and(Pipeline::failed) {
            let p = g.pipeline.take().expect("pipeline");
            g.old_drops += p.drops();
            // Set before the stop (it joins threads), so clips keep working.
            g.retain(p.handle(), Instant::now(), self.max_age());
            if p.share_ended() {
                log::warn!(
                    "buffer: the screen share was stopped; resume the buffer to share again"
                );
                let now = Instant::now();
                g.halt(now);
                g.share_ended = Some(now);
                // Tells if a lock ended it, and when the user is back.
                #[cfg(target_os = "linux")]
                self.start_session_watch();
                g.check_lock_halt(now);
            } else {
                let delay = g.backoff.fail(Instant::now());
                log::warn!("buffer: pipeline failed; next try in {} s", delay.as_secs());
                self.warn_failing(&g, None);
            }
            drop(g);
            let stopped = p.stop();
            g = lock(&self.inner);
            g.refresh_retained(&stopped, Instant::now());
        }
        // Read now, without `inner`: a recording can start during the stop.
        drop(g);
        let recording = self.recording();
        let when_locked = lock(&self.live).pause_when_locked;
        let mut g = lock(&self.inner);
        let should_run =
            g.wants_pipeline(when_locked, recording) && !self.stop.load(Ordering::Relaxed);
        match (&g.pipeline, should_run) {
            (None, true) => {
                let spec = match &self.spec {
                    Ok(s) => s,
                    Err(e) => {
                        if !std::mem::replace(&mut g.spec_told, true) {
                            let e = e.clone();
                            self.warn(false, move || {
                                let body =
                                    tf("Nothing is being recorded until this is fixed: {0}", &[&e]);
                                (t("Capture stopped"), body)
                            });
                        }
                        return;
                    }
                };
                if !g.backoff.ready(Instant::now()) {
                    return;
                }
                drop(g);
                let Some(started) = self.start_pipeline(spec) else {
                    return;
                };
                let mut g = lock(&self.inner);
                match started {
                    Ok(p) => {
                        log::info!("buffer: started ({} s)", spec.buffer_seconds);
                        nyxov_core::logger::startup_mark("buffer started");
                        g.pipeline = Some(p);
                    }
                    Err(StartError::Cancelled(e)) => {
                        log::warn!("buffer: {e}; resume the buffer to ask again");
                        g.halt(Instant::now());
                    }
                    Err(StartError::Failed(e)) => {
                        let delay = g.backoff.fail(Instant::now());
                        log::error!(
                            "buffer: cannot start: {e}; next try in {} s",
                            delay.as_secs()
                        );
                        self.warn_failing(&g, Some(e));
                    }
                }
            }
            (Some(_), false) => {
                let p = g.pipeline.take().expect("pipeline");
                g.old_drops += p.drops();
                g.retain(p.handle(), Instant::now(), self.max_age());
                drop(g);
                let stopped = p.stop();
                lock(&self.inner).refresh_retained(&stopped, Instant::now());
                log::info!("buffer: stopped");
            }
            _ => {}
        }
    }

    /// Call after a counted failure. Tells the user once when the buffer
    /// does not come back by itself (see [`Backoff::lasting`]). `reason` is
    /// the start error.
    fn warn_failing(&self, g: &Inner, reason: Option<String>) {
        if !g.backoff.lasting() || g.paused || g.sleeping || self.stop.load(Ordering::Relaxed) {
            return;
        }
        // Windows can hide the popup over a full-screen game. No sound at
        // login: nothing was recorded yet, so nothing is lost.
        self.warn(g.recorded, move || {
            let text = t(
                "Nothing is being recorded. Nyxov keeps trying. Run nyxov doctor to find the cause.",
            );
            let body = reason.map_or_else(|| text.into(), |e| format!("{text}\n{e}"));
            (t("Capture stopped"), body)
        });
    }

    /// Set the allowlist state.
    pub fn set_wanted(&self, wanted: bool) {
        let changed = {
            let mut g = lock(&self.inner);
            std::mem::replace(&mut g.wanted, wanted) != wanted
        };
        if changed {
            log::info!(
                "allowlist: {}",
                if wanted { "app runs" } else { "no app runs" }
            );
            self.reconcile();
        }
    }

    /// Pause: stop the pipeline before the return. Resume: the controller
    /// starts the pipeline, so the call does not wait for the portal
    /// dialog.
    pub fn set_paused(&self, paused: bool) {
        self.apply_paused(|_| paused);
    }

    /// Pause a running (or waiting) buffer; resume a paused or halted one.
    /// True when it is paused now.
    /// The flip happens under one lock, so two quick presses cannot both
    /// read the same state.
    pub fn toggle_paused(&self) -> bool {
        let pause_away = self.pause_away();
        self.apply_paused(|g| !(g.paused || g.halted || pause_away && g.away != 0))
    }

    fn apply_paused(&self, decide: impl FnOnce(&Inner) -> bool) -> bool {
        let paused = {
            let mut g = lock(&self.inner);
            let paused = decide(&g);
            g.paused = paused;
            // The user acted: no news about an older halt.
            g.halt_notice = None;
            g.share_ended = None;
            g.halted_by_lock = false;
            if !paused {
                // A user resume tries at once, also after a cancelled dialog.
                g.backoff.reset();
                g.halted = false;
                // It also wins over a lock, until the next one.
                g.away = 0;
            }
            paused
        };
        if paused {
            self.reconcile();
        } else {
            self.wake_controller();
        }
        paused
    }

    /// Suspend/resume hook (Linux `PrepareForSleep`). Stops the pipeline
    /// before suspend so CUDA/NVENC contexts tear down cleanly, and wakes
    /// the controller after resume without clearing user `paused` or `halted`.
    #[cfg(any(target_os = "linux", test))]
    pub fn set_sleeping(&self, sleeping: bool) {
        let changed = {
            let mut g = lock(&self.inner);
            let prev = std::mem::replace(&mut g.sleeping, sleeping);
            if !sleeping && prev {
                g.backoff.reset();
            }
            prev != sleeping
        };
        if !changed {
            return;
        }
        if sleeping {
            log::info!("power: suspending; stopping buffer");
            self.reconcile();
        } else {
            log::info!("power: resumed; waking buffer");
            self.wake_controller();
        }
    }

    /// `source` (see [`session`]) reports the session locked or idle, or the
    /// user back. With `pause_when_locked` the buffer pauses meanwhile; a
    /// user pause, a halt and a recording stay as they are. Only a halt that
    /// the lock caused ends when the user is back, with or without the
    /// setting.
    #[cfg(any(target_os = "linux", target_os = "windows", test))]
    pub(crate) fn set_away(&self, source: u8, away: bool) {
        let pause_away = self.pause_away();
        let is_away = {
            let mut g = lock(&self.inner);
            let before = g.away;
            if away {
                g.away |= source;
            } else {
                g.away &= !source;
            }
            if (before != 0) == (g.away != 0) {
                return;
            }
            if before != 0 {
                g.backoff.reset();
            }
            if g.check_lock_halt(Instant::now()) {
                log::info!("session: the lock ended the screen share; it comes back after it");
            }
            if g.away == 0 && std::mem::take(&mut g.halted_by_lock) {
                log::info!("session: the user is back, sharing the screen again");
                g.halted = false;
                drop(g);
                self.wake_controller();
                return;
            }
            g.away != 0
        };
        if !pause_away {
            return;
        }
        if is_away {
            log::info!("session: locked or idle; pausing the buffer");
            self.reconcile();
        } else {
            log::info!("session: the user is back");
            self.wake_controller();
        }
    }

    /// Start the lock watchers once `pause_when_locked` is on. Unit tests
    /// call `set_away` themselves.
    fn watch_session(&self) {
        if lock(&self.live).pause_when_locked {
            self.start_session_watch();
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn start_session_watch(&self) {
        if !cfg!(test) {
            self.session_watch
                .call_once(|| session::spawn(self.me.clone()));
        }
    }

    /// Start a full recording (see [`record`]) into the clip folder (with
    /// `organize_by_game`, the game folder at the start). A paused or
    /// halted buffer resumes: a recording needs capture. Already
    /// recording: nothing changes.
    pub fn start_recording(&self) -> Result<(), String> {
        let _control = lock(&self.record_control);
        if self.stop.load(Ordering::Relaxed) {
            return Err("the daemon is stopping".into());
        }
        self.spec.as_ref().map_err(Clone::clone)?;
        let mut rec = lock(&self.recording);
        if rec.as_ref().is_some_and(|r| !r.ended()) {
            return Ok(());
        }
        let live = lock(&self.inner)
            .pipeline
            .as_ref()
            .map(|p| p.handle().clone());
        let game = self.game(live.as_ref(), self.max_age(), None);
        let dir = self.target_dir(game.as_deref());
        let me = self.me.clone();
        let live: record::Live = Box::new(move || {
            let d = me.upgrade()?;
            let g = lock(&d.inner);
            g.pipeline.as_ref().map(|p| p.handle().clone())
        });
        let me = self.me.clone();
        let on_error: record::OnError = Box::new(move |e| {
            if let Some(d) = me.upgrade() {
                let e = e.to_string();
                d.warn(true, move || (t("Recording stopped"), e));
            }
        });
        *rec = Some(
            record::Recording::start(dir, game, live, Arc::clone(&self.record_merges), on_error)
                .map_err(|e| format!("record thread: {e}"))?,
        );
        drop(rec);
        let s = self.status();
        if s.paused || s.halted {
            self.set_paused(false);
        } else {
            // Without an app of the list the capture starts only now.
            self.wake_controller();
        }
        Ok(())
    }

    /// Finish the recording file and stop. The status keeps the path of
    /// the last file.
    pub fn stop_recording(&self) {
        let _control = lock(&self.record_control);
        // Join the writer without the lock, so the status still answers.
        let Some(mut rec) = lock(&self.recording).take() else {
            return;
        };
        rec.stop();
        lock(&self.recording).get_or_insert(rec);
        self.wake_controller();
    }

    /// True while a recording runs.
    fn recording(&self) -> bool {
        lock(&self.recording).as_ref().is_some_and(|r| !r.ended())
    }

    /// Stop a running recording, else start one. True when it started one.
    pub fn toggle_recording(&self) -> Result<bool, String> {
        if self.recording() {
            self.stop_recording();
            Ok(false)
        } else {
            self.start_recording().map(|()| true)
        }
    }

    /// The pause key: toggle the buffer, with a sound.
    fn pause_key(&self) {
        self.key_cue(if self.toggle_paused() {
            KeyCue::Pause
        } else {
            KeyCue::Resume
        });
    }

    /// The record key: toggle the recording, with a sound.
    fn record_key(&self) {
        match self.toggle_recording() {
            Ok(true) => self.key_cue(KeyCue::RecordStart),
            Ok(false) => self.key_cue(KeyCue::RecordStop),
            Err(e) => {
                log::warn!("hotkey record: {e}");
                self.warn_not_recording(e);
            }
        }
    }

    /// Mark this moment in the running full recording: a chapter of its
    /// file.
    pub fn mark(&self) -> Result<(), String> {
        lock(&self.recording)
            .as_ref()
            .filter(|r| !r.ended())
            .ok_or("no full recording is running")?
            .mark()
    }

    /// The marker key: mark this moment, with a sound.
    fn marker_key(&self) {
        match self.mark() {
            Ok(()) => self.key_cue(KeyCue::Marker),
            Err(e) => log::warn!("hotkey marker: {e}"),
        }
    }

    /// Play the sound of a key and block until it ends (`key_cue` setting).
    fn key_cue(&self, cue: KeyCue) {
        self.overlay(Note::Key(cue));
        let (on, volume) = {
            let live = lock(&self.live);
            (live.key_cue, live.cue_volume)
        };
        if !on {
            return;
        }
        #[cfg(test)]
        {
            let _ = volume;
            lock(&self.key_cues).push(cue);
        }
        #[cfg(not(test))]
        cue::play_key(cue, volume);
    }

    /// Show `note` on the screen (`[overlay]` setting).
    fn overlay(&self, note: Note) {
        let config = lock(&self.live).overlay.clone();
        overlay::show(&config, note);
    }

    /// `StatusInfo::hotkey_hint`: the hotkey hint, after a warning when
    /// no GPU encoder opened and the capture encodes on the CPU.
    fn status_hint(&self) -> Option<String> {
        if share_dialog_waits() {
            return Some(share_dialog_text().into());
        }
        let hotkey = lock(&self.hotkey).hint.clone();
        let cpu = matches!(&self.spec, Ok(s) if s.preference == BackendPreference::Software
            && matches!(s.source, Source::Capture));
        if !cpu {
            return hotkey;
        }
        let warn = if self.config.encode.software {
            nyxov_core::i18n::t("Recording on the CPU (libx264). This can lower your game FPS.")
        } else {
            nyxov_core::i18n::t(
                "No GPU encoder found. Recording on the CPU (libx264), which can lower game FPS. Run nyxov doctor.",
            )
        };
        Some(match hotkey {
            Some(h) => format!("{warn} {h}"),
            None => warn.to_string(),
        })
    }

    fn direct_capture(&self) -> DirectCapture {
        #[cfg(target_os = "linux")]
        if self.config.direct_capture {
            return nyxov_capture::kms::state();
        }
        DirectCapture::Off
    }

    pub fn status(&self) -> StatusInfo {
        let (recording, recording_seconds, recording_path) = match &*lock(&self.recording) {
            Some(r) if !r.ended() => (true, r.seconds(), r.path()),
            Some(r) => (false, 0, r.path()),
            None => (false, 0, None),
        };
        let pause_away = lock(&self.live).pause_when_locked && !recording;
        let g = lock(&self.inner);
        let cap = self.spec.as_ref().map_or(u32::MAX, |s| s.buffer_seconds);
        StatusInfo {
            buffering: g.pipeline.is_some(),
            paused: g.paused || pause_away && g.away != 0,
            halted: g.halted,
            buffer_seconds: g
                .pipeline
                .as_ref()
                .map_or(0, |p| p.handle().seconds().min(cap)),
            capped: g
                .pipeline
                .as_ref()
                .is_some_and(|p| p.handle().buffer.capped()),
            retained_seconds: g
                .fresh_retained(Instant::now(), self.max_age())
                .map_or(0, |h| h.seconds().min(cap)),
            drops: g.old_drops + g.pipeline.as_ref().map_or(0, Pipeline::drops),
            hotkey_hint: self.status_hint(),
            recording,
            recording_seconds,
            recording_path,
            direct_capture: self.direct_capture(),
        }
    }

    /// Save the buffer to a new file in a worker thread and wait for it.
    /// Then play the save cue (in the background). Shutdown waits for the
    /// save, so an exit never leaves a cut file.
    ///
    /// Mashed presses share one save: while a save runs, a further call
    /// waits for it and returns its result.
    pub fn clip(&self) -> Result<PathBuf, String> {
        self.clip_last(None)
    }

    /// Like [`Self::clip`] with only the last seconds (`None`: the whole
    /// buffer). Only saves of the same length share a file; another length
    /// saves beside them, so it does not wait and miss its moment.
    pub fn clip_last(&self, last: Option<u32>) -> Result<PathBuf, String> {
        let save = {
            let mut saving = lock(&self.saving);
            match saving.iter().find(|(l, _)| *l == last) {
                Some((_, save)) => Arc::clone(save),
                None => {
                    let save = Arc::default();
                    saving.push((last, Arc::clone(&save)));
                    save
                }
            }
        };
        save.get_or_init(|| {
            let r = self.save_clip(last);
            lock(&self.saving).retain(|(l, _)| *l != last);
            #[cfg(target_os = "linux")]
            if let Ok(path) = &r {
                let mut recent = lock(&self.recent_clips);
                recent.retain(|(_, saved)| saved.elapsed() < RECENT);
                recent.push((path.clone(), Instant::now()));
                drop(recent);
                self.clean_up(SystemTime::now());
            }
            r
        })
        .clone()
    }

    fn save_clip(&self, last: Option<u32>) -> Result<PathBuf, String> {
        let _job = self.begin_job().ok_or("the daemon is stopping")?;
        let (live, retained) = {
            let g = lock(&self.inner);
            (
                g.pipeline.as_ref().map(|p| p.handle().clone()),
                g.fresh_retained(Instant::now(), self.max_age()).cloned(),
            )
        };
        let (snap, streams) = first_snapshot(live.as_ref(), retained.as_ref(), last)
            .ok_or("the replay buffer is empty")?;
        let game = self.game(
            live.as_ref().or(retained.as_ref()),
            Duration::from_micros(u64::try_from(snap.duration()).unwrap_or(0)),
            Some((&snap, &streams)),
        );
        let dir = self.target_dir(game.as_deref());
        let container = lock(&self.live).container;
        let end = snap.packets.iter().map(|p| p.pts + p.duration).max();
        let started = Instant::now();
        let worker = std::thread::Builder::new()
            .name("nyxov-save".into())
            .spawn(move || -> Result<(PathBuf, Option<u64>), String> {
                nyxov_core::debug::background_thread();
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
                let path = nyxov_core::config::reserve_clip_path(&dir, container)
                    .map_err(|e| format!("cannot create a clip in {}: {e}", dir.display()))?;
                let c = match container {
                    ContainerKind::Mkv => Container::Mkv,
                    ContainerKind::Mp4 => Container::Mp4,
                };
                let debug = nyxov_core::debug::active().join(",");
                let mut tags = vec![("nyxov_version", env!("CARGO_PKG_VERSION"))];
                if !debug.is_empty() {
                    tags.push(("nyxov_debug", debug.as_str()));
                }
                if let Some(g) = &game {
                    tags.push(("game", g));
                }
                // Write to a hidden `.part` file and rename it over the reserved
                // name when done. The guard removes both files on an error or a
                // panic, so a clip never shows up half written.
                struct Cleanup(PathBuf, PathBuf, bool);
                impl Drop for Cleanup {
                    fn drop(&mut self) {
                        if !self.2 {
                            let _ = std::fs::remove_file(&self.0);
                            let _ = std::fs::remove_file(&self.1);
                        }
                    }
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let part = path.with_file_name(format!(".part-{name}"));
                let mut guard = Cleanup(path.clone(), part.clone(), false);
                nyxov_encode::save_tagged(&snap, &streams, &part, c, &tags)
                    .map_err(|e| format!("save failed: {e}"))?;
                std::fs::rename(&part, &path).map_err(|e| format!("save failed: {e}"))?;
                guard.2 = true;
                Ok((path, nyxov_core::config::free_space(&dir)))
            })
            .map_err(|e| format!("save thread: {e}"))?;
        let (path, free) = worker.join().map_err(|_| "save thread panicked")??;
        log::info!(
            "clip: {} ({} bytes, {} ms)",
            path.display(),
            std::fs::metadata(&path).map_or(0, |m| m.len()),
            started.elapsed().as_millis()
        );
        if let (None, Some(h), Some(end)) = (last, &live, end) {
            h.mark_saved(end);
        }
        self.cue(&path);
        if let Some(free) = free {
            self.check_disk(free);
        }
        Ok(path)
    }

    /// "Delete old clips": one run in the background after a save. Nothing
    /// when it is off or a run is on its way. `now` is for the tests: no
    /// file there is a day old.
    #[cfg(target_os = "linux")]
    pub fn clean_up(&self, now: SystemTime) {
        let live = lock(&self.live).clone();
        if live.cleanup.is_none() {
            return;
        }
        let me = self.me.clone();
        let thread = std::thread::Builder::new()
            .name("nyxov-cleanup".into())
            .spawn(move || {
                let Some(d) = me.upgrade() else { return };
                let (Ok(mut seen), Some(_job)) = (d.cleanup_seen.try_lock(), d.begin_job()) else {
                    return;
                };
                nyxov_core::debug::background_thread();
                // Give way to a save or a Shrink job, the exit and a change of
                // the settings. The next save starts a new run.
                let go_on = || {
                    *lock(&d.jobs) == 1 && !d.stop.load(Ordering::Relaxed) && *lock(&d.live) == live
                };
                // By the monotonic clock: a jump of the system time does not
                // make a new clip old.
                let recent: Vec<PathBuf> = lock(&d.recent_clips)
                    .iter()
                    .filter(|(_, saved)| saved.elapsed() < RECENT)
                    .map(|(path, _)| path.clone())
                    .collect();
                let delete = |p: &Path| trash::delete(p).map_err(|e| e.to_string());
                let own = nyxov_core::config::ui_path();
                if let Err(e) = cleanup::run(&live, &own, &mut seen, &recent, now, &go_on, &delete)
                {
                    log::warn!("cleanup: {e}; the rest stays");
                }
            });
        if let Err(e) = thread {
            log::warn!("cleanup thread: {e}");
        }
    }

    /// Warn when `free`, the free bytes of the clip folder after a save, went
    /// under [`LOW_DISK`]. The next warning needs a save above it in between.
    fn check_disk(&self, free: u64) {
        let low = free < LOW_DISK;
        if self.low_disk.swap(low, Ordering::Relaxed) || !low {
            return;
        }
        let dir = self.save_dir();
        log::warn!(
            "clip: only {} MB free in {}",
            free / 1_000_000,
            dir.display()
        );
        self.warn(false, move || {
            let body = tf(
                "Less than 2 GB free in {0}. Delete some clips or pick another folder before saves fail.",
                &[&dir.display()],
            );
            (t("Low disk space"), body)
        });
    }

    /// Shrink `input` to at most `target_mb` MB. The output goes next to
    /// the input. The job cancels when the daemon stops or `gone` says the
    /// client left. A failed or cancelled job leaves no output file.
    pub fn shrink(
        &self,
        input: &Path,
        target_mb: u32,
        gone: &dyn Fn() -> bool,
    ) -> Result<PathBuf, String> {
        self.shrink_with_progress(input, target_mb, &ShrinkEdit::default(), gone, &mut |_| {})
    }

    /// Like [`Self::shrink`] with the kept parts and track gains of `edit`,
    /// forwarding `0.0..=1.0` progress updates to `on_progress`.
    pub fn shrink_with_progress(
        &self,
        input: &Path,
        target_mb: u32,
        edit: &ShrinkEdit,
        gone: &dyn Fn() -> bool,
        on_progress: &mut dyn FnMut(f32),
    ) -> Result<PathBuf, String> {
        if target_mb == 0 {
            return Err("the target size must be at least 1 MB".into());
        }
        if !input.is_file() {
            return Err(format!("{} is not a file", input.display()));
        }
        let spec = self.spec.as_ref().map_err(Clone::clone)?;
        let _job = self.begin_job().ok_or("the daemon is stopping")?;
        let output = reserve_shrunk_path(input, target_mb, edit.format.ext())
            .map_err(|e| format!("cannot create the output file: {e}"))?;
        let exe = self.job_exe.clone().unwrap_or_else(self_exe);
        let job = shrink_job::JobSpec {
            input: input.to_path_buf(),
            output: output.clone(),
            target_mb,
            edit: edit.clone(),
            profile: spec.profile.clone(),
            software: matches!(spec.preference, BackendPreference::Software),
            gpu: nyxov_encode::gpu::render_gpu(),
        };
        let (started, in_bytes) = (
            Instant::now(),
            std::fs::metadata(input).map_or(0, |m| m.len()),
        );
        match shrink_job::run_in_child(&exe, &job, &self.stop, gone, on_progress) {
            Ok((bytes, encoder)) => {
                log::info!(
                    "shrink: {} ({in_bytes} -> {bytes} bytes, {encoder}, {} ms)",
                    output.display(),
                    started.elapsed().as_millis()
                );
            }
            Err(e) => {
                log::warn!(
                    "shrink: failed after {} ms ({in_bytes} bytes in): {e}",
                    started.elapsed().as_millis()
                );
                // `reserve_shrunk_path` made the file. No result: remove it.
                let _ = std::fs::remove_file(&output);
                return Err(format!("shrink failed: {e}"));
            }
        }
        Ok(output)
    }

    /// Count a new Shrink job or clip save. `None` when the daemon is
    /// stopping, so shutdown never misses a job.
    fn begin_job(&self) -> Option<JobGuard<'_>> {
        let mut n = lock(&self.jobs);
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        *n += 1;
        Some(JobGuard(self))
    }

    /// Wait until no Shrink job or clip save runs, at most [`JOB_WAIT`].
    /// The Shrink jobs already see the stop flag and remove their files.
    fn wait_jobs(&self) {
        let n = lock(&self.jobs);
        let (n, timeout) = self
            .jobs_done
            .wait_timeout_while(n, JOB_WAIT, |n| *n > 0)
            .unwrap_or_else(|e| e.into_inner());
        if timeout.timed_out() {
            log::warn!("shutdown: {} job(s) did not end", *n);
        }
    }

    /// The save sound, `Off` when `save_cue` is off.
    fn cue_sound(&self) -> CueSound {
        let live = lock(&self.live);
        if live.save_cue {
            live.cue_sound
        } else {
            CueSound::Off
        }
    }

    /// Play a save sound once in the background.
    fn preview_cue(&self, sound: CueSound, volume: u8) -> Response {
        match std::thread::Builder::new()
            .name("nyxov-cue-preview".into())
            .spawn(move || cue::play(sound, volume))
        {
            Ok(_) => Response::Ok,
            Err(e) => Response::Error(format!("cue thread: {e}")),
        }
    }

    fn cue(&self, path: &Path) {
        self.overlay(Note::Clip);
        let (notify, volume) = {
            let live = lock(&self.live);
            (live.notify, live.cue_volume)
        };
        let sound = self.cue_sound();
        // Unit tests save clips: no real sound or desktop notification from them.
        if cfg!(test) || (sound == CueSound::Off && !notify) {
            return;
        }
        let path = path.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("nyxov-cue".into())
            .spawn(move || {
                // The sound first: the notification server can hang.
                cue::play(sound, volume);
                if notify {
                    cue::notify_saved(&path);
                }
            });
    }

    pub(crate) fn cue_error(&self, reason: &str) {
        let reason = reason.to_string();
        self.warn(true, move || (t("Clip failed"), reason));
    }

    /// A key or the tray could not start a recording. No sound: the start
    /// sound of the key is missing. An IPC client shows the error itself.
    pub(crate) fn warn_not_recording(&self, reason: String) {
        self.warn(false, move || (t("Recording did not start"), reason));
    }

    /// Show a warning in the background: a desktop notification with the
    /// title and the body that `text` gives, in the language of the UI, and
    /// with `chime` the error sound (if the save sound is on). With
    /// `notify_warnings` off it is only a log line, and the sound stays.
    fn warn(&self, chime: bool, text: impl FnOnce() -> (&'static str, String) + Send + 'static) {
        let popup = lock(&self.live).notify_warnings;
        #[cfg(test)]
        {
            self.chimes.fetch_add(chime.into(), Ordering::Relaxed);
            if popup {
                lock(&self.warned).push(text());
            }
        }
        #[cfg(not(test))]
        {
            // The integration tests run the synthetic source.
            if matches!(&self.spec, Ok(s) if matches!(s.source, Source::Synthetic(_))) {
                return;
            }
            let chime = chime && self.cue_sound() != CueSound::Off;
            let config = lock(&self.live).overlay.clone();
            let _ = std::thread::Builder::new()
                .name("nyxov-warn".into())
                .spawn(move || {
                    nyxov_core::i18n::set_language(nyxov_core::i18n::ui_language());
                    let (summary, body) = text();
                    overlay::show(&config, Note::Warning(summary));
                    if chime {
                        cue::play_error_chime();
                    }
                    if popup {
                        cue::notify_warning(summary, &body);
                    } else {
                        log::warn!("{summary}: {body}");
                    }
                });
        }
    }

    /// Stop the pipeline for exit. Wait for the clip saves to finish,
    /// the Shrink jobs to clean up, and late-track merges to finish.
    pub fn shutdown(&self) {
        // Before the pipeline stops, so the file gets the last packets.
        self.stop_recording();
        self.request_stop();
        self.reconcile();
        self.wait_jobs();
        self.record_merges.wait(JOB_WAIT);
        // The hotkey threads hold the daemon until the process ends, so
        // drop the kept buffer here: a disk buffer then deletes its files.
        let retained = lock(&self.inner).retained.take();
        drop(retained);
    }

    /// Apply one request.
    pub fn handle_request(&self, req: &Request) -> Response {
        self.handle_request_from(req, &|| false)
    }

    /// Apply one request. `gone` tells if the client left. It cancels a
    /// running Shrink job.
    pub fn handle_request_from(&self, req: &Request, gone: &dyn Fn() -> bool) -> Response {
        match req {
            Request::Clip => match self.clip() {
                Ok(p) => Response::Clip(p),
                Err(e) => Response::Error(e),
            },
            Request::ClipLast(0) => {
                Response::Error("the clip length must be at least 1 second".into())
            }
            Request::ClipLast(seconds) => match self.clip_last(Some(*seconds)) {
                Ok(p) => Response::Clip(p),
                Err(e) => Response::Error(e),
            },
            Request::Marker => match self.mark() {
                Ok(()) => Response::Ok,
                Err(e) => Response::Error(e),
            },
            Request::Status => Response::Status(self.status()),
            Request::Pause => {
                self.set_paused(true);
                Response::Ok
            }
            Request::Resume => {
                self.set_paused(false);
                Response::Ok
            }
            Request::PreviewCue(sound) => self.preview_cue(*sound, lock(&self.live).cue_volume),
            Request::PreviewCueAt(sound, volume) => self.preview_cue(*sound, *volume),
            Request::SetLive(config) => {
                *lock(&self.live) = config.clone();
                self.watch_session();
                // `pause_when_locked` can start or stop the buffer.
                self.wake_controller();
                Response::Ok
            }
            Request::Toggle => {
                self.toggle_paused();
                Response::Status(self.status())
            }
            Request::Record(action) => {
                let r = match action {
                    RecordAction::Start => self.start_recording(),
                    RecordAction::Stop => {
                        self.stop_recording();
                        Ok(())
                    }
                    RecordAction::Toggle => self.toggle_recording().map(|_| ()),
                };
                match r {
                    Ok(()) => Response::Status(self.status()),
                    Err(e) => Response::Error(e),
                }
            }
            Request::Shutdown => {
                self.request_stop();
                Response::Ok
            }
            Request::Info => Response::Info(self.info()),
            Request::Restart => {
                self.restart.store(true, Ordering::Relaxed);
                self.request_stop();
                Response::Ok
            }
            Request::Shrink {
                input,
                target_mb,
                edit,
            } => match self.shrink_with_progress(input, *target_mb, edit, gone, &mut |_| {}) {
                Ok(p) => Response::Shrunk(p),
                Err(e) => Response::Error(e),
            },
            Request::ConfigureShortcuts => match self.hotkey_configure.configure() {
                Ok(()) => Response::Ok,
                Err(e) => Response::Error(e),
            },
        }
    }
}

/// Reserve `<stem>_<N>mb.<ext>` beside `input` (`_2`, `_3`, ... if taken).
fn reserve_shrunk_path(input: &Path, target_mb: u32, ext: &str) -> io::Result<PathBuf> {
    let stem = input
        .file_stem()
        .map_or_else(|| "clip".into(), |s| s.to_string_lossy().into_owned());
    let dir = input.parent().unwrap_or_else(|| Path::new("."));
    for n in 1u32.. {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("_{n}")
        };
        let path = dir.join(format!("{stem}_{target_mb}mb{suffix}.{ext}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("the suffix loop only ends with a return")
}

/// Run the mode controller until stop: reconcile every 500 ms and read
/// `/proc` every [`ALLOWLIST_POLL`] in allowlist mode.
pub fn spawn_controller(daemon: &Arc<Daemon>) -> io::Result<std::thread::JoinHandle<()>> {
    let d = Arc::clone(daemon);
    let sampler = Arc::clone(daemon);
    std::thread::Builder::new()
        .name("nyxov-focus".into())
        .spawn(move || {
            let mut focus = focus::Sampler::default();
            while !sampler.stop.load(Ordering::Relaxed) {
                let app = focus.game();
                lock(&sampler.focus).push(Instant::now(), app.as_deref());
                std::thread::sleep(Duration::from_secs(1));
            }
        })?;
    std::thread::Builder::new()
        .name("nyxov-control".into())
        .spawn(move || {
            let apps = match &d.config.capture {
                CaptureMode::Allowlist { apps } => Some(apps.clone()),
                _ => None,
            };
            let mut last_poll: Option<Instant> = None;
            while !d.stop.load(Ordering::Relaxed) {
                if let Some(apps) = &apps
                    && last_poll.is_none_or(|t| t.elapsed() >= ALLOWLIST_POLL)
                {
                    last_poll = Some(Instant::now());
                    let names = allowlist::system_process_names();
                    d.set_wanted(allowlist::any_running(
                        apps,
                        names.iter().map(String::as_str),
                    ));
                }
                d.reconcile();
                d.wait_for_wake();
            }
        })
}

/// Listen for systemd-logind `PrepareForSleep` on the system bus so the
/// pipeline (and CUDA/NVENC context) stops cleanly before suspend and
/// restarts on wake. Exits silently when logind or the system bus is absent.
#[cfg(target_os = "linux")]
fn spawn_sleep_watcher(daemon: &Arc<Daemon>) {
    let d = Arc::downgrade(daemon);
    let _ = std::thread::Builder::new()
        .name("nyxov-sleep".into())
        .spawn(move || {
            let Ok(conn) = zbus::blocking::Connection::system() else {
                log::debug!("sleep watcher: no system D-Bus");
                return;
            };
            let Ok(proxy) = zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
            ) else {
                return;
            };
            let Ok(signals) = proxy.receive_signal("PrepareForSleep") else {
                log::debug!("sleep watcher: cannot subscribe to PrepareForSleep");
                return;
            };
            // A delay inhibitor holds suspend until the pipeline has stopped
            // (logind waits up to InhibitDelayMaxSec). Dropping the fd
            // releases it.
            let inhibit = || {
                proxy
                    .call::<_, _, zbus::zvariant::OwnedFd>(
                        "Inhibit",
                        &("sleep", "Nyxov", "Stop the replay buffer", "delay"),
                    )
                    .map_err(|e| log::debug!("sleep watcher: no inhibitor: {e}"))
                    .ok()
            };
            let mut inhibitor = inhibit();
            for sig in signals {
                let Ok(going_to_sleep) = sig.body().deserialize::<bool>() else {
                    continue;
                };
                let Some(daemon) = d.upgrade() else {
                    return;
                };
                if daemon.stop.load(Ordering::Relaxed) {
                    return;
                }
                daemon.set_sleeping(going_to_sleep);
                inhibitor = if going_to_sleep { None } else { inhibit() };
            }
            drop(inhibitor);
            // The bus went away: never leave the buffer stuck in sleep.
            if let Some(daemon) = d.upgrade() {
                daemon.set_sleeping(false);
            }
        });
}

fn share_dialog_text() -> &'static str {
    t(
        "Your desktop is asking which screen Nyxov can record. Pick one in that window (it may be behind others).",
    )
}

/// The desktop shows its dialog for the screen share, for so long that the
/// user may not have seen it.
fn share_dialog_waits() -> bool {
    #[cfg(target_os = "linux")]
    return nyxov_capture::wayland::asking_for().is_some_and(|d| d >= SHARE_DIALOG_WAIT);
    #[cfg(not(target_os = "linux"))]
    false
}

/// Run `start` on a helper thread and wait for it. When `keep` turns
/// false (pause, halt, stop, the allowlist app is gone), cancel the start
/// and join the helper. The portal session then closes before the
/// return, so the token file is complete before an exec, and no second
/// start can run beside this one. `None`: the start was cancelled; a
/// pipeline that started first is dropped (stopped).
fn run_start<T: Send + 'static>(
    start: impl FnOnce(&Cancel) -> Result<T, StartError> + Send + 'static,
    keep: impl Fn() -> bool,
) -> Option<Result<T, StartError>> {
    let cancel = Cancel::default();
    let (tx, rx) = mpsc::channel();
    let helper = {
        let cancel = cancel.clone();
        std::thread::Builder::new()
            .name("nyxov-start".into())
            .spawn(move || {
                let _ = tx.send(start(&cancel));
            })
    };
    let helper = match helper {
        Ok(h) => h,
        Err(e) => return Some(Err(StartError::Failed(format!("start thread: {e}")))),
    };
    let result = loop {
        match rx.recv_timeout(START_POLL) {
            Ok(r) => break Some(r),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !keep() {
                    cancel.cancel();
                    break None;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Some(Err(StartError::Failed("start thread ended".into())));
            }
        }
    };
    if result.is_none() {
        drop(rx.recv());
    }
    let _ = helper.join();
    result
}

/// Bind the socket at `path`. Remove a stale socket file first.
/// Fail if a daemon answers on the path.
pub fn bind(path: &Path) -> io::Result<IpcListener> {
    ipc::prepare_socket_dir(path)?;
    if path.exists() {
        match IpcStream::connect(path) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("a daemon already runs on {}", path.display()),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                std::fs::remove_file(path)?;
            }
            Err(e) => return Err(e),
        }
    }
    IpcListener::bind(path)
}

/// Accept clients until the stop flag is set. One thread serves each client.
pub fn serve(listener: &IpcListener, daemon: &Arc<Daemon>) {
    if let Err(e) = listener.set_nonblocking(true) {
        log::error!("set_nonblocking: {e}");
        return;
    }
    while !daemon.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok(stream) => {
                let d = Arc::clone(daemon);
                std::thread::spawn(move || {
                    if let Err(e) = handle_client(stream, &d) {
                        log::warn!("client error: {e}");
                    }
                });
            }
            // The stop flag is seen this late at most.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                listener.wait(Duration::from_millis(250));
            }
            Err(e) => {
                log::warn!("accept: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// True when the peer closed the socket. A client waits for the answer and
/// sends nothing, so a readable socket with 0 bytes means it left.
fn client_gone(stream: &IpcStream) -> bool {
    stream.peer_closed()
}

fn handle_client(stream: IpcStream, daemon: &Daemon) -> io::Result<()> {
    serve_client(stream, daemon, CLIENT_IDLE)
}

/// Answer the requests of one client. A client that sends no request for
/// `idle`, or does not read an answer for [`CLIENT_WRITE`], is dropped, so
/// a stuck client never holds a thread.
fn serve_client(mut stream: IpcStream, daemon: &Daemon, idle: Duration) -> io::Result<()> {
    stream.set_read_timeout(Some(idle))?;
    stream.set_write_timeout(Some(CLIENT_WRITE))?;
    loop {
        let req: Request = match ipc::read_frame(&mut stream) {
            Ok(req) => req,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                log::debug!("client: no request for {} s; closed", idle.as_secs());
                return Ok(());
            }
            Err(e) => {
                let _ = ipc::write_frame(&mut stream, &Response::Error(e.to_string()));
                return Err(e);
            }
        };
        if matches!(req, Request::Shutdown | Request::Restart) {
            if matches!(req, Request::Restart) {
                daemon.restart.store(true, Ordering::Relaxed);
            }
            // Write the reply before triggering stop so `serve` does not exit
            // or exec before the client receives `Response::Ok`.
            let res = ipc::write_frame(&mut stream, &Response::Ok);
            let _ = io::Write::flush(&mut stream);
            daemon.request_stop();
            return res;
        }
        if let Request::Shrink {
            input,
            target_mb,
            edit,
        } = &req
        {
            let gone_stream = stream.try_clone()?;
            let write_broken = std::cell::Cell::new(false);
            let mut on_progress = |p: f32| {
                if write_broken.get() {
                    return;
                }
                let permille = (p.clamp(0.0, 1.0) * 1000.0).round() as u16;
                if ipc::write_frame(&mut stream, &Response::Progress(permille)).is_err() {
                    write_broken.set(true);
                }
            };
            let resp = match daemon.shrink_with_progress(
                input,
                *target_mb,
                edit,
                &|| write_broken.get() || client_gone(&gone_stream),
                &mut on_progress,
            ) {
                Ok(p) => Response::Shrunk(p),
                Err(e) => Response::Error(e),
            };
            if !write_broken.get() {
                ipc::write_frame(&mut stream, &resp)?;
            }
            continue;
        }
        let resp = daemon.handle_request_from(&req, &|| client_gone(&stream));
        ipc::write_frame(&mut stream, &resp)?;
    }
}

/// Run the daemon on `listener` until the stop flag is set: the
/// controller, the desktop parts (tray, hotkeys) when asked, the IPC
/// server. Stops the pipeline before it returns.
pub fn run(listener: &IpcListener, daemon: &Arc<Daemon>, desktop: bool) {
    let controller = match spawn_controller(daemon) {
        Ok(t) => Some(t),
        Err(e) => {
            log::error!("controller thread: {e}");
            None
        }
    };
    #[cfg(target_os = "linux")]
    spawn_sleep_watcher(daemon);
    daemon.watch_session();
    if desktop {
        // Each action runs off the hotkey thread so the next press is not lost.
        let action = |name: &'static str, f: fn(&Daemon)| -> hotkey::Trigger {
            let d = Arc::clone(daemon);
            Arc::new(move || {
                let d = Arc::clone(&d);
                let _ = std::thread::Builder::new()
                    .name(name.into())
                    .spawn(move || f(&d));
            })
        };
        fn clip(d: &Daemon, last: Option<u32>) {
            if let Err(e) = d.clip_last(last) {
                log::warn!("hotkey clip: {e}");
                d.cue_error(&e);
            }
        }
        let save = action("nyxov-hotkey-clip", |d| clip(d, None));
        let save_last = action("nyxov-hotkey-last", |d| {
            clip(d, Some(d.config.hotkey.save_last_seconds));
        });
        let toggle_buffer = action("nyxov-hotkey-buffer", Daemon::pause_key);
        let toggle_recording = action("nyxov-hotkey-record", Daemon::record_key);
        let marker = action("nyxov-hotkey-marker", Daemon::marker_key);
        if daemon.config.voice_save {
            let (save, d) = (Arc::clone(&save), Arc::clone(daemon));
            nyxov_audio::voice::start(
                &nyxov_core::config::voice_dir(),
                &daemon.config.voice_phrase,
                move || {
                    log::info!("voice: heard the phrase");
                    save();
                },
                move |e| {
                    log::warn!("voice: {e}");
                    d.warn(true, move || (t("Save by voice does not work"), e));
                },
            );
        }
        let keys = &daemon.config.hotkey;
        hotkey::start(
            vec![
                (hotkey::SAVE_CLIP, keys.save_clip.clone(), save),
                (
                    hotkey::TOGGLE_BUFFER,
                    keys.toggle_buffer.clone(),
                    toggle_buffer,
                ),
                (
                    hotkey::TOGGLE_RECORDING,
                    keys.toggle_recording.clone(),
                    toggle_recording,
                ),
                (hotkey::SAVE_LAST, keys.save_last.clone(), save_last),
                (hotkey::MARKER, keys.marker.clone(), marker),
            ],
            keys.evdev,
            Arc::clone(&daemon.hotkey),
            daemon.hotkey_configure.clone(),
        );
        tray::spawn(daemon);
    }
    serve(listener, daemon);
    if let Some(t) = controller {
        let _ = t.join();
    }
    daemon.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyxov_encode::{EncodedPacket, ReplayBuffer};

    fn handle(packets: usize) -> BufferHandle {
        let buffer = Arc::new(ReplayBuffer::new(10, 0));
        for i in 0..packets {
            buffer.push(EncodedPacket {
                stream_index: 0,
                data: Arc::from(vec![0u8; 4]),
                pts: i as i64 * 33_000,
                dts: i as i64 * 33_000,
                duration: 33_000,
                keyframe: true,
            });
        }
        BufferHandle::new(buffer, Vec::new())
    }

    #[test]
    fn empty_live_buffer_falls_back_to_retained() {
        let (live, old) = (handle(0), handle(3));
        let (snap, _) = first_snapshot(Some(&live), Some(&old), None).expect("retained is used");
        assert_eq!(snap.packets.len(), 3);
        assert!(first_snapshot(Some(&live), None, None).is_none());
        assert!(first_snapshot(None, None, None).is_none());
    }

    #[test]
    fn live_buffer_wins_over_retained() {
        let (live, old) = (handle(2), handle(3));
        let (snap, _) = first_snapshot(Some(&live), Some(&old), None).unwrap();
        assert_eq!(snap.packets.len(), 2);
    }

    #[test]
    fn retain_skips_an_empty_buffer() {
        let (mut inner, now) = (Inner::default(), Instant::now());
        inner.retain(&handle(3), now, AGE);
        inner.retain(&handle(0), now, AGE);
        assert!(inner.retained.is_some_and(|r| r.handle.has_output()));
    }

    const AGE: Duration = Duration::from_secs(30);

    /// A buffer of `secs` seconds (one packet each second).
    fn handle_secs(secs: usize) -> BufferHandle {
        let buffer = Arc::new(ReplayBuffer::new(10, 0));
        for i in 0..secs {
            buffer.push(EncodedPacket {
                stream_index: 0,
                data: Arc::from(vec![0u8; 4]),
                pts: i as i64 * 1_000_000,
                dts: i as i64 * 1_000_000,
                duration: 1_000_000,
                keyframe: true,
            });
        }
        BufferHandle::new(buffer, Vec::new())
    }

    #[test]
    fn short_run_does_not_replace_a_longer_retained_buffer() {
        let (mut inner, now) = (Inner::default(), Instant::now());
        inner.retain(&handle_secs(8), now, AGE);
        inner.retain(&handle_secs(1), now, AGE);
        assert_eq!(inner.retained.as_ref().unwrap().handle.seconds(), 8);
        inner.retain(&handle_secs(9), now, AGE);
        assert_eq!(inner.retained.as_ref().unwrap().handle.seconds(), 9);
    }

    #[test]
    fn stale_retained_is_replaced_and_not_served() {
        let (mut inner, t0) = (Inner::default(), Instant::now());
        inner.retain(&handle_secs(8), t0, AGE);
        assert!(inner.fresh_retained(t0 + AGE, AGE).is_some());
        let late = t0 + AGE + Duration::from_secs(1);
        assert!(inner.fresh_retained(late, AGE).is_none());
        inner.retain(&handle_secs(1), late, AGE);
        let r = inner.fresh_retained(late, AGE).expect("replaced");
        assert_eq!(r.seconds(), 1);
    }

    #[test]
    fn a_pause_drops_the_kept_buffer_once_it_is_too_old() {
        let d = synthetic_daemon(Config::default());
        d.set_paused(true);
        let h = handle_secs(2);
        let buffer = Arc::downgrade(&h.buffer);
        lock(&d.inner).retain(&h, Instant::now(), d.max_age());
        drop(h);
        d.reconcile();
        assert!(buffer.upgrade().is_some(), "a clip can still use it");
        let old = Instant::now().checked_sub(d.max_age() + Duration::from_secs(1));
        lock(&d.inner).retained.as_mut().unwrap().at = old.unwrap();
        d.reconcile();
        assert!(buffer.upgrade().is_none());
    }

    #[test]
    fn start_is_good_only_after_the_proven_seconds() {
        let mut inner = Inner::default();
        inner.retain(&handle_secs(8), Instant::now(), AGE);
        let t = Instant::now();
        inner.backoff.fail(t);
        // One packet (0 s) or too few seconds: backoff and buffer stay.
        inner.settle_live(Some(0), 5);
        inner.settle_live(Some(4), 5);
        inner.settle_live(None, 5);
        assert!(inner.retained.is_some());
        assert!(!inner.backoff.ready(t));
        inner.settle_live(Some(5), 5);
        assert!(inner.retained.is_none());
        assert!(inner.backoff.ready(t));
    }

    fn test_daemon(stop: Arc<AtomicBool>) -> Arc<Daemon> {
        let opts = Options {
            config: Config::default(),
            synthetic: Some(SyntheticVideo::default()),
            buffer_seconds: Some(5),
            desktop: false,
            job_exe: None,
        };
        Daemon::new(&opts, stop)
    }

    fn synthetic_daemon(config: Config) -> Arc<Daemon> {
        let opts = Options {
            config,
            synthetic: Some(SyntheticVideo::default()),
            buffer_seconds: Some(5),
            desktop: false,
            job_exe: None,
        };
        Daemon::new(&opts, Arc::new(AtomicBool::new(false)))
    }

    /// A daemon whose every start fails: no encoder has this codec.
    fn failing_daemon() -> Arc<Daemon> {
        synthetic_daemon(Config {
            encode: EncodeOverrides {
                codec: Some("none".into()),
                ..EncodeOverrides::default()
            },
            ..Config::default()
        })
    }

    /// `n` reconciles, each with its retry due.
    fn reconcile_due(d: &Daemon, n: usize) {
        for _ in 0..n {
            d.reconcile();
            lock(&d.inner).backoff.skip_wait();
        }
    }

    #[test]
    fn a_lasting_failure_warns_once_per_incident() {
        let d = failing_daemon();
        reconcile_due(&d, 4);
        assert!(lock(&d.warned).is_empty(), "a short failure is silent");
        reconcile_due(&d, 6);
        {
            let w = lock(&d.warned);
            assert_eq!(w.len(), 1, "{w:?}");
            assert_eq!(w[0].0, "Capture stopped");
            assert!(w[0].1.starts_with("Nothing is being recorded. "), "{w:?}");
            assert!(w[0].1.contains('\n'), "no reason: {w:?}");
        }
        // The user resumes and it still fails: a new incident.
        d.set_paused(false);
        reconcile_due(&d, 6);
        assert_eq!(lock(&d.warned).len(), 2);
        assert_eq!(d.chimes.load(Ordering::Relaxed), 0, "nothing ran yet");
        // It ran and stops: now with the sound.
        lock(&d.inner).settle_live(Some(10), 10);
        reconcile_due(&d, 6);
        assert_eq!(lock(&d.warned).len(), 3);
        assert_eq!(d.chimes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_recovery_or_a_stop_keeps_failures_silent() {
        let d = failing_daemon();
        reconcile_due(&d, 4);
        // The buffer came back for the proven seconds.
        lock(&d.inner).settle_live(Some(10), 10);
        reconcile_due(&d, 4);
        d.request_stop();
        lock(&d.inner).backoff.fail(Instant::now());
        d.warn_failing(&lock(&d.inner), None);
        assert!(lock(&d.warned).is_empty());
    }

    #[test]
    fn a_halt_warns_once_after_the_grace() {
        let d = synthetic_daemon(Config::default());
        let past = Instant::now().checked_sub(HALT_GRACE).unwrap();
        lock(&d.inner).halt(Instant::now());
        d.reconcile();
        assert!(lock(&d.warned).is_empty(), "inside the grace");
        lock(&d.inner).halt(past);
        d.reconcile();
        d.reconcile();
        let w = std::mem::take(&mut *lock(&d.warned));
        let body = "The screen share was cancelled. Start recording to pick a screen.";
        assert_eq!(w, [("Capture stopped", body.to_string())]);
        // Suspended: it waits for the wake.
        lock(&d.inner).halt(past);
        d.set_sleeping(true);
        d.reconcile();
        assert!(lock(&d.warned).is_empty());
        d.set_sleeping(false);
        d.reconcile();
        assert_eq!(lock(&d.warned).len(), 1);
    }

    #[test]
    fn a_halt_stays_silent_after_a_pause_or_at_the_exit() {
        let past = Instant::now().checked_sub(HALT_GRACE).unwrap();
        let d = synthetic_daemon(Config::default());
        lock(&d.inner).halt(past);
        d.set_paused(true);
        d.reconcile();
        assert!(lock(&d.warned).is_empty());
        let d = synthetic_daemon(Config::default());
        lock(&d.inner).halt(past);
        d.shutdown();
        assert!(lock(&d.warned).is_empty());
    }

    #[test]
    fn a_config_without_a_pipeline_warns_once() {
        let mut d = Arc::into_inner(synthetic_daemon(Config::default())).unwrap();
        d.spec = Err("no profile \"x\"".into());
        d.reconcile();
        d.reconcile();
        let body = "Nothing is being recorded until this is fixed: no profile \"x\"";
        assert_eq!(*lock(&d.warned), [("Capture stopped", body.to_string())]);
    }

    #[test]
    fn a_recording_that_cannot_write_warns_once_with_the_reason() {
        let tmp = tempfile::tempdir().unwrap();
        // A file where the clip folder should go.
        let dir = tmp.path().join("clips");
        std::fs::write(&dir, b"x").unwrap();
        let d = synthetic_daemon(Config {
            save_dir: dir.clone(),
            ..Config::default()
        });
        d.start_recording().unwrap();
        d.reconcile();
        let end = Instant::now() + Duration::from_secs(20);
        while d.recording() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!d.recording());
        d.shutdown();
        let w = lock(&d.warned);
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0].0, "Recording stopped");
        let reason = format!("cannot create {}", dir.display());
        assert!(w[0].1.starts_with(&reason), "{w:?}");
    }

    #[test]
    fn a_normal_recording_end_is_silent() {
        let tmp = tempfile::tempdir().unwrap();
        let d = synthetic_daemon(Config {
            save_dir: tmp.path().to_path_buf(),
            ..Config::default()
        });
        d.start_recording().unwrap();
        d.reconcile();
        let end = Instant::now() + Duration::from_secs(20);
        while d.status().recording_path.is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(d.status().recording_path.is_some());
        d.stop_recording();
        d.shutdown();
        assert!(lock(&d.warned).is_empty(), "{:?}", lock(&d.warned));
    }

    #[test]
    fn a_new_recording_waits_for_the_end_of_the_old_one() {
        let tmp = tempfile::tempdir().unwrap();
        let d = synthetic_daemon(Config {
            save_dir: tmp.path().to_path_buf(),
            ..Config::default()
        });
        let path_other_than = |old: Option<PathBuf>| {
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let now = d.status().recording_path;
                if now.is_some() && now != old {
                    return now;
                }
                assert!(Instant::now() < end, "no new file");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        d.start_recording().unwrap();
        d.reconcile();
        let first = path_other_than(None);
        std::thread::scope(|s| {
            s.spawn(|| d.stop_recording());
            std::thread::sleep(Duration::from_millis(20));
            d.start_recording().unwrap();
        });
        let second = path_other_than(first);
        // Longer than the end of the old one can take.
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(d.status().recording_path, second, "one file, not split");
        assert!(d.recording());
        d.shutdown();
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 2);
    }

    #[test]
    fn low_disk_warns_once_until_there_was_space_again() {
        let d = synthetic_daemon(Config {
            save_dir: "/clips".into(),
            ..Config::default()
        });
        let warned = || lock(&d.warned).len();
        d.check_disk(LOW_DISK);
        assert_eq!(warned(), 0, "the limit itself is enough");
        d.check_disk(LOW_DISK - 1);
        d.check_disk(0);
        assert_eq!(warned(), 1);
        d.check_disk(LOW_DISK);
        d.check_disk(1);
        assert_eq!(warned(), 2);
        let (title, body) = lock(&d.warned)[0].clone();
        assert_eq!(title, "Low disk space");
        assert!(
            body.starts_with("Less than 2 GB free in /clips. "),
            "{body}"
        );
    }

    #[test]
    fn cpu_profile_is_light_h264() {
        let p = cpu_profile();
        assert_eq!(p.architecture.generation, "cpu");
        assert_eq!((p.recommended.fps, p.recommended.b_frames), (30, 0));
    }

    #[test]
    fn info_reports_the_dev_profile_and_the_overrides() {
        let fps = SyntheticVideo::default().fps;
        let config = Config {
            encode: EncodeOverrides {
                quality: Some(19),
                fps: Some(24),
                ..EncodeOverrides::default()
            },
            ..Config::default()
        };
        let d = synthetic_daemon(config);
        let Response::Info(info) = d.handle_request(&Request::Info) else {
            panic!("no info");
        };
        assert_eq!(
            (info.gpu, info.vendor, info.profile_error),
            (None, None, None)
        );
        assert_eq!(info.recommended, Some(dev_profile(fps)));
        let active = info.active.unwrap().recommended;
        assert_eq!((active.cqp_value, active.fps), (Some(19), 24));
        assert_eq!(info.hotkey, HotkeyInfo::default());
        // No overrides: active is the dev profile.
        let d = synthetic_daemon(Config::default());
        let Response::Info(info) = d.handle_request(&Request::Info) else {
            panic!("no info");
        };
        assert_eq!(info.active, info.recommended);
    }

    #[test]
    fn cue_preview_answers_at_once_and_save_cue_off_mutes() {
        let d = synthetic_daemon(Config::default());
        assert_eq!(d.cue_sound(), CueSound::Chime);
        let r = d.handle_request(&Request::PreviewCue(CueSound::Off));
        assert_eq!(r, Response::Ok);
        let d = synthetic_daemon(Config {
            save_cue: false,
            cue_sound: CueSound::Retro,
            ..Config::default()
        });
        assert_eq!(d.cue_sound(), CueSound::Off);
    }

    #[test]
    fn only_the_keys_give_a_key_sound_and_the_switch_mutes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let config = Config {
            save_dir: tmp.path().to_path_buf(),
            ..Config::default()
        };
        let d = synthetic_daemon(config.clone());
        let heard = || std::mem::take(&mut *lock(&d.key_cues));
        // No recording runs: no sound.
        d.marker_key();
        assert_eq!(heard(), []);
        d.pause_key();
        d.pause_key();
        assert_eq!(heard(), [KeyCue::Pause, KeyCue::Resume]);
        d.record_key();
        d.record_key();
        assert_eq!(heard(), [KeyCue::RecordStart, KeyCue::RecordStop]);
        // The tray, the UI and the CLI.
        d.toggle_paused();
        d.handle_request(&Request::Toggle);
        d.handle_request(&Request::Record(RecordAction::Toggle));
        d.handle_request(&Request::Record(RecordAction::Stop));
        assert_eq!(heard(), []);
        let off = Config {
            key_cue: false,
            ..config
        };
        d.handle_request(&Request::SetLive(off.live()));
        d.pause_key();
        d.record_key();
        d.record_key();
        assert_eq!(heard(), []);
        // A start that fails warns and gives no start sound.
        d.handle_request(&Request::SetLive(Config::default().live()));
        d.request_stop();
        d.record_key();
        assert_eq!(heard(), []);
        assert_eq!(lock(&d.warned)[0].0, "Recording did not start");
        d.shutdown();
    }

    #[test]
    fn the_warnings_switch_mutes_each_warning_and_the_clip_switch_does_not() {
        let d = synthetic_daemon(Config::default());
        let set = |notify, notify_warnings| {
            let c = Config {
                notify,
                notify_warnings,
                ..Config::default()
            };
            d.handle_request(&Request::SetLive(c.live()));
        };
        let warn_all = || {
            d.cue_error("disk full");
            d.warn_not_recording("no screen".into());
            d.low_disk.store(false, Ordering::Relaxed);
            d.check_disk(0);
            std::mem::take(&mut *lock(&d.warned)).len()
        };
        set(false, true);
        assert_eq!(warn_all(), 3);
        set(true, false);
        assert_eq!(warn_all(), 0);
    }

    #[test]
    fn set_live_changes_the_save_sound_and_folder() {
        let d = synthetic_daemon(Config::default());
        let live = Config {
            save_cue: false,
            save_dir: "/live/clips".into(),
            ..Config::default()
        };
        assert_eq!(
            d.handle_request(&Request::SetLive(live.live())),
            Response::Ok
        );
        assert_eq!(d.cue_sound(), CueSound::Off);
        assert_eq!(d.save_dir(), PathBuf::from("/live/clips"));
        assert!(!d.restart_requested());
    }

    #[test]
    fn a_recording_needs_no_app_of_the_list() {
        let tmp = tempfile::tempdir().unwrap();
        let d = synthetic_daemon(Config {
            capture: CaptureMode::Allowlist { apps: Vec::new() },
            save_dir: tmp.path().to_path_buf(),
            ..Config::default()
        });
        assert!(!d.should_run());
        d.start_recording().unwrap();
        assert!(d.should_run());
        d.stop_recording();
        assert!(!d.should_run());
    }

    #[test]
    fn a_locked_session_pauses_only_what_it_may() {
        let inner = || Inner {
            wanted: true,
            ..Inner::default()
        };
        let locked = Inner {
            away: session::SESSION,
            ..inner()
        };
        assert!(inner().wants_pipeline(true, false));
        assert!(!locked.wants_pipeline(true, false));
        // The switch is off, or a recording runs.
        assert!(locked.wants_pipeline(false, false));
        assert!(locked.wants_pipeline(true, true));
        // Every other reason to stop stays one after the unlock.
        for g in [
            Inner {
                paused: true,
                ..inner()
            },
            Inner {
                halted: true,
                ..inner()
            },
            Inner {
                sleeping: true,
                ..inner()
            },
            Inner::default(),
        ] {
            assert!(!g.wants_pipeline(true, false) && !g.wants_pipeline(false, false));
        }
    }

    #[test]
    fn lock_and_unlock_follow_the_setting_the_user_and_the_recording() {
        let on = Config {
            pause_when_locked: true,
            ..Config::default()
        };
        let off = Config {
            pause_when_locked: false,
            ..Config::default()
        };
        let set = |d: &Daemon, c: &Config| d.handle_request(&Request::SetLive(c.live()));
        let (lock_it, unlock) = (
            |d: &Daemon| d.set_away(session::SESSION, true),
            |d: &Daemon| d.set_away(session::SESSION, false),
        );
        // Switched off: a lock changes nothing.
        let d = synthetic_daemon(off.clone());
        lock_it(&d);
        assert!(d.should_run() && !d.status().paused);
        // Switched on while locked, then off again.
        set(&d, &on);
        assert!(!d.should_run() && d.status().paused);
        set(&d, &off);
        assert!(d.should_run() && !d.status().paused);

        // Lock, unlock: it resumes by itself.
        let d = synthetic_daemon(on.clone());
        lock_it(&d);
        assert!(!d.should_run() && d.status().paused);
        // Both sources must report the user back.
        d.set_away(session::SCREEN_SAVER, true);
        unlock(&d);
        assert!(!d.should_run());
        d.set_away(session::SCREEN_SAVER, false);
        assert!(d.should_run() && !d.status().paused);

        // Paused by hand, before or during the lock: it stays paused.
        d.set_paused(true);
        lock_it(&d);
        unlock(&d);
        assert!(!d.should_run() && d.status().paused);
        d.set_paused(false);
        lock_it(&d);
        d.set_paused(true);
        unlock(&d);
        assert!(!d.should_run());
        // Resumed by hand during the lock: it runs, also after the unlock.
        d.set_paused(false);
        lock_it(&d);
        d.toggle_paused();
        assert!(d.should_run());
        unlock(&d);
        assert!(d.should_run());
    }

    /// GNOME ends the screen share when it locks.
    #[test]
    fn a_share_that_the_lock_ended_comes_back_after_it() {
        let halted = |d: &Daemon| lock(&d.inner).halted;
        let end_share = |d: &Daemon, ago: Duration| {
            let at = Instant::now().checked_sub(ago).unwrap();
            let mut g = lock(&d.inner);
            g.halt(at);
            g.share_ended = Some(at);
            g.check_lock_halt(at);
        };
        for lock_first in [false, true] {
            // The setting is off: the unlock helps anyway.
            let d = synthetic_daemon(Config::default());
            if lock_first {
                d.set_away(session::SESSION, true);
                end_share(&d, Duration::ZERO);
            } else {
                end_share(&d, Duration::from_millis(500));
                d.set_away(session::SESSION, true);
            }
            assert!(halted(&d) && lock(&d.inner).halt_notice.is_none());
            // The other source has its own idea of the lock.
            d.set_away(session::SCREEN_SAVER, true);
            d.set_away(session::SESSION, false);
            assert!(halted(&d));
            d.set_away(session::SCREEN_SAVER, false);
            assert!(!halted(&d) && d.should_run());
        }
        // The user stopped it, and locked later.
        let d = synthetic_daemon(Config::default());
        end_share(&d, LOCK_GRACE * 2);
        d.set_away(session::SESSION, true);
        d.set_away(session::SESSION, false);
        assert!(halted(&d) && lock(&d.inner).halt_notice.is_some());
        // A pause by hand during the lock stays.
        let d = synthetic_daemon(Config::default());
        end_share(&d, Duration::ZERO);
        d.set_away(session::SESSION, true);
        d.set_paused(true);
        d.set_away(session::SESSION, false);
        assert!(!d.should_run());
    }

    /// logind also signals other changes of a session that stays locked.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_resume_by_hand_wins_until_the_source_reports_a_new_lock() {
        let d = synthetic_daemon(Config {
            pause_when_locked: true,
            ..Config::default()
        });
        for source in [session::SESSION, session::SCREEN_SAVER] {
            let mut last = None;
            let mut report = |away| assert!(session::report_change(&d.me, source, &mut last, away));
            report(true);
            assert!(!d.should_run());
            d.set_paused(false);
            report(true);
            assert!(d.should_run());
            report(false);
            report(true);
            assert!(!d.should_run());
            report(false);
            assert!(d.should_run());
        }
    }

    #[test]
    fn a_lock_pauses_only_after_the_recording() {
        let tmp = tempfile::tempdir().unwrap();
        let d = synthetic_daemon(Config {
            save_dir: tmp.path().to_path_buf(),
            pause_when_locked: true,
            ..Config::default()
        });
        d.start_recording().unwrap();
        d.set_away(session::SESSION, true);
        assert!(d.should_run() && !d.status().paused);
        d.stop_recording();
        assert!(!d.should_run() && d.status().paused);
        // One that starts while locked gets its capture.
        d.start_recording().unwrap();
        assert!(d.should_run());
        d.shutdown();
    }

    #[test]
    fn restart_sets_the_flags() {
        let d = synthetic_daemon(Config::default());
        assert!(!d.restart_requested() && !d.stop_flag().load(Ordering::Relaxed));
        assert_eq!(d.handle_request(&Request::Restart), Response::Ok);
        assert!(d.restart_requested() && d.stop_flag().load(Ordering::Relaxed));
    }

    #[test]
    fn overrides_apply_before_the_b_frame_clamp() {
        let over = EncodeOverrides {
            b_frames: Some(4),
            ..EncodeOverrides::default()
        };
        let caps = |max_bframes| EncoderCaps {
            h264: true,
            hevc: true,
            av1: true,
            max_bframes,
        };
        let p = finalize_profile(dev_profile(60), &over, Some(&caps(2)));
        assert_eq!(p.recommended.b_frames, 2);
        let p = finalize_profile(dev_profile(60), &over, Some(&caps(8)));
        assert_eq!(p.recommended.b_frames, 4);
        // A profile with B-frames and a limit of 0: the clamp wins.
        let p = finalize_profile(dev_profile(60), &over, Some(&caps(0)));
        assert_eq!(p.recommended.b_frames, 0);
        let p = finalize_profile(dev_profile(60), &over, None);
        assert_eq!(p.recommended.b_frames, 4);
    }

    #[test]
    fn a_gpu_with_only_av1_records_av1() {
        let set = ProfileSet::builtin();
        let rdna4 = set.resolve(nyxov_core::Vendor::Amd, "rdna4", None).unwrap();
        let mut caps = EncoderCaps {
            h264: false,
            hevc: false,
            av1: true,
            max_bframes: u32::MAX,
        };
        let codec = |over: &EncodeOverrides, caps: &EncoderCaps| {
            finalize_profile(rdna4.clone(), over, Some(caps))
                .recommended
                .codec
        };
        let none = EncodeOverrides::default();
        let hevc = EncodeOverrides {
            codec: Some("hevc".into()),
            ..EncodeOverrides::default()
        };
        assert_eq!(codec(&none, &caps), "av1");
        assert_eq!(codec(&hevc, &caps), "av1");
        caps.hevc = true;
        assert_eq!(codec(&none, &caps), "hevc");
    }

    #[test]
    fn no_new_job_after_stop_and_shutdown_waits_for_jobs() {
        let d = test_daemon(Arc::new(AtomicBool::new(false)));
        let job = d.begin_job().expect("job");
        d.request_stop();
        assert!(d.begin_job().is_none());
        let d2 = Arc::clone(&d);
        let waiter = std::thread::spawn(move || d2.wait_jobs());
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiter.is_finished());
        drop(job);
        waiter.join().unwrap();
    }

    #[test]
    fn a_cancelled_start_is_joined_before_the_return() {
        use std::sync::atomic::AtomicUsize;
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        let keep = Arc::new(AtomicBool::new(true));
        let k = Arc::clone(&keep);
        let flip = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            k.store(false, Ordering::Relaxed);
        });
        let started = Instant::now();
        let r = run_start(
            |cancel: &Cancel| {
                RUNNING.fetch_add(1, Ordering::SeqCst);
                // A portal dialog: it waits until the cancel.
                while !cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                // The session close takes some time.
                std::thread::sleep(Duration::from_millis(200));
                RUNNING.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            },
            || keep.load(Ordering::Relaxed),
        );
        flip.join().unwrap();
        assert!(r.is_none());
        // The helper ended before the return: nothing runs beside a next
        // start.
        assert_eq!(RUNNING.load(Ordering::SeqCst), 0);
        assert!(started.elapsed() >= Duration::from_millis(500));
        // A start that ends while wanted gives its result.
        let r = run_start(
            |_: &Cancel| Err::<(), _>(StartError::Failed("x".into())),
            || true,
        );
        assert_eq!(r, Some(Err(StartError::Failed("x".into()))));
    }

    #[test]
    fn resume_returns_before_the_start() {
        let d = synthetic_daemon(Config {
            capture: CaptureMode::Manual,
            ..Config::default()
        });
        assert_eq!(d.handle_request(&Request::Resume), Response::Ok);
        // No controller runs here: the resume only woke it.
        let s = d.status();
        assert!(!s.paused && !s.buffering, "{s:?}");
        assert!(*lock(&d.wake));
    }

    #[test]
    fn a_second_instance_lock_fails_until_the_first_ends() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("run").join("daemon.sock");
        let first = ipc::lock_instance(&sock).unwrap();
        let err = ipc::lock_instance(&sock).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        drop(first);
        ipc::lock_instance(&sock).unwrap();
    }

    #[test]
    fn an_idle_client_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("idle.sock");
        let listener = bind(&sock).unwrap();
        let d = synthetic_daemon(Config::default());
        let mut client = IpcStream::connect(&sock).unwrap();
        let server = listener.accept().unwrap();
        let started = Instant::now();
        let t = std::thread::spawn(move || serve_client(server, &d, Duration::from_millis(200)));
        t.join().unwrap().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        // The daemon closed its end.
        let mut buf = [0u8; 1];
        assert_eq!(std::io::Read::read(&mut client, &mut buf).unwrap(), 0);
    }

    #[test]
    fn shrunk_paths_are_unique() {
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("a.mkv");
        let a = reserve_shrunk_path(&input, 10, "mp4").unwrap();
        let b = reserve_shrunk_path(&input, 10, "mp4").unwrap();
        let w = reserve_shrunk_path(&input, 10, "webm").unwrap();
        assert_eq!(a.file_name().unwrap(), "a_10mb.mp4");
        assert_eq!(b.file_name().unwrap(), "a_10mb_2.mp4");
        assert_eq!(w.file_name().unwrap(), "a_10mb.webm");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_exe_prefers_on_disk_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("nyxov-daemon");
        std::fs::write(&bin, b"new").unwrap();
        assert_eq!(resolve_exe(Some(&bin)), bin);

        let deleted = PathBuf::from(format!("{} (deleted)", bin.display()));
        assert_eq!(resolve_exe(Some(&deleted)), bin);

        let missing = tmp.path().join("gone (deleted)");
        assert_eq!(resolve_exe(Some(&missing)), PathBuf::from(SELF_EXE));
        assert_eq!(resolve_exe(None), PathBuf::from(SELF_EXE));
    }

    #[test]
    fn shutdown_and_restart_reply_before_serve_exits() {
        let tmp = tempfile::tempdir().unwrap();
        for (i, req) in [Request::Shutdown, Request::Restart]
            .into_iter()
            .cycle()
            .take(10)
            .enumerate()
        {
            let sock = tmp.path().join(format!("s{i}.sock"));
            let listener = bind(&sock).unwrap();
            let d = synthetic_daemon(Config {
                capture: CaptureMode::Manual,
                ..Config::default()
            });
            let server = {
                let d = Arc::clone(&d);
                std::thread::spawn(move || serve(&listener, &d))
            };
            let mut client = IpcStream::connect(&sock).unwrap();
            ipc::write_frame(&mut client, &req).unwrap();
            let resp: Response = ipc::read_frame(&mut client).unwrap();
            assert_eq!(resp, Response::Ok);
            server.join().unwrap();
            assert_eq!(d.restart_requested(), matches!(req, Request::Restart));
        }
    }

    #[test]
    fn refresh_retained_extends_freshness_after_stop() {
        let buf = Arc::new(nyxov_encode::ReplayBuffer::new(3, 0));
        buf.push(nyxov_encode::EncodedPacket {
            stream_index: 0,
            pts: 0,
            dts: 0,
            duration: 1_000_000,
            keyframe: true,
            data: vec![1u8; 8].into(),
        });
        let handle = BufferHandle::new(buf, vec![None]);
        let t0 = Instant::now();
        let max_age = Duration::from_secs(3);
        let mut inner = Inner::default();
        inner.retain(&handle, t0, max_age);
        assert!(
            inner
                .fresh_retained(t0 + Duration::from_secs(4), max_age)
                .is_none()
        );
        inner.refresh_retained(&handle, t0 + Duration::from_secs(4));
        assert!(
            inner
                .fresh_retained(t0 + Duration::from_secs(5), max_age)
                .is_some()
        );
    }

    #[test]
    fn status_clamps_buffer_seconds_to_target() {
        let d = synthetic_daemon(Config::default());
        let h = handle_secs(8);
        assert_eq!(h.seconds(), 8);
        lock(&d.inner).retain(&h, Instant::now(), Duration::from_secs(30));
        // synthetic_daemon configures buffer_seconds = 5, so 8s is clamped to 5s.
        assert_eq!(d.status().retained_seconds, 5);
    }

    /// Hotkey threads keep the daemon alive to the end of the process, so
    /// the files of a disk buffer go only if the shutdown drops it.
    #[test]
    fn shutdown_drops_the_kept_buffer() {
        let d = synthetic_daemon(Config::default());
        let h = handle_secs(2);
        lock(&d.inner).retain(&h, Instant::now(), Duration::from_secs(30));
        let buffer = Arc::downgrade(&h.buffer);
        drop(h);
        assert!(buffer.upgrade().is_some());
        d.shutdown();
        assert!(buffer.upgrade().is_none());
    }
}
