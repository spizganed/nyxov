//! Save cue: a short chime (rodio) and an optional desktop notification.
//! Key cues: a quiet sound for the pause, record and marker keys.
//! Warnings: a desktop notification when something needs the user.
//!
//! All fail soft: no audio device, no D-Bus session or no tray icon (Windows
//! shows the notifications through it) gives one log line.

use std::num::{NonZeroU16, NonZeroU32};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::sync::{Condvar, Mutex};
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::time::Instant;

use nyxov_core::CueSound;

/// Sample rate of the chime.
pub const CHIME_RATE: u32 = 48_000;

/// One tone: the pitch glides from `from` to `to` Hz over `ms`, with a
/// linear attack of `attack` s, an exponential decay of `decay` per s,
/// and the peak `amp`. `wave` maps the phase (0..1) to -1..1.
fn tone(
    from: f32,
    to: f32,
    ms: u32,
    attack: f32,
    decay: f32,
    amp: f32,
    wave: fn(f32) -> f32,
) -> impl Iterator<Item = f32> {
    let n = (CHIME_RATE * ms / 1000) as usize;
    let mut phase = 0.0f32;
    (0..n).map(move |i| {
        let t = i as f32 / CHIME_RATE as f32;
        let freq = from + (to - from) * (i as f32 / n as f32);
        let s = amp * (t / attack).min(1.0) * (-t * decay).exp() * wave(phase);
        phase = (phase + freq / CHIME_RATE as f32).fract();
        s
    })
}

fn sine(p: f32) -> f32 {
    (std::f32::consts::TAU * p).sin()
}

/// A sine with a soft second harmonic: a brighter bell.
fn bell(p: f32) -> f32 {
    (sine(p) + 0.3 * sine(2.0 * p)) / 1.3
}

/// A square wave with the edges rounded a little.
fn square(p: f32) -> f32 {
    (sine(p) * 4.0).clamp(-1.0, 1.0)
}

/// Synthesize the save sound `sound` (mono F32 at [`CHIME_RATE`]).
/// `Off` gives no samples.
pub fn samples(sound: CueSound) -> Vec<f32> {
    match sound {
        // Two ascending tones: E6 for 80 ms, then A6 for 120 ms.
        CueSound::Chime => tone(1318.5, 1318.5, 80, 0.004, 30.0, 0.35, sine)
            .chain(tone(1760.0, 1760.0, 120, 0.004, 30.0, 0.35, sine))
            .collect(),
        // A short falling blip, like a bubble.
        CueSound::SoftPop => tone(900.0, 280.0, 90, 0.002, 40.0, 0.35, sine).collect(),
        // A crisp double tick, like a mouse button: down, then up.
        CueSound::Click => tone(1900.0, 1300.0, 45, 0.001, 70.0, 0.35, bell)
            .chain(tone(2500.0, 1900.0, 55, 0.001, 70.0, 0.35, bell))
            .collect(),
        // Three rising bell tones: C6, E6, G6.
        CueSound::Broadcast => tone(1046.5, 1046.5, 90, 0.003, 18.0, 0.33, bell)
            .chain(tone(1318.5, 1318.5, 90, 0.003, 18.0, 0.33, bell))
            .chain(tone(1568.0, 1568.0, 220, 0.003, 12.0, 0.33, bell))
            .collect(),
        // An 8-bit arpeggio: C5, G5, C6 on a square wave.
        CueSound::Retro => tone(523.25, 523.25, 60, 0.002, 6.0, 0.18, square)
            .chain(tone(783.99, 783.99, 60, 0.002, 6.0, 0.18, square))
            .chain(tone(1046.5, 1046.5, 130, 0.002, 14.0, 0.18, square))
            .collect(),
        CueSound::Off => Vec::new(),
    }
}

/// Synthesize the save chime (the `chime` preset).
pub fn chime_samples() -> Vec<f32> {
    samples(CueSound::Chime)
}

