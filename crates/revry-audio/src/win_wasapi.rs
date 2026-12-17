//! Windows WASAPI audio capture.
//!
//! - When `rules.split` is `false` (or when Windows Process Loopback is
//!   unavailable), captures all audio but Revry's own process tree via
//!   process loopback in exclude mode (or, without it, the default render
//!   endpoint via system WASAPI loopback) as [`Track::Desktop`] plus the
//!   default microphone as [`Track::Mic`].
//! - When `rules.split` is `true` on Windows 10 20348+ / Windows 11, discovers
//!   audio sessions via `IAudioSessionManager2` / `IAudioSessionEnumerator` +
//!   Toolhelp process names and window titles (no `OpenProcess`, no DLL
//!   injection) and captures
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
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, PROPERTYKEY, S_OK, TRUE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE,
    DEVICE_STATE_ACTIVE, EDataFlow, ERole, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioSessionControl, IAudioSessionControl2,
    IAudioSessionEnumerator, IAudioSessionManager2, IAudioSessionNotification,
    IAudioSessionNotification_Impl, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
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
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{
    BOOL, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result as WinResult, implement,
};

use crate::graph::{NodeInfo, NodeKind};
use crate::mixer::{CHANNELS, SAMPLE_RATE};
use crate::monotonic_ns;
use crate::proc_tree::{outermost, select_roots};
use crate::rules::{RoutingRules, Track, classify, is_revry_name};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const DESKTOP_NODE_ID: u32 = 1;
const MIC_NODE_ID: u32 = 2;
/// Interval between safety rescans of the audio sessions. Session
/// notifications pick up new apps at once; the rescan closes the streams
/// of apps that exited.
const SESSION_RESCAN_INTERVAL: Duration = Duration::from_secs(5);
/// Longest wait for a stream event. Bounds the time to see a stop, and
/// drains a stream whose events do not come before its 100 ms buffer fills.
const WAIT_MS: u32 = 50;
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

/// Wakes the capture loop. The streams signal `event` when they have data;
/// the callbacks set a flag and signal it when sessions or devices change.
struct Wake {
    event: HANDLE,
    sessions: AtomicBool,
    devices: AtomicBool,
}

// SAFETY: an event handle works from any thread.
unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}

impl Wake {
    fn new() -> Result<Arc<Self>, AudioError> {
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| AudioError::Wasapi(format!("CreateEventW: {e}")))?;
        Ok(Arc::new(Self {
            event,
            sessions: AtomicBool::new(false),
            devices: AtomicBool::new(false),
        }))
    }

    fn set(&self, flag: &AtomicBool) {
        flag.store(true, Ordering::Release);
        let _ = unsafe { SetEvent(self.event) };
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.event) };
    }
}

/// Device and session callbacks. They run on audio service threads and
/// only set a flag. They hold the `Wake`, so a late callback never
/// signals a closed handle.
#[implement(IMMNotificationClient, IAudioSessionNotification)]
struct Notifier(Arc<Wake>);

