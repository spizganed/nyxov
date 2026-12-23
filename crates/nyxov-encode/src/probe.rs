//! Live encoder probe.
//!
//! FFmpeg does not show `NV_ENC_CAPS_*` or the VA-API config attributes
//! (a failed open is the signal). The probe opens a small encoder for each
//! codec and sees whether it opens. It returns [`EncoderCaps`], which `nyxov-core`
//! maps to a profile generation.
//!
//! Every open closes before the next one starts, and the probe runs before
//! the recording encoder opens. This keeps at most one NVENC session open,
//! which the NVIDIA 620 driver needs (see the lock in `tests/hardware.rs`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use nyxov_core::Vendor;
use nyxov_core::gpu::{EncoderCaps, PciGpu, driver_too_old, ranked_gpus};

use crate::backend::{Backend, Candidate, Codec, EncoderOptions, encoder_name, hw_backend};
use crate::encoder::Encoder;

/// Size of the probe encoder. Above the minimum of every encoder: AMD
/// VCN 5 (RX 9000) wants a width of 384 for HEVC and 320 for AV1.
const SIZE: u32 = 512;
/// The most B-frames that a profile asks for. The probe tests up to here.
const MAX_PROBED_BFRAMES: u32 = 2;

/// Probe results of this process, per vendor and render GPU. "No encoder"
/// is not one: a cold driver can answer later.
type ProbeKey = (Vendor, Option<(u16, u16)>);
static CACHE: Mutex<Vec<(ProbeKey, EncoderCaps)>> = Mutex::new(Vec::new());

/// Maximum time to wait for the out-of-process encoder probe before killing it.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Time before the second try of [`select_gpu_patiently`].
const RETRY_AFTER: Duration = Duration::from_secs(3);

/// Probe the encoders of the GPU `vendor` on the GPU from
/// [`crate::gpu::set_render_gpu`].
///
/// Runs the probe in an isolated `nyxov-daemon --probe-encoder` child process
/// (with a 10 s timeout) when the daemon binary is available, so a crashing or
/// hanging GPU driver cannot take down the daemon or UI. Falls back to
/// in-process probing when running inside a standalone test binary.
pub fn probe(vendor: Vendor) -> Option<EncoderCaps> {
    let key = (vendor, crate::gpu::render_gpu());
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, caps)) = cache.iter().find(|(k, _)| *k == key) {
        return Some(*caps);
    }
    let caps = match probe_subprocess(vendor, key.1) {
        Ok(caps) => caps,
        Err(ProbeFail::NoExe) => probe_in_process(vendor),
        Err(ProbeFail::Child) => return None,
    };
    match caps {
        Some(c) => {
            log::info!("encoder probe: {c:?}");
            cache.push((key, c));
        }
        None => log::warn!("encoder probe: no hardware encoder opened"),
    }
    caps
}

/// Run the live encoder probe directly in this process (used by the isolated
/// `--probe-encoder` child and as a fallback in unit tests).
pub fn probe_in_process(vendor: Vendor) -> Option<EncoderCaps> {
    let backend = hw_backend(vendor);
    caps_from(vendor, |codec, bframes| {
        opens(vendor, backend, codec, bframes)
    })
}

/// Serialize caps for the `--probe-encoder` child stdout protocol.
pub fn format_caps(c: &EncoderCaps) -> String {
    encode_caps("probe", c)
}

/// Parse caps from the `--probe-encoder` child stdout protocol.
pub fn parse_caps(text: &str) -> Option<EncoderCaps> {
    // A driver can print its own lines before.
    decode_caps("probe", text[text.find("probe\nh264=")?..].trim())
}

fn daemon_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if exe.file_stem().and_then(|s| s.to_str()) == Some("nyxov-daemon") {
        return Some(exe);
    }
    let name = if cfg!(windows) {
        "nyxov-daemon.exe"
    } else {
        "nyxov-daemon"
    };
    let sibling = exe.with_file_name(name);
    sibling.is_file().then_some(sibling)
}

