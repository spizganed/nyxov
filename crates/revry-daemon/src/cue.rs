//! Save cue: a short chime (rodio) and an optional desktop notification.
//!
//! Both fail soft: no audio device or no D-Bus session gives one log line.

use std::num::{NonZeroU16, NonZeroU32};
use std::path::Path;
use std::time::Duration;

/// Sample rate of the chime.
pub const CHIME_RATE: u32 = 48_000;

/// Synthesize the save chime: two ascending sine tones (E6 for 80 ms, then A6 for 120 ms),
/// with a fast attack and an exponential decay. Mono F32.
pub fn chime_samples() -> Vec<f32> {
    let tone = |freq: f32, ms: u32| {
        let n = (CHIME_RATE * ms / 1000) as usize;
        (0..n).map(move |i| {
            let t = i as f32 / CHIME_RATE as f32;
            let attack = (t / 0.004).min(1.0);
            let decay = (-t * 30.0).exp();
            0.35 * attack * decay * (2.0 * std::f32::consts::PI * freq * t).sin()
        })
    };
    tone(1318.5, 80).chain(tone(1760.0, 120)).collect()
}

/// Synthesize the error chime: two descending lower tones (G4 for 90 ms, then D4 for 140 ms).
/// Distinct from the save chime so a failed clip is obvious without alt-tabbing.
pub fn error_chime_samples() -> Vec<f32> {
    let tone = |freq: f32, ms: u32| {
        let n = (CHIME_RATE * ms / 1000) as usize;
        (0..n).map(move |i| {
            let t = i as f32 / CHIME_RATE as f32;
            let attack = (t / 0.005).min(1.0);
            let decay = (-t * 22.0).exp();
            0.35 * attack * decay * (2.0 * std::f32::consts::PI * freq * t).sin()
        })
    };
    tone(392.0, 90).chain(tone(293.7, 140)).collect()
}

fn play_samples(samples: Vec<f32>) {
    let mut sink = match rodio::DeviceSinkBuilder::open_default_sink() {
        Ok(s) => s,
        Err(e) => {
            log::warn!("save cue: no audio output: {e}");
            return;
        }
    };
    let len = Duration::from_secs_f32(samples.len() as f32 / CHIME_RATE as f32);
    sink.log_on_drop(false);
    let player = rodio::Player::connect_new(sink.mixer());
    let (Some(channels), Some(rate)) = (NonZeroU16::new(1), NonZeroU32::new(CHIME_RATE)) else {
        return;
    };
    player.append(rodio::buffer::SamplesBuffer::new(channels, rate, samples));
    player.sleep_until_end();
    // Let the device play the last period before the stream closes.
    std::thread::sleep(len.min(Duration::from_millis(50)));
}

/// Play the save chime and block until it ends. Errors are logged.
pub fn play_chime() {
    play_samples(chime_samples());
}

/// Play the error chime and block until it ends. Errors are logged.
pub fn play_error_chime() {
    play_samples(error_chime_samples());
}

/// Show a desktop notification for a saved clip. Errors are logged.
pub fn notify_saved(path: &Path) {
    #[cfg(target_os = "linux")]
    revry_core::i18n::set_language(revry_core::i18n::ui_language());
    #[cfg(target_os = "linux")]
    {
        let r = notify_rust::Notification::new()
            .appname("Revry")
            .summary(revry_core::i18n::t("Clip saved"))
            .body(&path.display().to_string())
            .icon("media-record")
            .timeout(notify_rust::Timeout::Milliseconds(4000))
            .show();
        if let Err(e) = r {
            log::warn!("save notification: {e}");
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        log::info!("clip saved: {}", path.display());
    }
}

/// Show a desktop notification when a clip save fails. Errors are logged.
pub fn notify_failed(reason: &str) {
    #[cfg(target_os = "linux")]
    revry_core::i18n::set_language(revry_core::i18n::ui_language());
    #[cfg(target_os = "linux")]
    {
        let r = notify_rust::Notification::new()
            .appname("Revry")
            .summary(revry_core::i18n::t("Clip failed"))
            .body(reason)
            .icon("dialog-error")
            .timeout(notify_rust::Timeout::Milliseconds(5000))
            .show();
        if let Err(e) = r {
            log::warn!("error notification: {e}");
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        log::warn!("clip failed: {reason}");
    }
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
    fn play_without_device_does_not_panic() {
        play_chime();
        play_error_chime();
    }
}