/// Synthesize the error chime: two descending lower tones (G4 for 90 ms, then D4 for 140 ms).
/// Distinct from the save chime so a failed clip is obvious without alt-tabbing.
pub fn error_chime_samples() -> Vec<f32> {
    tone(392.0, 392.0, 90, 0.005, 22.0, 0.35, sine)
        .chain(tone(293.7, 293.7, 140, 0.005, 22.0, 0.35, sine))
        .collect()
}

/// What a press of the pause, record or marker key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCue {
    Pause,
    Resume,
    RecordStart,
    RecordStop,
    Marker,
}

/// Synthesize the sound of a key: quieter than the save sounds. Up means on,
/// down means off; two steps for the buffer, one glide for a recording, one tone for a marker.
pub fn key_samples(cue: KeyCue) -> Vec<f32> {
    let steps = |a, b| {
        tone(a, a, 60, 0.004, 30.0, 0.2, sine)
            .chain(tone(b, b, 90, 0.004, 30.0, 0.2, sine))
            .collect()
    };
    let glide = |a, b| tone(a, b, 160, 0.004, 14.0, 0.2, sine).collect();
    match cue {
        KeyCue::Pause => steps(880.0, 587.3),
        KeyCue::Resume => steps(587.3, 880.0),
        KeyCue::RecordStart => glide(500.0, 1000.0),
        KeyCue::RecordStop => glide(1000.0, 500.0),
        KeyCue::Marker => tone(880.0, 880.0, 120, 0.004, 30.0, 0.2, sine).collect(),
    }
}

/// Silence before a sound.
const LEAD_MS: usize = 60;
/// The stream stays open this long after a sound.
const TAIL: Duration = Duration::from_millis(250);

fn play_samples(samples: Vec<f32>) {
    if samples.is_empty() {
        return;
    }
    let mut sink = match rodio::DeviceSinkBuilder::open_default_sink() {
        Ok(s) => s,
        Err(e) => {
            log::warn!("save cue: no audio output: {e}");
            return;
        }
    };
    sink.log_on_drop(false);
    let player = rodio::Player::connect_new(sink.mixer());
    let (Some(channels), Some(rate)) = (NonZeroU16::new(1), NonZeroU32::new(CHIME_RATE)) else {
        return;
    };
    // A device that wakes up swallows the first moments, so silence goes first.
    let mut padded = vec![0.0; CHIME_RATE as usize * LEAD_MS / 1000];
    padded.extend(samples);
    player.append(rodio::buffer::SamplesBuffer::new(channels, rate, padded));
    player.sleep_until_end();
    // Let the device play what it still holds before the stream closes.
    std::thread::sleep(TAIL);
}

/// 50 percent is the sound as made, 100 is twice that.
fn play_at(samples: Vec<f32>, volume: u8) {
    let gain = f32::from(volume.min(100)) / 50.0;
    play_samples(samples.into_iter().map(|s| s * gain).collect());
}

/// Play the save sound `sound` at `volume` percent (0-100) and block until it
/// ends. Errors are logged.
pub fn play(sound: CueSound, volume: u8) {
    play_at(samples(sound), volume);
}

/// Play the sound of a key at `volume` percent (0-100) and block until it
/// ends. Errors are logged.
pub fn play_key(cue: KeyCue, volume: u8) {
    play_at(key_samples(cue), volume);
}

/// Play the save chime and block until it ends. Errors are logged.
pub fn play_chime() {
    play(CueSound::Chime, 50);
}

/// Play the error chime and block until it ends. Errors are logged.
pub fn play_error_chime() {
    play_samples(error_chime_samples());
}

/// A notification that the server did not take in this time counts as stuck.
#[cfg(target_os = "linux")]
const STUCK: Duration = Duration::from_secs(5);

/// Lets one call run at a time. D-Bus calls have no timeout, so with a hung
/// notification server each new one would leave a thread behind.
#[cfg(target_os = "linux")]
struct Gate {
    /// The start of the running call.
    since: Mutex<Option<Instant>>,
    free: Condvar,
}

