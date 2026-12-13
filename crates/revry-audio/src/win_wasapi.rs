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

use windows::Win32::Foundation::{CloseHandle, HANDLE, S_OK};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, AudioSessionStateExpired, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioSessionControl, IAudioSessionControl2,
    IAudioSessionEnumerator, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, eCapture, eConsole, eRender,
};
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
use windows::core::{HRESULT, IUnknown, Interface, Ref, Result as WinResult, implement};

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
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };

    // Wrap `PROPVARIANT` in `ManuallyDrop` so `Drop` does not call
    // `PropVariantClear` -> `CoTaskMemFree` on our stack-allocated `params`.
    let prop = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>(),
                    },
                },
            }),
        },
    });

    let (tx, rx) = mpsc::sync_channel::<()>(1);
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
        tx: Mutex::new(Some(tx)),
    }
    .into();

    let op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop as *const PROPVARIANT),
            &handler,
        )
    }
    .map_err(|e| AudioError::Wasapi(format!("ActivateAudioInterfaceAsync(pid={pid}): {e}")))?;

    rx.recv_timeout(Duration::from_secs(2)).map_err(|_| {
        AudioError::Wasapi(format!("ActivateAudioInterfaceAsync(pid={pid}) timed out"))
    })?;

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainStatus {
    Idle,
    Active,
    Disconnected,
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
                Ok(n) if n > 0 => {}
                _ => break,
            }
            let mut data_ptr = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;
            if unsafe {
                self.capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
            }
            .is_err()
            {
                break;
            }

            let sample_count = (num_frames as usize) * (CHANNELS as usize);
            if num_frames == 0 {
                let _ = unsafe { self.capture.ReleaseBuffer(0) };
                continue;
            }
            let pts_ns = monotonic_ns();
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

/// Enumerate non-expired audio sessions on the default render endpoint.
fn enumerate_sessions(enumerator: &IMMDeviceEnumerator) -> Vec<(u32, Option<String>)> {
    let mut out = Vec::new();
    let Ok(device) = (unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }) else {
        return out;
    };
    let Ok(mgr): Result<IAudioSessionManager2, _> = (unsafe { device.Activate(CLSCTX_ALL, None) })
    else {
        return out;
    };
    let Ok(sessions): Result<IAudioSessionEnumerator, _> = (unsafe { mgr.GetSessionEnumerator() })
    else {
        return out;
    };
    let Ok(count) = (unsafe { sessions.GetCount() }) else {
        return out;
    };
    let self_pid = std::process::id();
    let mut seen_pids = HashSet::new();

    for i in 0..count {
        let Ok(ctrl): Result<IAudioSessionControl, _> = (unsafe { sessions.GetSession(i) }) else {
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

        let display_name = unsafe { ctrl.GetDisplayName() }.ok().and_then(|pwstr| {
            if pwstr.is_null() {
                return None;
            }
            let s = unsafe { pwstr.to_string() }.ok();
            unsafe { CoTaskMemFree(Some(pwstr.as_ptr().cast())) };
            s.map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty() && !v.starts_with('@'))
        });
        out.push((pid, display_name));
    }
    out
}

/// Drop child PIDs whose ancestor is already being captured under the SAME
/// track, so `PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE` does not
/// double-capture audio from multi-process apps.
fn dedupe_same_track_trees(
    candidates: Vec<(u32, Track, NodeInfo)>,
    procs: &HashMap<u32, ProcessEntry>,
) -> Vec<(u32, Track, NodeInfo)> {
    let pid_track: HashMap<u32, Track> = candidates
        .iter()
        .map(|(pid, track, _)| (*pid, track.clone()))
        .collect();

    candidates
        .into_iter()
        .filter(|(pid, track, _)| {
            let mut cur = *pid;
            for _ in 0..64 {
                let Some(entry) = procs.get(&cur) else {
                    break;
                };
                let parent = entry.parent_pid;
                if parent == 0 || parent == cur {
                    break;
                }
                if pid_track.get(&parent) == Some(track) {
                    return false;
                }
                cur = parent;
            }
            true
        })
        .collect()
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
    failed_pids: &mut HashSet<u32>,
) {
    let sessions = enumerate_sessions(enumerator);
    let procs = snapshot_processes();

    let mut candidates = Vec::with_capacity(sessions.len());
    for (pid, display_name) in sessions {
        let exe = procs.get(&pid).map(|p| p.exe.clone());
        let node = NodeInfo {
            id: pid_to_node_id(pid),
            serial: u64::from(pid),
            node_name: exe.clone().unwrap_or_else(|| format!("pid-{pid}")),
            kind: NodeKind::AppOutput,
            app_name: display_name,
            binary: exe,
        };
        if let Some(track) = classify(&node, rules, None) {
            candidates.push((pid, track, node));
        }
    }

    let desired = dedupe_same_track_trees(candidates, &procs);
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
    failed_pids.retain(|pid| desired_map.contains_key(pid));

    // Open process loopback streams for newly appearing apps.
    for (pid, track, _) in desired {
        if app_streams.contains_key(&pid) || failed_pids.contains(&pid) {
            continue;
        }
        match WasapiStream::open_process_loopback(pid, pid_to_node_id(pid)) {
            Ok(stream) => {
                log::info!(
                    "WASAPI process loopback opened for '{}' (pid={pid})",
                    track.title()
                );
                app_streams.insert(pid, AppStream { stream, track });
            }
            Err(e) => {
                log::warn!(
                    "WASAPI process loopback failed for '{}' (pid={pid}): {e}",
                    track.title()
                );
                failed_pids.insert(pid);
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
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let com_init = hr.is_ok();
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _guard = ComGuard(com_init);

    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| AudioError::Wasapi(format!("CoCreateInstance MMDeviceEnumerator: {e}")))?;

    let mic = match WasapiStream::open_endpoint(&enumerator, false, MIC_NODE_ID) {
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
    let mut app_streams: HashMap<u32, AppStream> = HashMap::new();
    let mut failed_pids: HashSet<u32> = HashSet::new();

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

        let mut active = false;
        if let Some(ref lb) = desktop_loopback {
            match lb.drain(&Track::Desktop, &chunks, false) {
                DrainStatus::Active => active = true,
                DrainStatus::Idle => {}
                DrainStatus::Disconnected => break,
            }
        }
        for app in app_streams.values() {
            match app.stream.drain(&app.track, &chunks, true) {
                DrainStatus::Active => active = true,
                DrainStatus::Idle => {}
                DrainStatus::Disconnected => return Ok(()),
            }
        }
        if let Some(ref m) = mic {
            match m.drain(&Track::Mic, &chunks, false) {
                DrainStatus::Active => active = true,
                DrainStatus::Idle => {}
                DrainStatus::Disconnected => break,
            }
        }
        if !active {
            thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}
