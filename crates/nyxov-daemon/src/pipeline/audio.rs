//! The audio threads: PipeWire capture, mixing and encoding.

use super::*;

/// An audio capture that ran this long counts as good: the retry delay
/// starts over.
const AUDIO_PROVEN: Duration = Duration::from_secs(10);

/// How often the audio thread looks at the stop flag and the capture.
const AUDIO_POLL: Duration = Duration::from_millis(100);

/// Runs the PipeWire audio capture until the pipeline stops. A failed
/// start (PipeWire is not up yet at login) or a capture that stops by
/// itself starts again after the [`Backoff`] delay. Until then the tracks
/// stay silent.
pub(super) fn audio_capture(
    routing: &RoutingRules,
    chunks: &SyncSender<AudioChunk>,
    flags: &Flags,
) {
    let stopped = || flags.stop.load(Ordering::Relaxed);
    let mut backoff = Backoff::default();
    while !stopped() {
        if backoff.ready(Instant::now()) {
            match AudioCapture::start(routing.clone(), chunks.clone()) {
                Ok(capture) => {
                    let started = Instant::now();
                    while !stopped() && capture.is_running() {
                        *lock(&flags.mic) = capture.mic_status();
                        if started.elapsed() >= AUDIO_PROVEN {
                            flags.audio_failing.store(false, Ordering::Relaxed);
                        }
                        std::thread::sleep(AUDIO_POLL);
                    }
                    *lock(&flags.mic) = MicStatus::Off;
                    if stopped() {
                        capture.stop();
                        return;
                    }
                    if started.elapsed() >= AUDIO_PROVEN {
                        backoff.reset();
                    }
                    let delay = backoff.fail(Instant::now());
                    log::warn!("audio capture stopped; next try in {} s", delay.as_secs());
                }
                Err(e) => {
                    let delay = backoff.fail(Instant::now());
                    log::warn!(
                        "audio capture: {e}; audio tracks stay silent; next try in {} s",
                        delay.as_secs()
                    );
                }
            }
            if backoff.lasting() {
                flags.audio_failing.store(true, Ordering::Relaxed);
            }
        }
        std::thread::sleep(AUDIO_POLL);
    }
}

/// Silent blocks in a row before a track reuses its last silent packet.
/// In this time the Opus encoder state settles on silence (the encoder
/// looks 6.5 ms ahead), so all later silent packets are the same.
const SILENCE_SETTLE_BLOCKS: u32 = 5;

/// Time without sound after which a dynamic track's encoder closes. The
/// track goes on with silent packets and opens again on its old stream
/// when the app plays again.
const AUDIO_IDLE_CLOSE: Duration = Duration::from_secs(5 * 60);

/// A dynamic track that starts this early gets silence from the start of the
/// other tracks: the capture needs about 80 ms to find an app that plays
/// already, and some editors ignore the start time of a track.
const FILL_START_NS: i64 = 500_000_000;

/// One audio track and its encoder. Every block gives one packet, so the
/// track has no gaps: a player that plays the packets back to back stays
/// in sync with the video.
pub(super) struct AudioTrack {
    track: Track,
    /// `None` while the encoder of a quiet dynamic track is closed.
    pub(super) enc: Option<AudioEncoder>,
    /// When the track last had sound.
    last_sound: Instant,
    /// Silent blocks in a row.
    silent_run: u32,
    /// Packet `pts` minus block time (µs): the encoder delay.
    delay: Option<i64>,
    /// A packet of the settled encoder for a silent block. A silent block
    /// reuses it with no encode: a track with no sound costs almost no CPU.
    silence: Option<EncodedPacket>,
}

impl AudioTrack {
    pub(super) fn new(track: Track, enc: Option<AudioEncoder>) -> Self {
        Self {
            track,
            enc,
            last_sound: Instant::now(),
            silent_run: 0,
            delay: None,
            silence: None,
        }
    }

    pub(super) fn encode(
        &mut self,
        pts_ns: i64,
        samples: &[f32],
    ) -> Result<Vec<EncodedPacket>, String> {
        if samples.iter().all(|s| *s == 0.0) {
            self.silent_run = self.silent_run.saturating_add(1);
        } else {
            self.silent_run = 0;
            self.last_sound = Instant::now();
        }
        let settled = self.silent_run > SILENCE_SETTLE_BLOCKS || self.enc.is_none();
        let mut packets = match (&self.silence, self.enc.as_mut()) {
            (Some(p), _) if settled => vec![p.clone()],
            (_, Some(enc)) => enc.encode(pts_ns, samples).map_err(|e| e.to_string())?,
            (_, None) => return Ok(Vec::new()),
        };
        // The packet of a block starts the encoder delay before the block.
        // The encoder stamps it right only for gapless input: after a
        // silent run it stamps the first packet at the end of its last
        // input, back in time.
        if let [p] = packets.as_mut_slice() {
            let block_us = pts_ns / 1000;
            let shift = block_us + *self.delay.get_or_insert(p.pts - block_us) - p.pts;
            p.pts += shift;
            p.dts += shift;
            if self.silent_run >= SILENCE_SETTLE_BLOCKS && self.silence.is_none() {
                self.silence = Some(p.clone());
            }
        }
        Ok(packets)
    }
}

