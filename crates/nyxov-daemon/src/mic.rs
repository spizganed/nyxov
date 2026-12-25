//! When to warn about a microphone that records nothing.

use std::time::{Duration, Instant};

use nyxov_audio::{MicFault, MicStatus};
use nyxov_core::i18n::t;

/// A shorter trouble is silent: a device switch, a login, a wake. The
/// microphone must also work this long before a new warning can come.
const GRACE: Duration = Duration::from_secs(10);

/// The title of the warning, also its name for [`crate::cue::close_warning`].
pub fn title() -> &'static str {
    t("Microphone not recorded")
}

/// Finds the incidents in the status of the microphone.
#[derive(Debug, Default)]
pub struct MicWatch {
    /// It worked since the start of the daemon.
    worked: bool,
    /// Since when it works without a break.
    good: Option<Instant>,
    /// The start of the incident.
    failing: Option<Instant>,
    /// The user knows of the incident.
    told: bool,
    /// An incident that the user knows of is over.
    over: bool,
}

impl MicWatch {
    /// Call it often with the status now. Gives the status to warn about,
    /// once per incident. A PC without a microphone never gives one.
    pub fn check(&mut self, status: MicStatus, now: Instant) -> Option<MicStatus> {
        if status == MicStatus::Works {
            self.worked = true;
            if now.duration_since(*self.good.get_or_insert(now)) >= GRACE {
                self.failing = None;
                self.over |= std::mem::take(&mut self.told);
            }
            return None;
        }
        self.good = None;
        if status == MicStatus::Off || status == MicStatus::Missing && !self.worked {
            self.failing = None;
            return None;
        }
        let since = *self.failing.get_or_insert(now);
        if self.told || now.duration_since(since) < GRACE {
            return None;
        }
        self.told = true;
        self.over = false;
        Some(status)
    }

    /// True once after the microphone of a warning works again.
    pub fn recovered(&mut self) -> bool {
        std::mem::take(&mut self.over)
    }
}

/// The text of the warning for a status that [`MicWatch::check`] gave.
pub fn warning(status: MicStatus) -> &'static str {
    match status {
        MicStatus::Failed(MicFault::Blocked) => t(
            "Windows blocks the microphone. Allow microphone access for desktop apps in the Windows privacy settings.",
        ),
        MicStatus::Failed(MicFault::InUse) => {
            t("Another app is using the microphone exclusively. Close that app to record it.")
        }
        MicStatus::Missing => t(
            "The microphone was disconnected. Connect it again or pick another one in your system sound settings.",
        ),
        _ => t("The microphone could not start. Check your system sound settings."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCKED: MicStatus = MicStatus::Failed(MicFault::Blocked);

    /// Feed `status` once per second for `secs` and count the warnings.
    fn run(w: &mut MicWatch, now: &mut Instant, status: MicStatus, secs: u64) -> usize {
        (0..secs)
            .filter(|_| {
                *now += Duration::from_secs(1);
                w.check(status, *now).is_some()
            })
            .count()
    }

    #[test]
    fn a_mic_that_does_not_open_warns_once_until_it_worked() {
        let (mut w, mut now) = (MicWatch::default(), Instant::now());
        assert_eq!(run(&mut w, &mut now, BLOCKED, 10), 0, "inside the grace");
        assert_eq!(run(&mut w, &mut now, BLOCKED, 100), 1);
        // A pause or a new pipeline is no new incident.
        assert_eq!(run(&mut w, &mut now, MicStatus::Off, 60), 0);
        assert_eq!(run(&mut w, &mut now, BLOCKED, 60), 0);
        // Neither is a short recovery.
        assert_eq!(run(&mut w, &mut now, MicStatus::Works, 5), 0);
        assert_eq!(run(&mut w, &mut now, BLOCKED, 60), 0);
        assert_eq!(run(&mut w, &mut now, MicStatus::Works, 11), 0);
        assert_eq!(run(&mut w, &mut now, BLOCKED, 60), 1);
    }

    #[test]
    fn a_warning_is_over_once_when_the_mic_works_again() {
        let (mut w, mut now) = (MicWatch::default(), Instant::now());
        run(&mut w, &mut now, MicStatus::Works, 60);
        assert!(!w.recovered(), "there was no warning");
        assert_eq!(run(&mut w, &mut now, MicStatus::Missing, 60), 1);
        assert!(!w.recovered());
        run(&mut w, &mut now, MicStatus::Works, 5);
        assert!(!w.recovered(), "a short recovery");
        run(&mut w, &mut now, MicStatus::Works, 11);
        assert!(w.recovered());
        assert!(!w.recovered());
    }

    #[test]
    fn no_microphone_warns_only_after_one_worked() {
        let (mut w, mut now) = (MicWatch::default(), Instant::now());
        assert_eq!(run(&mut w, &mut now, MicStatus::Missing, 1000), 0);
        assert_eq!(run(&mut w, &mut now, MicStatus::Works, 60), 0);
        assert_eq!(run(&mut w, &mut now, MicStatus::Missing, 9), 0, "a switch");
        assert_eq!(run(&mut w, &mut now, MicStatus::Works, 60), 0);
        assert_eq!(run(&mut w, &mut now, MicStatus::Missing, 1000), 1);
    }

    #[test]
    fn a_mic_that_breaks_again_and_again_warns_once() {
        let (mut w, mut now) = (MicWatch::default(), Instant::now());
        let mut warnings = 0;
        for _ in 0..50 {
            warnings += run(&mut w, &mut now, MicStatus::Works, 2);
            warnings += run(&mut w, &mut now, BLOCKED, 2);
        }
        assert_eq!(warnings, 1);
    }
}
