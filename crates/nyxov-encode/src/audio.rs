//! Audio encoders on FFmpeg: `libopus` (Opus) and native `aac` (AAC-LC).

use std::sync::Arc;

use ff::format::Sample;
use ff::format::sample::Type as SampleType;
use ff::{ChannelLayout, Dictionary, Rational, Rescale, codec, encoder, frame};
use ffmpeg_next as ff;

use crate::frame::{EncodedPacket, TIME_BASE_DEN};
use crate::{EncodeError, StreamParams, init};

/// Sample rate of the audio input and of the Opus stream.
pub const AUDIO_RATE: i32 = 48_000;
/// Interleaved input channels.
pub const AUDIO_CHANNELS: usize = 2;
/// Frames in one input block: 20 ms.
pub const AUDIO_FRAME: usize = 960;
/// Default bitrate of one track in bit/s.
pub const DEFAULT_AUDIO_BITRATE: u32 = 128_000;
/// Frame size of FFmpeg's native AAC-LC encoder when it reports 0.
const AAC_DEFAULT_FRAME: usize = 1024;

/// Output codec of [`AudioEncoder`] and `Mixer`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioCodec {
    /// Opus via `libopus`. Used for live replay clips, recordings, MKV and WebM.
    #[default]
    Opus,
    /// AAC-LC via FFmpeg's native `aac` encoder. Used for MP4 sharing exports.
    Aac,
}

impl AudioCodec {
    /// Default audio codec for a container: AAC-LC for MP4 (broadest playback
    /// on Discord, Safari and phones), Opus for MKV and WebM.
    pub(crate) fn for_container(container: crate::mux::Container) -> Self {
        if container == crate::mux::Container::Mp4 {
            Self::Aac
        } else {
            Self::Opus
        }
    }

    /// Resolve an explicit choice against the container. WebM only supports
    /// Opus, so it always uses Opus.
    pub(crate) fn resolve(container: crate::mux::Container, choice: Option<Self>) -> Self {
        if container == crate::mux::Container::WebM {
            Self::Opus
        } else {
            choice.unwrap_or_else(|| Self::for_container(container))
        }
    }
}

/// An open audio encoder for one track (Opus or AAC-LC).
///
/// Input: blocks of `AUDIO_FRAME` interleaved F32 stereo frames at 48 kHz.
/// Output: packets with times in microseconds, like the video packets, so
/// the replay buffer compares times of all streams directly.
pub struct AudioEncoder {
    enc: encoder::Audio,
    codec: AudioCodec,
    stream_index: usize,
    params: StreamParams,
    /// Encoder input frame size in samples (1024 for native AAC-LC).
    frame_size: usize,
    /// Pending planar samples for AAC-LC (re-framed from 960 to 1024).
    pending_l: Vec<f32>,
    pending_r: Vec<f32>,
    /// PTS (in `sample_tb`) of the next AAC-LC frame to send.
    next_pts: Option<i64>,
}

fn sample_tb() -> Rational {
    Rational(1, AUDIO_RATE)
}

impl AudioEncoder {
    /// Open libopus at its default compression level (10), for exports.
    /// `stream_index` goes into each packet; `title` goes into the
    /// container track name.
    pub fn open(bitrate: u32, stream_index: usize, title: &str) -> Result<Self, EncodeError> {
        Self::open_at(AudioCodec::Opus, bitrate, stream_index, title, None)
    }

    /// Open `codec` (`libopus` at default compression level, or native `aac`
    /// AAC-LC), for exports.
    pub fn open_with_codec(
        codec: AudioCodec,
        bitrate: u32,
        stream_index: usize,
        title: &str,
    ) -> Result<Self, EncodeError> {
        Self::open_at(codec, bitrate, stream_index, title, None)
    }

    /// Open libopus for the live replay tracks: compression level 5. The
    /// CS2 bench (2026-12-19, 6 tracks) cut Opus CPU by 31% against level
    /// 10; at the live bitrate the two sound the same.
    pub fn open_live(bitrate: u32, stream_index: usize, title: &str) -> Result<Self, EncodeError> {
        Self::open_at(AudioCodec::Opus, bitrate, stream_index, title, Some(5))
    }

