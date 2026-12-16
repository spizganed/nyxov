//! Windows WASAPI audio capture.
//!
//! - When `rules.split` is `false` (or when Windows Process Loopback is
//!   unavailable), captures the default render endpoint via system WASAPI
//!   loopback as [`Track::Desktop`] plus the default microphone as
//!   [`Track::Mic`].
//! - When `rules.split` is `true` on Windows 10 20348+ / Windows 11, discovers
//!   audio sessions via `IAudioSessionManager2` / `IAudioSessionEnumerator` +
//!   Toolhelp process names (no `OpenProcess`, no DLL injection) and captures
//!   each routed app with WASAPI Process Loopback
//!   (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`), dynamically adding new apps
//!   that start playing mid-clip.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, AudioSessionStateExpired,
    DEVICE_STATE_ACTIVE, EDataFlow, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioSessionControl, IAudioSessionControl2,
    IAudioSessionEnumerator, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::STGM_READ;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, IUnknown, Interface, PWSTR, Ref, Result as WinResult, implement};

use crate::graph::{NodeInfo, NodeKind};
use crate::mixer::{CHANNELS, SAMPLE_RATE};
use crate::monotonic_ns;
use crate::rules::{RoutingRules, Track, classify};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const DESKTOP_NODE_ID: u32 = 1;
const MIC_NODE_ID: u32 = 2;
/// Interval between `IAudioSessionEnumerator` rescans to pick up apps that
/// start playing audio mid-clip.
const SESSION_RESCAN_INTERVAL: Duration = Duration::from_millis(500);
/// Interval between checks of the default render and capture devices.
const DEVICE_CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// Delay before a pid whose process loopback failed is tried again.
const ACTIVATION_RETRY: Duration = Duration::from_secs(10);
/// Amplitude threshold below which a per-app packet is treated as silence.
const SILENCE_EPS: f32 = 1e-6;

/// Samples of one captured stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    /// Source id for the mixer (`1` = desktop loopback, `2` = microphone,
    /// `0x8000_0000 | pid` = per-app process loopback).
    pub node_id: u32,
    pub track: Track,
    /// Time of the first frame on the shared monotonic clock.
    pub pts_ns: i64,
    /// Interleaved F32 stereo at 48 kHz.
    pub samples: Vec<f32>,
}

/// Audio capture error.
#[derive(Debug)]
pub enum AudioError {
    Wasapi(String),
    /// The capture thread stopped before it was ready.
    Thread,
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wasapi(m) => write!(f, "WASAPI: {m}"),
            Self::Thread => write!(f, "audio capture thread stopped"),
        }
    }
}

impl std::error::Error for AudioError {}

/// Running WASAPI audio capture. Drop or `stop` ends it.
pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    rules: Arc<Mutex<RoutingRules>>,
    rules_dirty: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    nodes: Arc<Mutex<Vec<NodeInfo>>>,
}

impl AudioCapture {
    pub fn start(rules: RoutingRules, chunks: SyncSender<AudioChunk>) -> Result<Self, AudioError> {
        let stop = Arc::new(AtomicBool::new(false));
        let shared_rules = Arc::new(Mutex::new(rules));
        let rules_dirty = Arc::new(AtomicBool::new(true));
        let nodes = Arc::new(Mutex::new(Vec::new()));

        let stop_bg = Arc::clone(&stop);
        let rules_bg = Arc::clone(&shared_rules);
        let dirty_bg = Arc::clone(&rules_dirty);
        let nodes_bg = Arc::clone(&nodes);
        let thread = thread::Builder::new()
            .name("revry-wasapi".into())
            .spawn(move || {
                if let Err(e) = run_wasapi(stop_bg, rules_bg, dirty_bg, nodes_bg, chunks) {
                    log::error!("WASAPI capture stopped: {e}");
                }
            })
            .map_err(|_| AudioError::Thread)?;

        Ok(Self {
            stop,
            rules: shared_rules,
            rules_dirty,
            thread: Some(thread),
            nodes,
        })
    }

    pub fn set_focus(&self, _app: Option<String>) {}