fn vendor_arg(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Nvidia => "nvidia",
        Vendor::Amd => "amd",
        Vendor::Intel => "intel",
    }
}

/// Why the probe child gave no answer.
enum ProbeFail {
    /// The daemon binary is not available here: probe in process.
    NoExe,
    /// The child timed out, crashed or exited with an error.
    Child,
}

/// Run `nyxov-daemon --probe-encoder <vendor>` with a timeout.
/// `Ok(None)` means the probe ran and found no working encoder.
fn probe_subprocess(
    vendor: Vendor,
    pci: Option<(u16, u16)>,
) -> Result<Option<EncoderCaps>, ProbeFail> {
    let exe = daemon_exe().ok_or(ProbeFail::NoExe)?;
    let mut cmd = Command::new(exe);
    cmd.arg("--probe-encoder").arg(vendor_arg(vendor));
    if let Some((v, d)) = pci {
        cmd.arg("--probe-gpu").arg(format!("{v:04x}:{d:04x}"));
    }
    cmd.env("NYXOV_LOG", "error")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|_| ProbeFail::NoExe)?;
    // Read while it runs: a full pipe would block a driver that says a lot.
    let stderr = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut pipe) = stderr {
            let _ = pipe.read_to_end(&mut text);
        }
        String::from_utf8_lossy(&text).into_owned()
    });
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                log::warn!(
                    "encoder probe: child timed out after {} s; killing",
                    PROBE_TIMEOUT.as_secs()
                );
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProbeFail::Child);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProbeFail::Child);
            }
        }
    };
    if !status.success() {
        log::warn!("encoder probe: child exited with {status}");
        return Err(ProbeFail::Child);
    }
    if let Some(why) = driver_too_old(&errors.join().unwrap_or_default()) {
        log::warn!("encoder probe: {why}");
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    if out.trim().is_empty() {
        return Ok(None);
    }
    Ok(parse_caps(&out))
}

/// The GPU that encodes, and its caps. `first` (the config `gpu` pick) goes
/// first, then the other GPUs in [`nyxov_core::gpu::pick_gpu`] order. A GPU
/// known to have no encoder is skipped, and so is one where no encoder
/// opens (NVENC fused off on an MX laptop chip, a driver older than the
/// NVENC API of FFmpeg). `cached` uses [`probe_cached`]. Sets the render
/// GPU to the result.
///
/// `(first, None)` when no GPU encodes: the caller then encodes in
/// software.
pub fn select_gpu(
    gpus: &[PciGpu],
    first: Option<&PciGpu>,
    cached: bool,
) -> (Option<PciGpu>, Option<EncoderCaps>) {
    let (gpu, caps) = select_from(gpus, first, |g| {
        let vendor = g.vendor()?;
        let pci = (g.vendor_id, g.device_id);
        crate::gpu::set_render_gpu(Some(pci));
        if cached {
            probe_cached(vendor, pci)
        } else {
            probe(vendor)
        }
    });
    crate::gpu::set_render_gpu(gpu.map(|g| (g.vendor_id, g.device_id)));
    (gpu, caps)
}

/// [`select_gpu`] with the cache for the daemon, which keeps the answer to
/// its end. When no encoder opens it tries once more after [`RETRY_AFTER`]:
/// at login the driver can be cold.
pub fn select_gpu_patiently(
    gpus: &[PciGpu],
    first: Option<&PciGpu>,
) -> (Option<PciGpu>, Option<EncoderCaps>) {
    let hopeless = !ranked_gpus(gpus).iter().any(|g| g.has_encoder());
    select_twice(
        hopeless,
        || select_gpu(gpus, first, true),
        || {
            log::warn!("encoder probe: next try in {} s", RETRY_AFTER.as_secs());
            std::thread::sleep(RETRY_AFTER);
        },
    )
}

/// `select`, and once more after `wait` when it finds no encoder. Not when
/// it is `hopeless`: no GPU has one.
fn select_twice<T>(
    hopeless: bool,
    mut select: impl FnMut() -> (T, Option<EncoderCaps>),
    wait: impl FnOnce(),
) -> (T, Option<EncoderCaps>) {
    let first = select();
    if first.1.is_some() || hopeless {
        return first;
    }
    wait();
    select()
}