#[cfg(target_os = "linux")]
static NOTIFY: Gate = Gate::new();

#[cfg(target_os = "linux")]
impl Gate {
    const fn new() -> Self {
        Self {
            since: Mutex::new(None),
            free: Condvar::new(),
        }
    }

    /// Run `f` after the call that runs now. False, without `f`, when that
    /// one takes longer than `stuck`.
    fn run(&self, stuck: Duration, f: impl FnOnce()) -> bool {
        /// Frees the gate, also when `f` panics.
        struct Free<'a>(&'a Gate);
        impl Drop for Free<'_> {
            fn drop(&mut self) {
                *crate::lock(&self.0.since) = None;
                self.0.free.notify_one();
            }
        }
        let mut since = crate::lock(&self.since);
        while let Some(at) = *since {
            let left = stuck.saturating_sub(at.elapsed());
            if left.is_zero() {
                return false;
            }
            since = self
                .free
                .wait_timeout(since, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *since = Some(Instant::now());
        drop(since);
        let _free = Free(self);
        f();
        true
    }
}

/// Send `n`, or skip it while an older one is stuck. Errors are logged.
/// `None` when the server did not take it.
#[cfg(target_os = "linux")]
fn show(n: &notify_rust::Notification) -> Option<notify_rust::NotificationHandle> {
    let mut taken = None;
    let sent = NOTIFY.run(STUCK, || match n.show() {
        Ok(handle) => taken = Some(handle),
        Err(e) => log::warn!("notification: {e}"),
    });
    if !sent {
        log::warn!(
            "notification not shown, the server hangs: {}: {}",
            n.summary,
            n.body
        );
    }
    taken
}

/// Show a desktop notification for a saved clip. Errors are logged.
pub fn notify_saved(path: &Path) {
    #[cfg(any(target_os = "linux", windows))]
    nyxov_core::i18n::set_language(nyxov_core::i18n::ui_language());
    #[cfg(target_os = "linux")]
    show(
        notify_rust::Notification::new()
            .appname("Nyxov")
            .summary(nyxov_core::i18n::t("Clip saved"))
            .body(&path.display().to_string())
            .icon("media-record")
            .timeout(notify_rust::Timeout::Milliseconds(4000)),
    );
    #[cfg(windows)]
    crate::tray::balloon(
        nyxov_core::i18n::t("Clip saved"),
        &path.display().to_string(),
        false,
    );
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        log::info!("clip saved: {}", path.display());
    }
}

/// The warnings that can still be on the screen, by summary: KDE keeps a
/// critical one until the user closes it, whatever its timeout says.
#[cfg(target_os = "linux")]
static WARNINGS: Mutex<Vec<(String, notify_rust::NotificationHandle)>> = Mutex::new(Vec::new());