    pub fn set_rules(&self, rules: RoutingRules) {
        if let Ok(mut g) = self.rules.lock() {
            *g = rules;
            self.rules_dirty.store(true, Ordering::Release);
        }
    }

    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub fn nodes(&self) -> Vec<NodeInfo> {
        self.nodes.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationHandler {
    tx: Mutex<Option<mpsc::SyncSender<()>>>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        _activateoperation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> WinResult<()> {
        if let Ok(mut guard) = self.tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
        Ok(())
    }
}

fn stereo_f32_format() -> WAVEFORMATEX {
    let channels = CHANNELS as u16;
    let bits = 32u16;
    let block_align = channels * (bits / 8);
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: channels,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(block_align),
        nBlockAlign: block_align,
        wBitsPerSample: bits,
        cbSize: 0,
    }
}

fn activate_process_loopback_client(pid: u32) -> Result<IAudioClient, AudioError> {
    // On the heap: after a timeout the async activation may still read
    // `params` and `prop`, so they are leaked then instead of freed.
    let params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    });

    // Wrap `PROPVARIANT` in `ManuallyDrop` so `Drop` does not call
    // `PropVariantClear` -> `CoTaskMemFree` on `params`, which we own.
    let prop = Box::new(ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&*params as *const AUDIOCLIENT_ACTIVATION_PARAMS)
                            .cast_mut()
                            .cast::<u8>(),
                    },
                },
            }),
        },
    }));

    let (tx, rx) = mpsc::sync_channel::<()>(1);
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
        tx: Mutex::new(Some(tx)),
    }
    .into();

    let op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&**prop as *const PROPVARIANT),
            &handler,
        )
    }
    .map_err(|e| AudioError::Wasapi(format!("ActivateAudioInterfaceAsync(pid={pid}): {e}")))?;

    if rx.recv_timeout(Duration::from_secs(2)).is_err() {
        std::mem::forget(params);
        std::mem::forget(prop);
        return Err(AudioError::Wasapi(format!(
            "ActivateAudioInterfaceAsync(pid={pid}) timed out"
        )));
    }

    let mut hr = HRESULT(0);
    let mut unk: Option<IUnknown> = None;
    unsafe { op.GetActivateResult(&mut hr, &mut unk) }
        .map_err(|e| AudioError::Wasapi(format!("GetActivateResult(pid={pid}): {e}")))?;
    hr.ok().map_err(|e| {
        AudioError::Wasapi(format!(
            "process loopback activation failed(pid={pid}): {e}"
        ))
    })?;

    let unk = unk.ok_or_else(|| {
        AudioError::Wasapi(format!(
            "GetActivateResult(pid={pid}) returned null interface"
        ))
    })?;
    unk.cast::<IAudioClient>()
        .map_err(|e| AudioError::Wasapi(format!("cast IAudioClient(pid={pid}): {e}")))
}

#[derive(Clone, PartialEq, Eq)]
enum DrainStatus {
    Idle,
    Active,
    Disconnected,
    /// The stream is broken (e.g. `AUDCLNT_E_DEVICE_INVALIDATED`).
    Failed(String),
}

struct WasapiStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    node_id: u32,
}

impl WasapiStream {
    fn open_endpoint(
        enumerator: &IMMDeviceEnumerator,
        loopback: bool,
        node_id: u32,
    ) -> Result<Self, AudioError> {
        let flow = if loopback { eRender } else { eCapture };
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
            .map_err(|e| AudioError::Wasapi(format!("GetDefaultAudioEndpoint: {e}")))?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| AudioError::Wasapi(format!("Activate IAudioClient: {e}")))?;

        let mut flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if loopback {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        Self::init_client(client, flags, node_id)
    }