/// [`select_gpu`] with the probe as a parameter. Pure: the tests give it a
/// fake.
fn select_from(
    gpus: &[PciGpu],
    first: Option<&PciGpu>,
    mut probe: impl FnMut(&PciGpu) -> Option<EncoderCaps>,
) -> (Option<PciGpu>, Option<EncoderCaps>) {
    let mut order: Vec<&PciGpu> = first.into_iter().collect();
    order.extend(ranked_gpus(gpus).into_iter().filter(|&g| Some(g) != first));
    for &g in &order {
        if !g.has_encoder() {
            log::info!("encoder probe: {} has no video encoder", g.pci_id());
            continue;
        }
        if let Some(caps) = probe(g) {
            if let Some(f) = first.filter(|&f| f != g) {
                log::warn!(
                    "encoder probe: no encoder on {}; {} encodes",
                    f.pci_id(),
                    g.pci_id()
                );
            }
            return (Some(*g), Some(caps));
        }
        log::warn!("encoder probe: no encoder opened on {}", g.pci_id());
    }
    if !order.is_empty() {
        log::warn!("encoder probe: no GPU encoder opened; software encoding (libx264)");
    }
    (first.copied(), None)
}

fn cache_file(pci: (u16, u16)) -> String {
    format!("encoder-caps-{:04x}-{:04x}.txt", pci.0, pci.1)
}

fn cache_path(pci: (u16, u16)) -> PathBuf {
    nyxov_core::config::state_dir().join(cache_file(pci))
}

/// Driver version where reading it is cheap: the kernel release and the
/// What the cached caps depend on. Any change makes the cache a miss.
fn cache_key(pci: (u16, u16)) -> String {
    format!(
        "nyxov={}\navcodec={}\ngpu={:04x}:{:04x}\ndriver={}",
        env!("CARGO_PKG_VERSION"),
        crate::avcodec_version(),
        pci.0,
        pci.1,
        nyxov_core::gpu::driver_version(pci)
    )
}

fn encode_caps(key: &str, c: &EncoderCaps) -> String {
    format!(
        "{key}\nh264={}\nhevc={}\nav1={}\nmax_bframes={}\n",
        c.h264, c.hevc, c.av1, c.max_bframes
    )
}

/// `None` on a key mismatch or any malformed content.
fn decode_caps(key: &str, text: &str) -> Option<EncoderCaps> {
    let rest = text.strip_prefix(key)?.strip_prefix('\n')?;
    let mut lines = rest.lines();
    let mut field = |name: &str| lines.next()?.strip_prefix(name)?.strip_prefix('=');
    let h264 = field("h264")?.parse().ok()?;
    let hevc = field("hevc")?.parse().ok()?;
    let av1 = field("av1")?.parse().ok()?;
    let max_bframes = field("max_bframes")?.parse().ok()?;
    Some(EncoderCaps {
        h264,
        hevc,
        av1,
        max_bframes,
    })
}

fn read_cache(path: &Path, key: &str) -> Option<EncoderCaps> {
    decode_caps(key, &std::fs::read_to_string(path).ok()?)
}

/// [`probe`] with a cache in the state folder, keyed by GPU PCI id
/// `(vendor, device)`, driver, libavcodec and Nyxov version. A miss probes
/// and rewrites the cache. A probe with no result is not cached.
pub fn probe_cached(vendor: Vendor, pci: (u16, u16)) -> Option<EncoderCaps> {
    let (path, key) = (cache_path(pci), cache_key(pci));
    if let Some(caps) = read_cache(&path, &key) {
        log::info!("encoder probe: cached {caps:?}");
        return Some(caps);
    }
    let caps = probe(vendor)?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, encode_caps(&key, &caps)) {
        log::warn!("encoder probe: cache not written: {e}");
    }
    Some(caps)
}

