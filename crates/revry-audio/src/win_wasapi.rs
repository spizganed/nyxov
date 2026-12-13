//! Windows WASAPI audio capture (system loopback + default microphone).

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eCapture, eConsole,
    eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

use crate::graph::NodeInfo;
use crate::mixer::{CHANNELS, SAMPLE_RATE};
use crate::monotonic_ns;
use crate::rules::{RoutingRules, Track};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// Samples of one captured stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioChunk {
    /// Source id for the mixer (`1` = desktop loopback, `2` = microphone).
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
    thread: Option<JoinHandle<()>>,
    nodes: Arc<Mutex<Vec<NodeInfo>>>,
}

impl AudioCapture {
    pub fn start(rules: RoutingRules, chunks: SyncSender<AudioChunk>) -> Result<Self, AudioError> {
        let stop = Arc::new(AtomicBool::new(false));
        let shared_rules = Arc::new(Mutex::new(rules));
        let nodes = Arc::new(Mutex::new(Vec::new()));

        let stop_bg = Arc::clone(&stop);
        let rules_bg = Arc::clone(&shared_rules);
        let thread = thread::Builder::new()
            .name("revry-wasapi".into())
            .spawn(move || {
                if let Err(e) = run_wasapi(stop_bg, rules_bg, chunks) {
                    log::error!("WASAPI capture stopped: {e}");
                }
            })
            .map_err(|_| AudioError::Thread)?;

        Ok(Self {
            stop,
            rules: shared_rules,
            thread: Some(thread),
            nodes,
        })
    }

    pub fn set_focus(&self, _app: Option<String>) {}

    pub fn set_rules(&self, rules: RoutingRules) {
        if let Ok(mut g) = self.rules.lock() {
            *g = rules;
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

struct WasapiStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    node_id: u32,
}

impl WasapiStream {
    fn open(
        enumerator: &IMMDeviceEnumerator,
        loopback: bool,
        node_id: u32,
    ) -> Result<Self, AudioError> {
        let flow = if loopback { eRender } else { eCapture };
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
            .map_err(|e| AudioError::Wasapi(format!("GetDefaultAudioEndpoint: {e}")))?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| AudioError::Wasapi(format!("Activate IAudioClient: {e}")))?;

        let channels = CHANNELS as u16;
        let bits = 32u16;
        let block_align = channels * (bits / 8);
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: channels,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: bits,
            cbSize: 0,
        };

        let mut flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if loopback {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }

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

    fn drain(&self, track: &Track, chunks: &SyncSender<AudioChunk>) -> bool {
        let mut got_any = false;
        loop {
            let packet_frames = match unsafe { self.capture.GetNextPacketSize() } {
                Ok(n) if n > 0 => n,
                _ => break,
            };
            let _ = packet_frames;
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
            let pts_ns = monotonic_ns();
            let samples = if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0
                || data_ptr.is_null()
            {
                vec![0.0f32; sample_count]
            } else {
                // SAFETY: WASAPI guarantees `num_frames * CHANNELS` valid f32 samples until ReleaseBuffer.
                unsafe { std::slice::from_raw_parts(data_ptr as *const f32, sample_count) }.to_vec()
            };
            let _ = unsafe { self.capture.ReleaseBuffer(num_frames) };

            if !samples.is_empty() {
                got_any = true;
                match chunks.try_send(AudioChunk {
                    node_id: self.node_id,
                    track: track.clone(),
                    pts_ns,
                    samples,
                }) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => return false,
                }
            }
        }
        got_any
    }
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

fn run_wasapi(
    stop: Arc<AtomicBool>,
    rules: Arc<Mutex<RoutingRules>>,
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

    let loopback = match WasapiStream::open(&enumerator, true, 1) {
        Ok(s) => Some(s),
        Err(e) => {
            log::warn!("WASAPI loopback unavailable: {e}");
            None
        }
    };
    let mic = match WasapiStream::open(&enumerator, false, 2) {
        Ok(s) => Some(s),
        Err(e) => {
            log::info!("WASAPI microphone unavailable: {e}");
            None
        }
    };

    if loopback.is_none() && mic.is_none() {
        return Err(AudioError::Wasapi("no audio endpoints available".into()));
    }

    while !stop.load(Ordering::Relaxed) {
        let mut active = false;
        let _ = &rules;
        if let Some(ref lb) = loopback {
            active |= lb.drain(&Track::Desktop, &chunks);
        }
        if let Some(ref m) = mic {
            active |= m.drain(&Track::Mic, &chunks);
        }
        if !active {
            thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}