    fn open_process_loopback(pid: u32, node_id: u32) -> Result<Self, AudioError> {
        let client = activate_process_loopback_client(pid)?;
        let fmt = stereo_f32_format();
        let buffer_duration_100ns = 1_000_000i64;
        // Virtual process loopback accepts the requested format directly on
        // Windows 11; fall back to AUTOCONVERTPCM if a build requires it.
        let init_res = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                buffer_duration_100ns,
                0,
                &fmt,
                None,
            )
        };
        if let Err(first_err) = init_res {
            let fallback_flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            unsafe {
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    fallback_flags,
                    buffer_duration_100ns,
                    0,
                    &fmt,
                    None,
                )
            }
            .map_err(|e| {
                AudioError::Wasapi(format!(
                    "IAudioClient::Initialize(process loopback pid={pid}): {first_err}; fallback: {e}"
                ))
            })?;
        }
        Self::start_client(client, node_id)
    }

    fn init_client(client: IAudioClient, flags: u32, node_id: u32) -> Result<Self, AudioError> {
        let fmt = stereo_f32_format();
        // 100 ms buffer in 100-nanosecond units.
        let buffer_duration_100ns = 1_000_000i64;
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                buffer_duration_100ns,
                0,
                &fmt,
                None,
            )
        }
        .map_err(|e| AudioError::Wasapi(format!("IAudioClient::Initialize: {e}")))?;
        Self::start_client(client, node_id)
    }

    fn start_client(client: IAudioClient, node_id: u32) -> Result<Self, AudioError> {
        let capture: IAudioCaptureClient = unsafe { client.GetService() }
            .map_err(|e| AudioError::Wasapi(format!("GetService IAudioCaptureClient: {e}")))?;
        unsafe { client.Start() }
            .map_err(|e| AudioError::Wasapi(format!("IAudioClient::Start: {e}")))?;

        Ok(Self {
            client,
            capture,
            node_id,
        })
    }

    fn drain(
        &self,
        track: &Track,
        chunks: &SyncSender<AudioChunk>,
        skip_silence: bool,
    ) -> DrainStatus {
        let mut got_any = false;
        loop {
            match unsafe { self.capture.GetNextPacketSize() } {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => return DrainStatus::Failed(format!("GetNextPacketSize: {e}")),
            }
            let mut data_ptr = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;
            let mut qpc_100ns = 0u64;
            if let Err(e) = unsafe {
                self.capture.GetBuffer(
                    &mut data_ptr,
                    &mut num_frames,
                    &mut flags,
                    None,
                    Some(&mut qpc_100ns as *mut u64),
                )
            } {
                return DrainStatus::Failed(format!("GetBuffer: {e}"));
            }

            let sample_count = (num_frames as usize) * CHANNELS;
            if num_frames == 0 {
                let _ = unsafe { self.capture.ReleaseBuffer(0) };
                continue;
            }
            let pts_ns = packet_pts_ns(qpc_100ns, flags, monotonic_ns());
            let is_silent =
                (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();

            let samples = if is_silent {
                if skip_silence {
                    None
                } else {
                    Some(vec![0.0f32; sample_count])
                }
            } else {
                // SAFETY: WASAPI guarantees `num_frames * CHANNELS` valid f32 samples until ReleaseBuffer.
                let slice =
                    unsafe { std::slice::from_raw_parts(data_ptr as *const f32, sample_count) };
                if skip_silence && !slice.iter().any(|&s| s.abs() > SILENCE_EPS) {
                    None
                } else {
                    Some(slice.to_vec())
                }
            };
            let _ = unsafe { self.capture.ReleaseBuffer(num_frames) };

            if let Some(samples) = samples
                && !samples.is_empty()
            {
                got_any = true;
                match chunks.try_send(AudioChunk {
                    node_id: self.node_id,
                    track: track.clone(),
                    pts_ns,
                    samples,
                }) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => return DrainStatus::Disconnected,
                }
            }
        }
        if got_any {
            DrainStatus::Active
        } else {
            DrainStatus::Idle
        }
    }
}

/// Time of the first frame of a packet on the [`monotonic_ns`] clock.
/// WASAPI gives it as the QPC value in 100 ns units, and `monotonic_ns` is
/// QPC in ns. A missing, flagged or implausible (over 1 s from `now`)
/// value falls back to `now`.
fn packet_pts_ns(qpc_100ns: u64, flags: u32, now: i64) -> i64 {
    let ts = i64::try_from(qpc_100ns).unwrap_or(0).saturating_mul(100);
    let flagged = flags & (AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) != 0;
    if ts == 0 || flagged || (now - ts).abs() > 1_000_000_000 {
        now
    } else {
        ts
    }
}

/// Converts a COM-allocated string and frees it.
fn take_co_string(s: PWSTR) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let out = unsafe { s.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(s.as_ptr().cast())) };
    out
}

/// The id of the default endpoint of `flow`, `None` if there is none.
fn default_device_id(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Option<String> {
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }.ok()?;
    take_co_string(unsafe { device.GetId() }.ok()?)
}