/// Delete cached encoder caps so the next start probes again. Call when the
/// recording encoder fails permanently to open.
pub fn forget_cached() {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).clear();
    let dir = nyxov_core::config::state_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with("encoder-caps") && name.ends_with(".txt") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Build the caps from `opens(codec, b_frames)`. Pure: the tests give it a
/// fake. `None` when no codec opens.
fn caps_from(vendor: Vendor, mut opens: impl FnMut(Codec, u32) -> bool) -> Option<EncoderCaps> {
    let h264 = opens(Codec::H264, 0);
    let hevc = opens(Codec::Hevc, 0);
    let av1 = opens(Codec::Av1, 0);
    if !(h264 || hevc || av1) {
        return None;
    }
    // Only NVENC has a B-frame limit that profiles depend on. FFmpeg's
    // VA-API encoders open with `bf` > 0 also when the driver has no
    // B-frames (they fall back to I and P frames), so an open tells
    // nothing there; VA-API profiles use no B-frames.
    let max_bframes = if vendor == Vendor::Nvidia {
        let codec = if hevc { Codec::Hevc } else { Codec::H264 };
        (1..=MAX_PROBED_BFRAMES)
            .rev()
            .find(|&b| opens(codec, b))
            .unwrap_or(0)
    } else {
        u32::MAX
    };
    Some(EncoderCaps {
        h264,
        hevc,
        av1,
        max_bframes,
    })
}

