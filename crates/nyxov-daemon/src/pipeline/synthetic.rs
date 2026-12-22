//! The synthetic test pattern and tones.

use super::*;

/// Size and rate of the synthetic test pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntheticVideo {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for SyntheticVideo {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
        }
    }
}

/// Fill an NV12 frame with moving diagonal bars and a sliding block.
pub fn pattern_nv12(w: usize, h: usize, i: u64, out: &mut Vec<u8>) {
    out.clear();
    out.resize(w * h + w * h.div_ceil(2), 0);
    let shift = (i * 4) as usize;
    let (y, uv) = out.split_at_mut(w * h);
    let block_x = (i as usize * 8) % w.max(1);
    for (r, row) in y.chunks_mut(w).enumerate() {
        for (c, px) in row.iter_mut().enumerate() {
            let in_block = c >= block_x && c < block_x + w / 8 && r > h / 3 && r < 2 * h / 3;
            *px = if in_block {
                235
            } else {
                (((c + r + shift) / 16 % 2) * 120 + 40) as u8
            };
        }
    }
    for (r, row) in uv.chunks_mut(w).enumerate() {
        for pair in row.as_chunks_mut::<2>().0 {
            pair[0] = (64 + (r + shift / 2) % 128) as u8;
            pair[1] = (192 - (i as usize % 128)) as u8;
        }
    }
}

pub(super) fn synthetic_video(v: SyntheticVideo, tx: &FrameTx<CapturedFrame>, flags: &Flags) {
    let period = Duration::from_nanos(1_000_000_000 / u64::from(v.fps.max(1)));
    let (w, h) = (v.width as usize, v.height as usize);
    let mut next = Instant::now();
    let mut drop_log = RateLog::new(Duration::from_secs(5));
    for i in 0u64.. {
        if flags.stop.load(Ordering::Relaxed) {
            return;
        }
        let mut bytes = Vec::new();
        pattern_nv12(w, h, i, &mut bytes);
        let frame = CapturedFrame {
            width: v.width,
            height: v.height,
            format: drm::NV12,
            spa_format: None,
            pts_ns: monotonic_ns(),
            data: FrameData::Shm {
                bytes: Arc::new(bytes),
                stride: v.width,
            },
        };
        match tx.try_send(frame) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                let total = flags.channel_full.fetch_add(1, Ordering::Relaxed) + 1;
                drop_log.log(|_| log::warn!("video: encoder is late, {total} frames dropped"));
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

pub(super) fn synthetic_audio(tracks: &[Track], tx: &SyncSender<AudioChunk>, flags: &Flags) {
    const CHUNK: usize = 480; // 10 ms
    let rate = nyxov_audio::SAMPLE_RATE as f32;
    let mut pos = 0u64;
    let start = nyxov_audio::monotonic_ns();
    let mut next = Instant::now();
    while !flags.stop.load(Ordering::Relaxed) {
        let pts = start + (pos as i64 * 1_000_000_000) / i64::from(nyxov_audio::SAMPLE_RATE);
        // `All` has no source: the mixer adds every source to it.
        for (i, track) in tracks.iter().enumerate().filter(|(_, t)| **t != Track::All) {
            let freq = 220.0 * (i as f32 + 2.0);
            let samples: Vec<f32> = (0..CHUNK)
                .flat_map(|n| {
                    let t = (pos + n as u64) as f32 / rate;
                    let s = 0.2 * (2.0 * std::f32::consts::PI * freq * t).sin();
                    [s, s]
                })
                .collect();
            let chunk = AudioChunk {
                node_id: i as u32 + 1,
                track: track.clone(),
                pts_ns: pts,
                samples,
            };
            if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(chunk) {
                return;
            }
        }
        pos += CHUNK as u64;
        next += Duration::from_millis(10);
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
    }
}