/// Reopens `stream` on the default endpoint when the default device is no
/// longer `last_id` (the user switched output or input device).
fn follow_default(
    enumerator: &IMMDeviceEnumerator,
    loopback: bool,
    node_id: u32,
    last_id: &mut Option<String>,
    stream: &mut Option<WasapiStream>,
) {
    let id = default_device_id(enumerator, if loopback { eRender } else { eCapture });
    if id == *last_id {
        return;
    }
    let what = if loopback { "output" } else { "input" };
    log::info!("WASAPI default {what} device changed; reopening");
    *last_id = id;
    *stream = None;
    *stream = WasapiStream::open_endpoint(enumerator, loopback, node_id)
        .map_err(|e| log::warn!("WASAPI {what} reopen failed: {e}"))
        .ok();
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

struct AppStream {
    stream: WasapiStream,
    track: Track,
}

struct ProcessEntry {
    exe: String,
    parent_pid: u32,
}

/// Snapshot process IDs, executable names, and parent PIDs via Toolhelp.
/// Uses no `OpenProcess` calls so it stays 100% anti-cheat safe.
fn snapshot_processes() -> HashMap<u32, ProcessEntry> {
    let mut map = HashMap::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return map;
    };
    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
    let _guard = HandleGuard(snap);

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snap, &mut entry) }.is_err() {
        return map;
    }
    loop {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
        map.insert(
            entry.th32ProcessID,
            ProcessEntry {
                exe,
                parent_pid: entry.th32ParentProcessID,
            },
        );
        if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
            break;
        }
    }
    map
}

/// Enumerate non-expired audio sessions on all active render endpoints.
fn enumerate_sessions(enumerator: &IMMDeviceEnumerator) -> Vec<(u32, Option<String>)> {
    let mut out = Vec::new();
    let Ok(devices) = (unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) })
    else {
        return out;
    };
    let device_count = unsafe { devices.GetCount() }.unwrap_or(0);
    let self_pid = std::process::id();
    let mut seen_pids = HashSet::new();

    for d in 0..device_count {
        let Ok(device) = (unsafe { devices.Item(d) }) else {
            continue;
        };
        let Ok(mgr): Result<IAudioSessionManager2, _> =
            (unsafe { device.Activate(CLSCTX_ALL, None) })
        else {
            continue;
        };
        let Ok(sessions): Result<IAudioSessionEnumerator, _> =
            (unsafe { mgr.GetSessionEnumerator() })
        else {
            continue;
        };
        let Ok(count) = (unsafe { sessions.GetCount() }) else {
            continue;
        };

        for i in 0..count {
            let Ok(ctrl): Result<IAudioSessionControl, _> = (unsafe { sessions.GetSession(i) })
            else {
                continue;
            };
            if let Ok(state) = unsafe { ctrl.GetState() }
                && state == AudioSessionStateExpired
            {
                continue;
            }
            let Ok(ctrl2): Result<IAudioSessionControl2, _> = ctrl.cast() else {
                continue;
            };
            if unsafe { ctrl2.IsSystemSoundsSession() } == S_OK {
                continue;
            }
            let Ok(pid) = (unsafe { ctrl2.GetProcessId() }) else {
                continue;
            };
            if pid == 0 || pid == self_pid || !seen_pids.insert(pid) {
                continue;
            }

            let display_name = unsafe { ctrl.GetDisplayName() }
                .ok()
                .and_then(take_co_string)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty() && !v.starts_with('@'));
            out.push((pid, display_name));
        }
    }
    out
}

/// Picks the candidates to capture. Process loopback captures a whole
/// process tree, so:
/// - a candidate with an excluded descendant is dropped (the exclusion
///   wins; its own children can still be captured),
/// - a candidate with a captured ancestor is dropped on any track, as its
///   audio is already in the ancestor's capture.
fn dedupe_trees(
    candidates: Vec<(u32, Track, NodeInfo)>,
    excluded: &[u32],
    procs: &HashMap<u32, ProcessEntry>,
) -> Vec<(u32, Track, NodeInfo)> {
    let blocked: HashSet<u32> = excluded
        .iter()
        .flat_map(|&pid| ancestors(pid, procs))
        .collect();
    let kept: Vec<_> = candidates
        .into_iter()
        .filter(|(pid, _, _)| !blocked.contains(pid))
        .collect();
    let kept_pids: HashSet<u32> = kept.iter().map(|(pid, _, _)| *pid).collect();
    kept.into_iter()
        .filter(|(pid, _, _)| !ancestors(*pid, procs).any(|a| kept_pids.contains(&a)))
        .collect()
}