/// `true` if the encoder opens with `b_frames` B-frames. The encoder
/// closes when this returns.
pub(crate) fn opens(vendor: Vendor, backend: Backend, codec: Codec, b_frames: u32) -> bool {
    let Some(encoder) = encoder_name(backend, codec) else {
        return false;
    };
    let options: EncoderOptions = vec![("bf", b_frames.to_string())];
    let candidate = Candidate {
        encoder,
        backend,
        codec,
        vendor,
        option_sets: vec![options],
    };
    let ok = Encoder::open(&[candidate], SIZE, SIZE, 30).is_ok();
    log::debug!("encoder probe: {encoder} bf={b_frames}: {ok}");
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: EncoderCaps = EncoderCaps {
        h264: true,
        hevc: true,
        av1: false,
        max_bframes: 2,
    };

    #[test]
    fn cache_round_trip_hits_on_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(cache_file((0x10de, 0x2684)));
        let key = cache_key((0x10de, 0x2684));
        std::fs::write(&path, encode_caps(&key, &CAPS)).unwrap();
        assert_eq!(read_cache(&path, &key), Some(CAPS));
    }

    #[test]
    fn cache_misses_on_other_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(cache_file((0x10de, 0x2684)));
        std::fs::write(&path, encode_caps(&cache_key((0x10de, 0x2684)), &CAPS)).unwrap();
        assert_eq!(read_cache(&path, &cache_key((0x10de, 0x2204))), None);
        assert_eq!(read_cache(&path, "nyxov=0.0.0"), None);
    }

    #[test]
    fn cache_misses_on_corrupt_or_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(cache_file((1, 2)));
        let key = cache_key((1, 2));
        assert_eq!(read_cache(&path, &key), None);
        for bad in [
            String::new(),
            "garbage".into(),
            format!("{key}\nh264=maybe\n"),
            format!("{key}\nh264=true\nhevc=true\n"),
        ] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(read_cache(&path, &key), None);
        }
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(read_cache(&path, &key), None);
    }

    #[test]
    fn nothing_opens_gives_none() {
        assert_eq!(caps_from(Vendor::Nvidia, |_, _| false), None);
    }

    #[test]
    fn nvidia_limit_is_the_highest_working_count() {
        let caps =
            |max: u32| caps_from(Vendor::Nvidia, |c, b| c != Codec::Av1 && b <= max).unwrap();
        assert_eq!(caps(2).max_bframes, 2);
        assert_eq!(caps(1).max_bframes, 1);
        assert_eq!(caps(0).max_bframes, 0);
        let c = caps(2);
        assert!(c.h264 && c.hevc && !c.av1);
    }

    #[test]
    fn nvidia_probes_b_frames_on_h264_without_hevc() {
        let mut seen = Vec::new();
        let c = caps_from(Vendor::Nvidia, |codec, b| {
            seen.push((codec, b));
            codec == Codec::H264
        })
        .unwrap();
        assert_eq!(c.max_bframes, 2);
        assert!(seen.contains(&(Codec::H264, 2)));
        assert!(!seen.contains(&(Codec::Hevc, 2)));
    }

    fn gpu(vendor_id: u16, device_id: u16, vram_bytes: Option<u64>) -> PciGpu {
        PciGpu {
            vendor_id,
            device_id,
            vram_bytes,
        }
    }

    #[test]
    fn a_gpu_without_an_encoder_hands_over_to_the_next() {
        // Laptop: Intel iGPU + an NVIDIA chip whose NVENC does not open
        // (unknown ID, so it ranks first and the probe decides).
        let uhd = gpu(0x8086, 0x9a49, None);
        let nv = gpu(0x10de, 0x1c90, None);
        let gpus = [uhd, nv];
        let mut probed = Vec::new();
        let (g, c) = select_from(&gpus, Some(&nv), |g| {
            probed.push(g.vendor_id);
            (g.vendor_id == 0x8086).then_some(CAPS)
        });
        assert_eq!((g, c), (Some(uhd), Some(CAPS)));
        assert_eq!(probed, [0x10de, 0x8086]);
        // A known part without NVENC (MX450) is not probed at all.
        let mx450 = gpu(0x10de, 0x1f97, None);
        let mut probed = Vec::new();
        let (g, _) = select_from(&[mx450, uhd], Some(&mx450), |g| {
            probed.push(g.device_id);
            Some(CAPS)
        });
        assert_eq!(g, Some(uhd));
        assert_eq!(probed, [0x9a49]);
        // The first GPU that opens wins; the rest are not probed.
        let mut n = 0;
        let (g, _) = select_from(&gpus, Some(&nv), |_| {
            n += 1;
            Some(CAPS)
        });
        assert_eq!((g, n), (Some(nv), 1));
    }

    #[test]
    fn no_encoder_anywhere_keeps_the_gpu_without_caps() {
        // RX 6500 XT alone: software encoding on it.
        let navi24 = gpu(0x1002, 0x743f, Some(4 << 30));
        let (g, c) = select_from(&[navi24], Some(&navi24), |_| Some(CAPS));
        assert_eq!((g, c), (Some(navi24), None));
        let nv = gpu(0x10de, 0x1c90, None);
        let (g, c) = select_from(&[nv], Some(&nv), |_| None);
        assert_eq!((g, c), (Some(nv), None));
        assert_eq!(select_from(&[], None, |_| Some(CAPS)), (None, None));
    }

    #[test]
    fn a_cold_driver_gets_a_second_try() {
        // The answers of the tries, then the picked caps, tries and waits.
        let run = |hopeless, answers: [Option<EncoderCaps>; 2]| {
            let (mut tries, mut waits) = (0, 0);
            let select = || {
                tries += 1;
                ((), answers[tries - 1])
            };
            let ((), caps) = select_twice(hopeless, select, || waits += 1);
            (caps, tries, waits)
        };
        assert_eq!(run(false, [None, Some(CAPS)]), (Some(CAPS), 2, 1));
        assert_eq!(run(false, [None, None]), (None, 2, 1));
        // An encoder at once, or a GPU without one: no wait.
        assert_eq!(run(false, [Some(CAPS), None]), (Some(CAPS), 1, 0));
        assert_eq!(run(true, [None, Some(CAPS)]), (None, 1, 0));
    }

    #[test]
    fn vaapi_does_not_probe_b_frames() {
        let mut calls = 0;
        let c = caps_from(Vendor::Amd, |codec, _| {
            calls += 1;
            codec != Codec::Av1
        })
        .unwrap();
        assert_eq!(calls, 3);
        assert_eq!(c.max_bframes, u32::MAX);
        assert!(!c.av1);
    }
}