    fn open_at(
        audio_codec: AudioCodec,
        bitrate: u32,
        stream_index: usize,
        title: &str,
        compression_level: Option<u8>,
    ) -> Result<Self, EncodeError> {
        init()?;
        let enc_name = match audio_codec {
            AudioCodec::Opus => "libopus",
            AudioCodec::Aac => "aac",
        };
        let codec = encoder::find_by_name(enc_name).ok_or(ff::Error::EncoderNotFound)?;
        let mut enc = codec::context::Context::new_with_codec(codec)
            .encoder()
            .audio()?;
        enc.set_rate(AUDIO_RATE);
        enc.set_channel_layout(ChannelLayout::STEREO);
        enc.set_bit_rate(bitrate as usize);
        enc.set_time_base(sample_tb());
        // The codec header goes to extradata. Matroska and MP4 need it there.
        enc.set_flags(codec::Flags::GLOBAL_HEADER);
        let mut dict = Dictionary::new();
        match audio_codec {
            AudioCodec::Opus => {
                enc.set_format(Sample::F32(SampleType::Packed));
                dict.set("frame_duration", "20");
                dict.set("application", "audio");
                if let Some(level) = compression_level {
                    dict.set("compression_level", &level.to_string());
                }
                // Debug switch for the A/B bench, e.g. NYXOV_OPUS="compression_level=0".
                if let Ok(spec) = std::env::var("NYXOV_OPUS") {
                    for (k, v) in nyxov_core::debug::parse_kv(&spec) {
                        dict.set(&k, &v);
                    }
                }
            }
            AudioCodec::Aac => {
                enc.set_format(Sample::F32(SampleType::Planar));
                dict.set("profile", "aac_low");
            }
        }
        let enc = enc.open_with(dict)?;
        let frame_size = match audio_codec {
            AudioCodec::Opus => AUDIO_FRAME,
            AudioCodec::Aac => {
                let n = enc.frame_size() as usize;
                if n > 0 { n } else { AAC_DEFAULT_FRAME }
            }
        };
        let params = StreamParams {
            parameters: codec::Parameters::from(&enc),
            time_base: Rational(1, TIME_BASE_DEN),
            title: Some(title.to_string()),
            encoder: None,
        };
        Ok(Self {
            enc,
            codec: audio_codec,
            stream_index,
            params,
            frame_size,
            pending_l: Vec::new(),
            pending_r: Vec::new(),
            next_pts: None,
        })
    }

    /// Stream parameters for the muxer.
    pub fn stream_params(&self) -> &StreamParams {
        &self.params
    }

    /// Encode one block. `pts_ns` is the time of its first frame on the
    /// clock of the video frames.
    pub fn encode(
        &mut self,
        pts_ns: i64,
        samples: &[f32],
    ) -> Result<Vec<EncodedPacket>, EncodeError> {
        if samples.len() != AUDIO_FRAME * AUDIO_CHANNELS {
            return Err(EncodeError::BadFrame(format!(
                "audio block has {} samples, needs {}",
                samples.len(),
                AUDIO_FRAME * AUDIO_CHANNELS
            )));
        }
        if self.codec == AudioCodec::Aac {
            return self.encode_aac(pts_ns, samples);
        }
        let mut f = frame::Audio::new(
            Sample::F32(SampleType::Packed),
            AUDIO_FRAME,
            ChannelLayout::STEREO,
        );
        f.set_rate(AUDIO_RATE as u32);
        let dst = f.data_mut(0);
        for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(samples) {
            *d = s.to_le_bytes();
        }
        f.set_pts(Some(
            pts_ns.rescale(Rational(1, 1_000_000_000), sample_tb()),
        ));
        self.enc.send_frame(&f)?;
        self.drain()
    }

    fn encode_aac(
        &mut self,
        pts_ns: i64,
        samples: &[f32],
    ) -> Result<Vec<EncodedPacket>, EncodeError> {
        if self.next_pts.is_none() {
            self.next_pts = Some(pts_ns.rescale(Rational(1, 1_000_000_000), sample_tb()));
        }
        for pair in samples.as_chunks::<2>().0 {
            self.pending_l.push(pair[0]);
            self.pending_r.push(pair[1]);
        }
        let mut out = Vec::new();
        while self.pending_l.len() >= self.frame_size {
            out.extend(self.send_aac_frame()?);
        }
        Ok(out)
    }

    fn send_aac_frame(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
        let n = self.frame_size;
        let mut f = frame::Audio::new(Sample::F32(SampleType::Planar), n, ChannelLayout::STEREO);
        f.set_rate(AUDIO_RATE as u32);
        f.plane_mut::<f32>(0)[..n].copy_from_slice(&self.pending_l[..n]);
        f.plane_mut::<f32>(1)[..n].copy_from_slice(&self.pending_r[..n]);
        self.pending_l.drain(..n);
        self.pending_r.drain(..n);
        let pts = self.next_pts.unwrap_or(0);
        f.set_pts(Some(pts));
        self.next_pts = Some(pts + n as i64);
        self.enc.send_frame(&f)?;
        self.drain()
    }

    /// Flush the encoder at end of stream.
    pub fn finish(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
        let mut out = Vec::new();
        if self.codec == AudioCodec::Aac && !self.pending_l.is_empty() {
            self.pending_l.resize(self.frame_size, 0.0);
            self.pending_r.resize(self.frame_size, 0.0);
            out.extend(self.send_aac_frame()?);
        }
        self.enc.send_eof()?;
        out.extend(self.drain()?);
        Ok(out)
    }

    fn drain(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
        let us = Rational(1, TIME_BASE_DEN);
        let mut out = Vec::new();
        let mut pkt = ff::Packet::empty();
        loop {
            match self.enc.receive_packet(&mut pkt) {
                Ok(()) => {
                    let pts = pkt.pts().unwrap_or(0).rescale(sample_tb(), us);
                    let duration = match pkt.duration() {
                        0 => self.frame_size as i64,
                        d => d,
                    }
                    .rescale(sample_tb(), us);
                    out.push(EncodedPacket {
                        stream_index: self.stream_index,
                        data: Arc::from(pkt.data().unwrap_or_default()),
                        pts,
                        dts: pkt.dts().map_or(pts, |d| d.rescale(sample_tb(), us)),
                        duration,
                        // Every Opus and AAC packet decodes on its own.
                        keyframe: true,
                    });
                }
                Err(ff::Error::Other { errno }) if errno == ff::util::error::EAGAIN => break,
                Err(ff::Error::Eof) => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(out)
    }
}