/// The ancestors of `pid`, nearest first (at most 64, stops at a loop back to `pid`).
fn ancestors(pid: u32, procs: &HashMap<u32, ProcessEntry>) -> impl Iterator<Item = u32> + '_ {
    let mut cur = pid;
    std::iter::from_fn(move || {
        let parent = procs.get(&cur)?.parent_pid;
        // Stale parent pids (pid reuse) can form a loop.
        if parent == 0 || parent == cur || parent == pid {
            return None;
        }
        cur = parent;
        Some(parent)
    })
    .take(64)
}

/// COM for this thread (multithreaded), released on drop. A thread that
/// already runs COM in another mode keeps it.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// The node of an app audio session, as the capture loop routes it.
fn app_node(
    pid: u32,
    display_name: Option<String>,
    procs: &HashMap<u32, ProcessEntry>,
) -> NodeInfo {
    let exe = procs.get(&pid).map(|p| p.exe.clone());
    NodeInfo {
        id: pid_to_node_id(pid),
        serial: u64::from(pid),
        node_name: exe.clone().unwrap_or_else(|| format!("pid-{pid}")),
        kind: NodeKind::AppOutput,
        app_name: display_name,
        binary: exe,
    }
}

fn device_enumerator() -> Option<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()
}

/// The apps with an audio session now, for the settings list. Works
/// without the daemon.
pub fn playing_apps() -> Vec<NodeInfo> {
    let _com = ComGuard::init();
    let Some(enumerator) = device_enumerator() else {
        return Vec::new();
    };
    let procs = snapshot_processes();
    enumerate_sessions(&enumerator)
        .into_iter()
        .map(|(pid, name)| app_node(pid, name, &procs))
        .collect()
}

/// The name of the default microphone (what the Mic track records), `None`
/// when there is none.
pub fn default_mic_name() -> Option<String> {
    let _com = ComGuard::init();
    let device = unsafe {
        device_enumerator()?
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .ok()?
    };
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
    let name = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.ok()?;
    Some(name.to_string()).filter(|n| !n.trim().is_empty())
}

fn pid_to_node_id(pid: u32) -> u32 {
    pid | 0x8000_0000
}

fn probe_process_loopback() -> bool {
    let pid = std::process::id();
    match WasapiStream::open_process_loopback(pid, pid_to_node_id(pid)) {
        Ok(_stream) => {
            log::info!("WASAPI process loopback supported; per-app splitting enabled");
            true
        }
        Err(e) => {
            log::info!("WASAPI process loopback unavailable (falling back to Desktop): {e}");
            false
        }
    }
}

fn sync_app_streams(
    enumerator: &IMMDeviceEnumerator,
    rules: &RoutingRules,
    has_mic: bool,
    nodes_out: &Arc<Mutex<Vec<NodeInfo>>>,
    app_streams: &mut HashMap<u32, AppStream>,
    failed_pids: &mut HashMap<u32, Instant>,
) {
    let sessions = enumerate_sessions(enumerator);
    let procs = snapshot_processes();

    let mut candidates = Vec::with_capacity(sessions.len());
    let mut excluded = Vec::new();
    for (pid, display_name) in sessions {
        let node = app_node(pid, display_name, &procs);
        match classify(&node, rules, None) {
            Some(track) => candidates.push((pid, track, node)),
            None => excluded.push(pid),
        }
    }

    let desired = dedupe_trees(candidates, &excluded, &procs);
    let desired_map: HashMap<u32, Track> = desired
        .iter()
        .map(|(pid, track, _)| (*pid, track.clone()))
        .collect();

    // Update visible node list.
    if let Ok(mut guard) = nodes_out.lock() {
        let mut list: Vec<NodeInfo> = desired.iter().map(|(_, _, n)| n.clone()).collect();
        if has_mic {
            list.push(NodeInfo {
                id: MIC_NODE_ID,
                serial: u64::from(MIC_NODE_ID),
                node_name: "default-mic".into(),
                kind: NodeKind::Source { is_default: true },
                app_name: Some("Mic".into()),
                binary: None,
            });
        }
        *guard = list;
    }

    // Remove streams for exited or newly excluded processes.
    app_streams.retain(|pid, stream| match desired_map.get(pid) {
        Some(track) => {
            if &stream.track != track {
                stream.track = track.clone();
            }
            true
        }
        None => false,
    });
    failed_pids.retain(|pid, _| desired_map.contains_key(pid));

    // Open process loopback streams for newly appearing apps.
    for (pid, track, _) in desired {
        if app_streams.contains_key(&pid)
            || failed_pids.get(&pid).is_some_and(|t| Instant::now() < *t)
        {
            continue;
        }
        match WasapiStream::open_process_loopback(pid, pid_to_node_id(pid)) {
            Ok(stream) => {
                log::info!(
                    "WASAPI process loopback opened for '{}' (pid={pid})",
                    track.title()
                );
                failed_pids.remove(&pid);
                app_streams.insert(pid, AppStream { stream, track });
            }
            Err(e) => {
                log::warn!(
                    "WASAPI process loopback failed for '{}' (pid={pid}): {e}",
                    track.title()
                );
                failed_pids.insert(pid, Instant::now() + ACTIVATION_RETRY);
            }
        }
    }
}

