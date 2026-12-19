//! Live encoder probe.
//!
//! FFmpeg does not show `NV_ENC_CAPS_*` or the VA-API config attributes
//! (a failed open is the signal). The probe opens a small encoder for each
//! codec and sees whether it opens. It returns [`EncoderCaps`], which `revry-core`
//! maps to a profile generation.
//!
//! Every open closes before the next one starts, and the probe runs before
//! the recording encoder opens. This keeps at most one NVENC session open,
//! which the NVIDIA 620 driver needs (see the lock in `tests/hardware.rs`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use revry_core::Vendor;
use revry_core::gpu::EncoderCaps;

use crate::backend::{Backend, Candidate, Codec, EncoderOptions, encoder_name, hw_backend};
use crate::encoder::Encoder;

/// Size of the probe encoder. Above the minimum of every encoder.
const SIZE: u32 = 256;
/// The most B-frames that a profile asks for. The probe tests up to here.
const MAX_PROBED_BFRAMES: u32 = 2;

static CACHE: OnceLock<Option<EncoderCaps>> = OnceLock::new();

/// Probe the encoders of the GPU `vendor`.
///
/// Runs the probe once per process and keeps the result. `None` when no
/// hardware encoder opens (no GPU, no driver, or an FFmpeg without the
/// encoders). Call it before the first recording encoder opens. The first
/// call decides the result: a process has one encoding GPU.
pub fn probe(vendor: Vendor) -> Option<EncoderCaps> {
    *CACHE.get_or_init(|| {
        let backend = hw_backend(vendor);
        let caps = caps_from(vendor, |codec, bframes| {
            opens(vendor, backend, codec, bframes)
        });
        match &caps {
            Some(c) => log::info!("encoder probe: {c:?}"),
            None => log::warn!("encoder probe: no hardware encoder opened"),
        }
        caps
    })
}

const CACHE_FILE: &str = "encoder-caps.txt";

fn cache_path() -> PathBuf {
    revry_core::config::state_dir().join(CACHE_FILE)
}

/// Driver version where reading it is cheap: the kernel release and the
/// What the cached caps depend on. Any change makes the cache a miss.
fn cache_key(pci: (u16, u16)) -> String {
    format!(
        "revry={}\navcodec={}\ngpu={:04x}:{:04x}\ndriver={}",
        env!("CARGO_PKG_VERSION"),
        crate::avcodec_version(),
        pci.0,
        pci.1,
        revry_core::gpu::driver_version(pci)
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
/// `(vendor, device)`, driver, libavcodec and Revry version. A miss probes
/// and rewrites the cache. A probe with no result is not cached.
pub fn probe_cached(vendor: Vendor, pci: (u16, u16)) -> Option<EncoderCaps> {
    let (path, key) = (cache_path(), cache_key(pci));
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

/// Delete the cache so the next start probes again. Call when the
/// recording encoder fails to open.
pub fn forget_cached() {
    let _ = std::fs::remove_file(cache_path());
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
    // Only NVENC has a B-frame limit that profiles depend on. VA-API
    // profiles use no B-frames.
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
fn opens(vendor: Vendor, backend: Backend, codec: Codec, b_frames: u32) -> bool {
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
        let path = dir.path().join(CACHE_FILE);
        let key = cache_key((0x10de, 0x2684));
        std::fs::write(&path, encode_caps(&key, &CAPS)).unwrap();
        assert_eq!(read_cache(&path, &key), Some(CAPS));
    }

    #[test]
    fn cache_misses_on_other_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
        std::fs::write(&path, encode_caps(&cache_key((0x10de, 0x2684)), &CAPS)).unwrap();
        assert_eq!(read_cache(&path, &cache_key((0x10de, 0x2204))), None);
        assert_eq!(read_cache(&path, "revry=0.0.0"), None);
    }

    #[test]
    fn cache_misses_on_corrupt_or_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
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