impl IMMNotificationClient_Impl for Notifier_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> WinResult<()> {
        self.0.set(&self.0.devices);
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> WinResult<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> WinResult<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, role: ERole, _id: &PCWSTR) -> WinResult<()> {
        if role == eConsole {
            self.0.set(&self.0.devices);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> WinResult<()> {
        Ok(())
    }
}

impl IAudioSessionNotification_Impl for Notifier_Impl {
    fn OnSessionCreated(&self, _session: Ref<'_, IAudioSessionControl>) -> WinResult<()> {
        self.0.set(&self.0.sessions);
        Ok(())
    }
}

/// The callback registrations, undone on drop (on the capture thread,
/// before COM is released).
struct Watch {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    session: IAudioSessionNotification,
    managers: Vec<IAudioSessionManager2>,
}

impl Watch {
    fn new(enumerator: &IMMDeviceEnumerator, wake: &Arc<Wake>) -> Result<Self, AudioError> {
        let client: IMMNotificationClient = Notifier(Arc::clone(wake)).into();
        let session = client
            .cast()
            .map_err(|e| AudioError::Wasapi(format!("IAudioSessionNotification: {e}")))?;
        if let Err(e) = unsafe { enumerator.RegisterEndpointNotificationCallback(&client) } {
            log::warn!("WASAPI device notifications unavailable: {e}");
        }
        let mut watch = Self {
            enumerator: enumerator.clone(),
            client,
            session,
            managers: Vec::new(),
        };
        watch.watch_sessions();
        Ok(watch)
    }

    /// Registers for new sessions on every active render device again.
    fn watch_sessions(&mut self) {
        self.unwatch_sessions();
        for mgr in session_managers(&self.enumerator) {
            // New sessions are only reported after a `GetSessionEnumerator`.
            let _ = unsafe { mgr.GetSessionEnumerator() };
            match unsafe { mgr.RegisterSessionNotification(&self.session) } {
                Ok(()) => self.managers.push(mgr),
                Err(e) => log::warn!("WASAPI session notifications unavailable: {e}"),
            }
        }
    }

    fn unwatch_sessions(&mut self) {
        for mgr in self.managers.drain(..) {
            let _ = unsafe { mgr.UnregisterSessionNotification(&self.session) };
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.unwatch_sessions();
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.client)
        };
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

fn activate_process_loopback_client(
    pid: u32,
    mode: PROCESS_LOOPBACK_MODE,
) -> Result<IAudioClient, AudioError> {
    // On the heap: after a timeout the async activation may still read
    // `params` and `prop`, so they are leaked then instead of freed.
    let params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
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
    Ok,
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
        event: HANDLE,
    ) -> Result<Self, AudioError> {
        let flow = if loopback { eRender } else { eCapture };
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
            .map_err(|e| AudioError::Wasapi(format!("GetDefaultAudioEndpoint: {e}")))?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| AudioError::Wasapi(format!("Activate IAudioClient: {e}")))?;

        let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        if loopback {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        Self::init_client(client, flags, node_id, event)
    }

    /// Process loopback of the tree of `pid` (include mode) or of all audio
    /// but that tree (exclude mode).
    fn open_process_loopback(
        pid: u32,
        node_id: u32,
        mode: PROCESS_LOOPBACK_MODE,
        event: HANDLE,
    ) -> Result<Self, AudioError> {
        let client = activate_process_loopback_client(pid, mode)?;
        let fmt = stereo_f32_format();
        let buffer_duration_100ns = 1_000_000i64;
        // Virtual process loopback accepts the requested format directly on
        // Windows 11; fall back to AUTOCONVERTPCM if a build requires it.
        let init_res = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                buffer_duration_100ns,
                0,
                &fmt,
                None,
            )
        };
        if let Err(first_err) = init_res {
            let fallback_flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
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
        Self::start_client(client, node_id, event)
    }

    fn init_client(
        client: IAudioClient,
        flags: u32,
        node_id: u32,
        event: HANDLE,
    ) -> Result<Self, AudioError> {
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
        Self::start_client(client, node_id, event)
    }

    /// Starts a client initialized with `AUDCLNT_STREAMFLAGS_EVENTCALLBACK`:
    /// it signals `event` when a packet is ready.
    fn start_client(client: IAudioClient, node_id: u32, event: HANDLE) -> Result<Self, AudioError> {
        unsafe { client.SetEventHandle(event) }
            .map_err(|e| AudioError::Wasapi(format!("IAudioClient::SetEventHandle: {e}")))?;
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
        DrainStatus::Ok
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

/// The Desktop track: all audio but Revry's own process tree (save chime,
/// clip preview) via process loopback in exclude mode. Without process
/// loopback (before Windows 10 20348) the whole output, Revry included.
fn open_desktop(
    enumerator: &IMMDeviceEnumerator,
    event: HANDLE,
) -> Result<WasapiStream, AudioError> {
    let procs = snapshot_processes();
    let parents: HashMap<u32, u32> = procs.iter().map(|(&p, e)| (p, e.parent_pid)).collect();
    let root = outermost(std::process::id(), &parents, |pid| {
        procs.get(&pid).is_some_and(|p| is_revry_name(&p.exe))
    });
    WasapiStream::open_process_loopback(
        root,
        DESKTOP_NODE_ID,
        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        event,
    )
    .inspect(|_| log::info!("WASAPI desktop: all audio but Revry (pid={root} tree)"))
    .or_else(|e| {
        log::info!("WASAPI desktop: process loopback unavailable ({e}); output loopback");
        WasapiStream::open_endpoint(enumerator, true, DESKTOP_NODE_ID, event)
    })
}

/// Reopens `stream` with `open` when the default device is no longer
/// `last_id` (the user switched output or input device).
fn follow_default(
    enumerator: &IMMDeviceEnumerator,
    loopback: bool,
    last_id: &mut Option<String>,
    stream: &mut Option<WasapiStream>,
    open: impl FnOnce() -> Result<WasapiStream, AudioError>,
) {
    let id = default_device_id(enumerator, if loopback { eRender } else { eCapture });
    if id == *last_id {
        return;
    }
    let what = if loopback { "output" } else { "input" };
    log::info!("WASAPI default {what} device changed; reopening");
    *last_id = id;
    *stream = None;
    *stream = open()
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
    /// The exe at open time; another exe on the same pid is a reused pid.
    exe: Option<String>,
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

/// The session managers of all active render endpoints.
fn session_managers(enumerator: &IMMDeviceEnumerator) -> Vec<IAudioSessionManager2> {
    let Ok(devices) = (unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) })
    else {
        return Vec::new();
    };
    let count = unsafe { devices.GetCount() }.unwrap_or(0);
    (0..count)
        .filter_map(|d| {
            let device = unsafe { devices.Item(d) }.ok()?;
            unsafe { device.Activate(CLSCTX_ALL, None) }.ok()
        })
        .collect()
}

/// Enumerate non-expired audio sessions on all active render endpoints.
/// `active_only`: only sessions that play now, not idle ones.
fn enumerate_sessions(
    enumerator: &IMMDeviceEnumerator,
    active_only: bool,
) -> Vec<(u32, Option<String>)> {
    let mut out = Vec::new();
    let self_pid = std::process::id();
    let mut seen_pids = HashSet::new();

    for mgr in session_managers(enumerator) {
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
                && (state == AudioSessionStateExpired
                    || (active_only && state != AudioSessionStateActive))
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

/// The title of the first visible top-level window of each pid. Reads
/// window titles only: no process handle, no injection.
fn window_titles() -> HashMap<u32, String> {
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the map below, alive for the whole `EnumWindows`.
        let titles = unsafe { &mut *(lparam.0 as *mut HashMap<u32, String>) };
        let owned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok();
        if !owned && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let mut buf = [0u16; 256];
            let n = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
            let title = String::from_utf16_lossy(&buf[..n]).trim().to_string();
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if !title.is_empty() && pid != 0 {
                titles.entry(pid).or_insert(title);
            }
        }
        TRUE
    }
    let mut titles = HashMap::new();
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut titles as *mut _ as isize)) };
    titles
}