fn run_wasapi(
    stop: Arc<AtomicBool>,
    rules: Arc<Mutex<RoutingRules>>,
    rules_dirty: Arc<AtomicBool>,
    nodes: Arc<Mutex<Vec<NodeInfo>>>,
    chunks: SyncSender<AudioChunk>,
) -> Result<(), AudioError> {
    let _com = ComGuard::init();
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| AudioError::Wasapi(format!("CoCreateInstance MMDeviceEnumerator: {e}")))?;

    let mut mic_id = default_device_id(&enumerator, eCapture);
    let mut mic = match WasapiStream::open_endpoint(&enumerator, false, MIC_NODE_ID) {
        Ok(s) => Some(s),
        Err(e) => {
            log::info!("WASAPI microphone unavailable: {e}");
            None
        }
    };

    let mut current_rules = rules.lock().unwrap_or_else(|p| p.into_inner()).clone();
    rules_dirty.store(false, Ordering::Release);

    let mut split_supported: Option<bool> = None;
    let mut desktop_loopback: Option<WasapiStream> = None;
    let mut desktop_id: Option<String> = None;
    let mut app_streams: HashMap<u32, AppStream> = HashMap::new();
    let mut failed_pids: HashMap<u32, Instant> = HashMap::new();

    let mut use_split = if current_rules.split {
        let ok = probe_process_loopback();
        split_supported = Some(ok);
        ok
    } else {
        false
    };

    if use_split {
        sync_app_streams(
            &enumerator,
            &current_rules,
            mic.is_some(),
            &nodes,
            &mut app_streams,
            &mut failed_pids,
        );
    } else {
        desktop_id = default_device_id(&enumerator, eRender);
        desktop_loopback = match WasapiStream::open_endpoint(&enumerator, true, DESKTOP_NODE_ID) {
            Ok(s) => Some(s),
            Err(e) => {
                log::warn!("WASAPI loopback unavailable: {e}");
                None
            }
        };
        if desktop_loopback.is_none() && mic.is_none() {
            return Err(AudioError::Wasapi("no audio endpoints available".into()));
        }
    }

    let mut last_scan = Instant::now();
    let mut last_device_check = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        let dirty = rules_dirty.swap(false, Ordering::AcqRel);
        if dirty {
            current_rules = rules.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let want_split = if current_rules.split {
                *split_supported.get_or_insert_with(probe_process_loopback)
            } else {
                false
            };
            if want_split != use_split {
                use_split = want_split;
                if use_split {
                    desktop_loopback = None;
                } else {
                    app_streams.clear();
                    failed_pids.clear();
                    if let Ok(mut guard) = nodes.lock() {
                        guard.clear();
                    }
                    if desktop_loopback.is_none() {
                        desktop_id = default_device_id(&enumerator, eRender);
                        match WasapiStream::open_endpoint(&enumerator, true, DESKTOP_NODE_ID) {
                            Ok(s) => desktop_loopback = Some(s),
                            Err(e) => log::warn!("WASAPI loopback unavailable: {e}"),
                        }
                    }
                }
            }
        }

        if use_split && (dirty || last_scan.elapsed() >= SESSION_RESCAN_INTERVAL) {
            sync_app_streams(
                &enumerator,
                &current_rules,
                mic.is_some(),
                &nodes,
                &mut app_streams,
                &mut failed_pids,
            );
            last_scan = Instant::now();
        }

        if last_device_check.elapsed() >= DEVICE_CHECK_INTERVAL {
            last_device_check = Instant::now();
            if !use_split {
                follow_default(
                    &enumerator,
                    true,
                    DESKTOP_NODE_ID,
                    &mut desktop_id,
                    &mut desktop_loopback,
                );
            }
            follow_default(&enumerator, false, MIC_NODE_ID, &mut mic_id, &mut mic);
        }

        // A failed desktop or mic stream ends the thread, so `is_running`
        // turns false and the caller starts the capture again.
        let mut active = false;
        if let Some(ref lb) = desktop_loopback {
            match lb.drain(&Track::Desktop, &chunks, false) {
                DrainStatus::Active => active = true,
                DrainStatus::Idle => {}
                DrainStatus::Disconnected => break,
                DrainStatus::Failed(e) => {
                    return Err(AudioError::Wasapi(format!("desktop loopback: {e}")));
                }
            }
        }
        let mut failed_apps = Vec::new();
        for (pid, app) in &app_streams {
            match app.stream.drain(&app.track, &chunks, true) {
                DrainStatus::Active => active = true,
                DrainStatus::Idle => {}
                DrainStatus::Disconnected => return Ok(()),
                DrainStatus::Failed(e) => {
                    log::warn!("WASAPI process loopback failed (pid={pid}): {e}");
                    failed_apps.push(*pid);
                }
            }
        }
        for pid in failed_apps {
            app_streams.remove(&pid);
            failed_pids.insert(pid, Instant::now() + ACTIVATION_RETRY);
        }
        if let Some(ref m) = mic {
            match m.drain(&Track::Mic, &chunks, false) {
                DrainStatus::Active => active = true,
                DrainStatus::Idle => {}
                DrainStatus::Disconnected => break,
                DrainStatus::Failed(e) => {
                    return Err(AudioError::Wasapi(format!("microphone: {e}")));
                }
            }
        }
        if !active {
            thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn procs(edges: &[(u32, u32)]) -> HashMap<u32, ProcessEntry> {
        edges
            .iter()
            .map(|&(pid, parent_pid)| {
                (
                    pid,
                    ProcessEntry {
                        exe: format!("p{pid}.exe"),
                        parent_pid,
                    },
                )
            })
            .collect()
    }

    fn cand(pid: u32, app: &str) -> (u32, Track, NodeInfo) {
        let node = NodeInfo {
            id: pid_to_node_id(pid),
            serial: u64::from(pid),
            node_name: app.into(),
            kind: NodeKind::AppOutput,
            app_name: None,
            binary: None,
        };
        (pid, Track::App(app.into()), node)
    }

    fn pids(v: &[(u32, Track, NodeInfo)]) -> Vec<u32> {
        let mut p: Vec<u32> = v.iter().map(|(pid, _, _)| *pid).collect();
        p.sort();
        p
    }

    #[test]
    fn child_of_captured_parent_is_dropped_on_any_track() {
        // Steam (10) launched a game (20) that launched a helper (30).
        let procs = procs(&[(10, 1), (20, 10), (30, 20)]);
        let out = dedupe_trees(
            vec![cand(10, "Steam"), cand(20, "Game"), cand(30, "Game")],
            &[],
            &procs,
        );
        assert_eq!(pids(&out), vec![10]);
    }

    #[test]
    fn excluded_child_blocks_its_ancestors() {
        // Parent 10 has an excluded child 20 and a routed child 30.
        let procs = procs(&[(10, 1), (20, 10), (30, 10)]);
        let out = dedupe_trees(vec![cand(10, "Launcher"), cand(30, "Game")], &[20], &procs);
        assert_eq!(pids(&out), vec![30]);
    }

    #[test]
    fn unrelated_apps_are_kept() {
        let procs = procs(&[(10, 1), (20, 1)]);
        let out = dedupe_trees(vec![cand(10, "A"), cand(20, "B")], &[], &procs);
        assert_eq!(pids(&out), vec![10, 20]);
    }

    #[test]
    fn parent_loop_terminates() {
        let procs = procs(&[(10, 20), (20, 10)]);
        let out = dedupe_trees(vec![cand(10, "A")], &[], &procs);
        assert_eq!(pids(&out), vec![10]);
    }

    #[test]
    fn packet_pts_uses_qpc_position() {
        let now = 5_000_000_000;
        assert_eq!(packet_pts_ns(49_900_000, 0, now), 4_990_000_000);
        // Missing, flagged or implausible timestamps fall back to now.
        assert_eq!(packet_pts_ns(0, 0, now), now);
        let err = AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32;
        assert_eq!(packet_pts_ns(49_900_000, err, now), now);
        assert_eq!(packet_pts_ns(10_000_000, 0, now), now);
    }
}
