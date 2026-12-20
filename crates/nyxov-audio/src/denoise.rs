//! Optional RNNoise microphone noise suppression via `nnnoiseless`.
//!
//! `nnnoiseless::DenoiseState` operates on 480-sample (10 ms at 48 kHz) `f32`
//! frames scaled to the `i16` range `[-32768.0, 32767.0]`, not `[-1.0, 1.0]`.
//! This wrapper scales in/out and buffers arbitrary block sizes with a fixed
//! one-frame (10 ms) delay so the output always matches the input length.

use std::collections::VecDeque;

use nnnoiseless::DenoiseState;

use crate::mixer::CHANNELS;

/// Number of mono samples per RNNoise frame (10 ms at 48 kHz).
pub const FRAME_SIZE: usize = DenoiseState::FRAME_SIZE;

const SCALE_IN: f32 = 32_768.0;
const SCALE_OUT: f32 = 1.0 / 32_768.0;

struct ChannelDenoiser {
    state: Box<DenoiseState<'static>>,
    in_buf: Vec<f32>,
    out_buf: VecDeque<f32>,
    frame_out: [f32; FRAME_SIZE],
}

impl ChannelDenoiser {
    fn new() -> Self {
        let mut out_buf = VecDeque::with_capacity(FRAME_SIZE * 2);
        out_buf.resize(FRAME_SIZE, 0.0);
        Self {
            state: DenoiseState::new(),
            in_buf: Vec::with_capacity(FRAME_SIZE * 2),
            out_buf,
            frame_out: [0.0; FRAME_SIZE],
        }
    }

    #[inline]
    fn push(&mut self, sample: f32) {
        self.in_buf.push(sample * SCALE_IN);
        if self.in_buf.len() == FRAME_SIZE {
            let input: &[f32; FRAME_SIZE] = self
                .in_buf
                .as_slice()
                .try_into()
                .expect("in_buf has exactly FRAME_SIZE samples");
            self.state.process_frame(&mut self.frame_out, input);
            self.in_buf.clear();
            self.out_buf
                .extend(self.frame_out.iter().map(|s| s * SCALE_OUT));
        }
    }

    #[inline]
    fn pop(&mut self) -> f32 {
        self.out_buf.pop_front().unwrap_or(0.0)
    }
}

/// Stereo interleaved RNNoise denoiser (one `DenoiseState` per channel).
///
/// Only construct this when microphone noise suppression is enabled so the
/// disabled path allocates nothing and runs zero extra code.
pub struct MicDenoiser {
    channels: [ChannelDenoiser; CHANNELS],
}

impl Default for MicDenoiser {
    fn default() -> Self {
        Self::new()
    }
}

impl MicDenoiser {
    pub fn new() -> Self {
        Self {
            channels: std::array::from_fn(|_| ChannelDenoiser::new()),
        }
    }

    /// Denoise interleaved stereo `[-1.0, 1.0]` samples in place.
    ///
    /// Preserves the exact sample count for any block length.
    pub fn process(&mut self, samples: &mut [f32]) {
        for frame in samples.as_chunks_mut::<CHANNELS>().0 {
            for (ch, s) in self.channels.iter_mut().zip(frame.iter_mut()) {
                ch.push(*s);
                *s = ch.pop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
        (sum_sq / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn arbitrary_block_sizes_preserve_length() {
        let mut d = MicDenoiser::new();
        let sizes = [0, 1, 7, 13, 128, 479, 480, 481, 960, 1023, 2048];
        for (i, &frames) in sizes.iter().enumerate() {
            let mut buf = vec![0.05 * ((i as f32) % 3.0); frames * CHANNELS];
            let orig_len = buf.len();
            d.process(&mut buf);
            assert_eq!(buf.len(), orig_len, "frames={frames}");
            assert!(buf.iter().all(|s| s.is_finite()), "frames={frames}");
        }
    }

    #[test]
    fn broadband_white_noise_is_attenuated() {
        let mut d = MicDenoiser::new();
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let u = (state as f32) / (u64::MAX as f32);
            (u * 2.0 - 1.0) * 0.02
        };

        // Feed 2 seconds (200 RNNoise frames) of white noise in 20 ms blocks.
        let mut in_tail = Vec::new();
        let mut out_tail = Vec::new();
        for i in 0..100 {
            let mut block = vec![0.0f32; 960 * CHANNELS];
            for frame in block.as_chunks_mut::<CHANNELS>().0 {
                let s = next();
                frame[0] = s;
                frame[1] = s;
            }
            if i >= 75 {
                in_tail.extend_from_slice(&block);
            }
            d.process(&mut block);
            if i >= 75 {
                out_tail.extend_from_slice(&block);
            }
        }
        let in_rms = rms(&in_tail);
        let out_rms = rms(&out_tail);
        assert!(
            out_rms < in_rms * 0.8,
            "expected RNNoise to attenuate white noise: in_rms={in_rms:.5}, out_rms={out_rms:.5}"
        );
    }

    #[test]
    fn silence_stays_near_zero() {
        let mut d = MicDenoiser::new();
        for _ in 0..20 {
            let mut block = vec![0.0f32; 480 * CHANNELS];
            d.process(&mut block);
            let peak = block.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak < 1e-4, "expected silence near zero, got peak={peak}");
        }
    }
}