/// The node of an app audio session, as the capture loop routes it. The
/// app name is the session name, else the window title (but not one that
/// looks like Revry, e.g. a browser tab about it), else none, so the
/// track takes the exe name.
fn app_node(
    pid: u32,
    display_name: Option<String>,
    procs: &HashMap<u32, ProcessEntry>,
    titles: &HashMap<u32, String>,
) -> NodeInfo {
    let exe = procs.get(&pid).map(|p| p.exe.clone());
    let title = titles.get(&pid).filter(|t| !is_revry_name(t)).cloned();
    NodeInfo {
        id: pid_to_node_id(pid),
        serial: u64::from(pid),
        node_name: exe.clone().unwrap_or_else(|| format!("pid-{pid}")),
        kind: NodeKind::AppOutput,
        app_name: display_name.or(title),
        binary: exe,
    }
}

fn device_enumerator() -> Option<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()
}

/// The apps that play audio now (active sessions), for the settings list. Works
/// without the daemon.
pub fn playing_apps() -> Vec<NodeInfo> {
    let _com = ComGuard::init();
    let Some(enumerator) = device_enumerator() else {
        return Vec::new();
    };
    let procs = snapshot_processes();
    let titles = window_titles();
    enumerate_sessions(&enumerator, true)
        .into_iter()
        .map(|(pid, name)| app_node(pid, name, &procs, &titles))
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

fn probe_process_loopback(event: HANDLE) -> bool {
    let pid = std::process::id();
    let mode = PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE;
    match WasapiStream::open_process_loopback(pid, pid_to_node_id(pid), mode, event) {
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
    event: HANDLE,
) {
    let sessions = enumerate_sessions(enumerator, false);
    let procs = snapshot_processes();
    let titles = window_titles();

    // Revry itself (save chime, clip preview) must never be in a capture,
    // even before it opens a session. Explorer's tree holds every app
    // started from the desktop, so it is never a capture root.
    let mut blockers = vec![std::process::id()];
    let mut skip = HashSet::new();
    for (&pid, p) in &procs {
        if is_revry_name(&p.exe) {
            blockers.push(pid);
        } else if p.exe.eq_ignore_ascii_case("explorer.exe") {
            skip.insert(pid);
        }
    }
    let mut candidates = Vec::with_capacity(sessions.len());
    for (pid, display_name) in sessions {
        let node = app_node(pid, display_name, &procs, &titles);
        match classify(&node, rules, None) {
            Some(track) => candidates.push((pid, track, node)),
            None => blockers.push(pid),
        }
    }

    let parents: HashMap<u32, u32> = procs.iter().map(|(&p, e)| (p, e.parent_pid)).collect();
    let desired = select_roots(candidates, &blockers, &skip, &parents);
    let desired_map: HashMap<u32, &Option<String>> = desired
        .iter()
        .map(|(pid, _, node)| (*pid, &node.binary))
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

    // Remove streams for exited, newly excluded or reused pids. A kept
    // stream keeps its track, so a window title that changes (a song or
    // tab title) does not start a new track.
    app_streams.retain(|pid, stream| match desired_map.get(pid) {
        Some(exe) if stream.exe == **exe => true,
        _ => {
            log::info!(
                "WASAPI process loopback closed for '{}' (pid={pid})",
                stream.track.title()
            );
            false
        }
    });
    failed_pids.retain(|pid, _| desired_map.contains_key(pid));

    // Open process loopback streams for newly appearing apps.
    for (pid, track, node) in desired {
        if app_streams.contains_key(&pid)
            || failed_pids.get(&pid).is_some_and(|t| Instant::now() < *t)
        {
            continue;
        }
        let mode = PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE;
        match WasapiStream::open_process_loopback(pid, pid_to_node_id(pid), mode, event) {
            Ok(stream) => {
                log::info!(
                    "WASAPI process loopback opened for '{}' (pid={pid})",
                    track.title()
                );
                failed_pids.remove(&pid);
                app_streams.insert(
                    pid,
                    AppStream {
                        stream,
                        track,
                        exe: node.binary,
                    },
                );
            }
            Err(e) => {
                // Warn once per pid; retries log at debug.
                let retry = failed_pids
                    .insert(pid, Instant::now() + ACTIVATION_RETRY)
                    .is_some();
                let level = if retry {
                    log::Level::Debug
                } else {
                    log::Level::Warn
                };
                log::log!(
                    level,
                    "WASAPI process loopback failed for '{}' (pid={pid}), retrying in {}s: {e}",
                    track.title(),
                    ACTIVATION_RETRY.as_secs()
                );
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
    // Declared before the streams and the registrations, so it drops after them.
    let wake = Wake::new()?;
    let event = wake.event;
    let mut watch = Watch::new(&enumerator, &wake)?;

    let mut mic_id = default_device_id(&enumerator, eCapture);
    let mut mic = match WasapiStream::open_endpoint(&enumerator, false, MIC_NODE_ID, event) {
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
        let ok = probe_process_loopback(event);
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
            event,
        );
    } else {
        desktop_id = default_device_id(&enumerator, eRender);
        desktop_loopback = match open_desktop(&enumerator, event) {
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
                *split_supported.get_or_insert_with(|| probe_process_loopback(event))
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
                        match open_desktop(&enumerator, event) {
                            Ok(s) => desktop_loopback = Some(s),
                            Err(e) => log::warn!("WASAPI loopback unavailable: {e}"),
                        }
                    }
                }
            }
        }

        // A device change can also add a render device with sessions.
        let devices_changed = wake.devices.swap(false, Ordering::AcqRel);
        if devices_changed {
            watch.watch_sessions();
            if !use_split {
                follow_default(
                    &enumerator,
                    true,
                    &mut desktop_id,
                    &mut desktop_loopback,
                    || open_desktop(&enumerator, event),
                );
            }
            follow_default(&enumerator, false, &mut mic_id, &mut mic, || {
                WasapiStream::open_endpoint(&enumerator, false, MIC_NODE_ID, event)
            });
        }

        let sessions_changed = wake.sessions.swap(false, Ordering::AcqRel);
        if use_split
            && (dirty
                || sessions_changed
                || devices_changed
                || last_scan.elapsed() >= SESSION_RESCAN_INTERVAL)
        {
            sync_app_streams(
                &enumerator,
                &current_rules,
                mic.is_some(),
                &nodes,
                &mut app_streams,
                &mut failed_pids,
                event,
            );
            last_scan = Instant::now();
        }

        // A failed desktop or mic stream ends the thread, so `is_running`
        // turns false and the caller starts the capture again.
        if let Some(ref lb) = desktop_loopback {
            match lb.drain(&Track::Desktop, &chunks, false) {
                DrainStatus::Ok => {}
                DrainStatus::Disconnected => break,
                DrainStatus::Failed(e) => {
                    return Err(AudioError::Wasapi(format!("desktop loopback: {e}")));
                }
            }
        }
        let mut failed_apps = Vec::new();
        for (pid, app) in &app_streams {
            match app.stream.drain(&app.track, &chunks, true) {
                DrainStatus::Ok => {}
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
                DrainStatus::Ok => {}
                DrainStatus::Disconnected => break,
                DrainStatus::Failed(e) => {
                    return Err(AudioError::Wasapi(format!("microphone: {e}")));
                }
            }
        }
        unsafe { WaitForSingleObject(event, WAIT_MS) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