/// Take the warning with this `summary` off the screen: its reason is gone.
/// Does not block. Windows removes its own after some seconds.
pub fn close_warning(summary: &'static str) {
    #[cfg(target_os = "linux")]
    {
        let _ = std::thread::Builder::new()
            .name("nyxov-warn".into())
            .spawn(move || {
                let mut open = crate::lock(&WARNINGS);
                let Some(i) = open.iter().position(|(s, _)| s == summary) else {
                    return;
                };
                let (_, handle) = open.swap_remove(i);
                drop(open);
                NOTIFY.run(STUCK, || handle.close());
            });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = summary;
}

/// Show a desktop notification for something that went wrong. Errors are
/// logged. False when no server took it: at login it can start later than
/// Nyxov.
pub fn notify_warning(summary: &str, body: &str) -> bool {
    #[cfg(target_os = "linux")]
    let taken = show(
        notify_rust::Notification::new()
            .appname("Nyxov")
            .summary(summary)
            .body(body)
            .icon("dialog-error")
            // KDE hides all others while the screen is shared, so always.
            .urgency(notify_rust::Urgency::Critical)
            .timeout(notify_rust::Timeout::Milliseconds(10_000)),
    );
    #[cfg(target_os = "linux")]
    let taken = match taken {
        Some(handle) => {
            let mut open = crate::lock(&WARNINGS);
            open.retain(|(s, _)| s != summary);
            open.push((summary.to_owned(), handle));
            true
        }
        None => false,
    };
    #[cfg(windows)]
    crate::tray::balloon(summary, body, true);
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        log::warn!("{summary}: {body}");
    }
    #[cfg(not(target_os = "linux"))]
    let taken = true;
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chime_is_short_and_in_range() {
        let s = chime_samples();
        let secs = s.len() as f32 / CHIME_RATE as f32;
        assert!((0.15..0.3).contains(&secs), "{secs}");
        assert!(s.iter().all(|x| x.abs() <= 0.35));
        assert!(s.iter().any(|x| x.abs() > 0.1));
        // Starts silent: no click.
        assert!(s[0].abs() < 1e-3);
    }

    #[test]
    fn error_chime_is_short_and_in_range() {
        let s = error_chime_samples();
        let secs = s.len() as f32 / CHIME_RATE as f32;
        assert!((0.15..0.35).contains(&secs), "{secs}");
        assert!(s.iter().all(|x| x.abs() <= 0.35));
        assert!(s.iter().any(|x| x.abs() > 0.1));
        assert!(s[0].abs() < 1e-3);
    }

    #[test]
    fn each_preset_is_short_audible_and_does_not_clip() {
        for sound in CueSound::ALL {
            let s = samples(sound);
            if sound == CueSound::Off {
                assert!(s.is_empty());
                continue;
            }
            let secs = s.len() as f32 / CHIME_RATE as f32;
            assert!((0.02..0.5).contains(&secs), "{sound:?}: {secs} s");
            let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!((0.1..=0.35).contains(&peak), "{sound:?}: peak {peak}");
            assert!(s.iter().all(|x| x.is_finite()), "{sound:?}");
            // Starts silent: no click from a jump.
            assert!(s[0].abs() < 1e-3, "{sound:?}");
        }
        // The presets differ.
        let all: Vec<_> = CueSound::ALL.iter().map(|s| samples(*s)).collect();
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| a != b));
        }
    }

    #[test]
    fn key_sounds_are_short_quiet_and_differ() {
        use KeyCue::*;
        let all = [Pause, Resume, RecordStart, RecordStop, Marker].map(key_samples);
        for (i, s) in all.iter().enumerate() {
            let secs = s.len() as f32 / CHIME_RATE as f32;
            assert!((0.1..0.2).contains(&secs), "{secs}");
            let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!((0.1..=0.2).contains(&peak), "{peak}");
            assert!(s[0].abs() < 1e-3);
            assert!(all[i + 1..].iter().all(|b| s != b));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_stuck_notification_blocks_no_other_thread() {
        static GATE: Gate = Gate::new();
        let (stuck, long) = (Duration::from_millis(50), Duration::from_secs(20));
        let (started_tx, started) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let hung = std::thread::spawn(move || {
            GATE.run(long, || {
                started_tx.send(()).unwrap();
                let _ = released.recv();
            })
        });
        started.recv().unwrap();
        assert!(!GATE.run(stuck, || panic!("it must be skipped")));
        // One that is only slow is waited for.
        let next = std::thread::spawn(move || GATE.run(long, || ()));
        drop(release);
        assert!(hung.join().unwrap() && next.join().unwrap());
        // A panic frees the gate.
        let r = std::panic::catch_unwind(|| GATE.run(long, || panic!("test")));
        assert!(r.is_err());
        assert!(GATE.run(stuck, || ()));
    }

    #[test]
    fn play_without_device_does_not_panic() {
        play_chime();
        play_error_chime();
    }
}