/// Opens the encoder of a dynamic track on its first sound. A track that
/// closed before continues its old stream, so a clip has one stream per app.
pub(super) fn open_dynamic(
    handle: &BufferHandle,
    stream_of: &mut HashMap<Track, usize>,
    track: &Track,
    bitrate: u32,
) -> Result<AudioEncoder, nyxov_encode::EncodeError> {
    let mut streams = lock(&handle.streams);
    let next = streams.len();
    let stream_index = *stream_of.get(track).unwrap_or(&next);
    let enc = AudioEncoder::open_live(bitrate, stream_index, track.title())?;
    if stream_index == next {
        streams.push(Some(enc.stream_params().clone()));
        lock(&handle.audible).push(i64::MIN);
        lock(&handle.levels).push(0.0);
        stream_of.insert(track.clone(), stream_index);
    }
    log::info!(
        "audio: opened track '{}' (stream {stream_index})",
        track.title()
    );
    Ok(enc)
}

pub(super) struct AudioOpts {
    pub(super) bitrate: u32,
    pub(super) dynamic: bool,
    pub(super) mic_noise_suppression: bool,
}

pub(super) fn audio_loop(
    rx: &Receiver<AudioChunk>,
    tracks: &[Track],
    encoders: Vec<(Track, AudioEncoder)>,
    opts: AudioOpts,
    handle: &BufferHandle,
    flags: &Flags,
) {
    let origin = nyxov_audio::monotonic_ns();
    let mut mixer = Mixer::new(tracks, origin, MIX_LATENCY_NS).with_dynamic(opts.dynamic);
    let mut denoiser = opts
        .mic_noise_suppression
        .then(nyxov_audio::MicDenoiser::new);
    let mut outs: Vec<AudioTrack> = encoders
        .into_iter()
        .map(|(track, enc)| AudioTrack::new(track, Some(enc)))
        .collect();
    // The stream of each dynamic track opened so far.
    let mut stream_of = HashMap::new();
    let mut err_log = RateLog::new(Duration::from_secs(5));
    while !flags.stop.load(Ordering::Relaxed) {
        // Sleep until the next block is ready, then take all chunks that
        // came. One wake-up for each block, not one for each chunk. The
        // channel holds more chunks than come in one block time. Without a
        // source, the tracks stay silent but continuous.
        let wait = mixer.next_ready_ns() - nyxov_audio::monotonic_ns();
        std::thread::sleep(Duration::from_nanos(wait.clamp(0, 200_000_000) as u64));
        while let Ok(mut c) = rx.try_recv() {
            if c.track == Track::Mic
                && let Some(d) = denoiser.as_mut()
            {
                d.process(&mut c.samples);
            }
            if c.track == Track::Mic {
                nyxov_audio::voice::feed(&c.samples);
            }
            mixer.push(c.node_id, c.track, c.pts_ns, &c.samples);
        }
        for block in mixer.pop_ready(nyxov_audio::monotonic_ns()) {
            let audible = block.samples.iter().any(|s| *s != 0.0);
            let ix = match outs.iter().position(|t| t.track == block.track) {
                Some(ix) => ix,
                // A dynamic track starts on its first sound.
                None if opts.dynamic && audible => {
                    outs.push(AudioTrack::new(block.track.clone(), None));
                    outs.len() - 1
                }
                None => continue,
            };
            // A dynamic track opens its encoder (again) on sound.
            if audible && outs[ix].enc.is_none() {
                let first = !stream_of.contains_key(&block.track);
                match open_dynamic(handle, &mut stream_of, &block.track, opts.bitrate) {
                    Ok(enc) => {
                        outs[ix].enc = Some(enc);
                        if first && block.pts_ns - origin <= FILL_START_NS {
                            let silence = vec![0.0; block.samples.len()];
                            for pts in
                                (origin..block.pts_ns).step_by(nyxov_audio::BLOCK_NS as usize)
                            {
                                match outs[ix].encode(pts, &silence) {
                                    Ok(p) => p.into_iter().for_each(|p| handle.buffer.push(p)),
                                    Err(e) => err_log
                                        .log(|n| log::warn!("audio: encode: {e} (+{n} more)")),
                                }
                            }
                        }
                    }
                    Err(e) => err_log.log(|n| {
                        log::warn!(
                            "audio: open track '{}': {e} (+{n} more)",
                            block.track.title()
                        )
                    }),
                }
            }
            if opts.dynamic {
                let ms = if audible {
                    block.samples.iter().map(|s| s * s).sum::<f32>() / block.samples.len() as f32
                } else {
                    0.0
                };
                if let Some(&stream) = stream_of.get(&block.track)
                    && let Some(l) = lock(&handle.levels).get_mut(stream)
                {
                    // 20 ms blocks: about one second to settle.
                    *l += (ms - *l) / 50.0;
                }
            }
            match outs[ix].encode(block.pts_ns, &block.samples) {
                Ok(packets) => {
                    if audible
                        && let Some(p) = packets.last()
                        && let Some(t) = lock(&handle.audible).get_mut(p.stream_index)
                    {
                        *t = (*t).max(p.pts);
                    }
                    packets.into_iter().for_each(|p| handle.buffer.push(p));
                }
                Err(e) => err_log.log(|n| log::warn!("audio: encode: {e} (+{n} more)")),
            }
        }
        // Close the encoders of dynamic tracks that stayed silent too long.
        // They go on with the silent packet.
        for t in &mut outs {
            if t.enc.is_some()
                && t.silence.is_some()
                && !tracks.contains(&t.track)
                && t.last_sound.elapsed() >= AUDIO_IDLE_CLOSE
            {
                t.enc = None;
                log::info!(
                    "audio: closed the encoder of '{}' after {} min without sound",
                    t.track.title(),
                    AUDIO_IDLE_CLOSE.as_secs() / 60
                );
            }
        }
    }
}
