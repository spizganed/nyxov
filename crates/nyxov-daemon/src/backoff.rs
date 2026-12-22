//! Retry delay after a failed pipeline start.

use std::time::{Duration, Instant};

/// First delay after a failure.
const FIRST: Duration = Duration::from_secs(2);
/// The delay never grows past this.
const MAX: Duration = Duration::from_secs(300);
/// The failure in a row that [`Backoff::lasting`] reports: about 30 s after
/// the first one (2 + 4 + 8 + 16 s). A monitor change, a PipeWire restart
/// and a wake from sleep are over by then.
const LASTING: u32 = 5;

/// Exponential backoff. Each failure doubles the delay. Only
/// [`Backoff::reset`] (the pipeline made output, or the user resumed)
/// sets it back to the first delay.
#[derive(Debug, Default)]
pub struct Backoff {
    failures: u32,
    retry_at: Option<Instant>,
}

impl Backoff {
    /// Note a failure at `now`. Returns the delay until the next try.
    pub fn fail(&mut self, now: Instant) -> Duration {
        let delay = FIRST
            .saturating_mul(1u32.checked_shl(self.failures).unwrap_or(u32::MAX))
            .min(MAX);
        self.failures = self.failures.saturating_add(1);
        self.retry_at = Some(now + delay);
        delay
    }

    /// True when a new try may start at `now`.
    pub fn ready(&self, now: Instant) -> bool {
        self.retry_at.is_none_or(|t| now >= t)
    }

    /// True after exactly [`LASTING`] failures in a row: the trouble does not
    /// end by itself. Ask after each [`Backoff::fail`]: it is true once until
    /// the next [`Backoff::reset`].
    pub fn lasting(&self) -> bool {
        self.failures == LASTING
    }

    /// Make the next try due now.
    #[cfg(test)]
    pub fn skip_wait(&mut self) {
        self.retry_at = None;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_doubles_and_is_capped() {
        let mut b = Backoff::default();
        let t = Instant::now();
        let delays: Vec<u64> = (0..12).map(|_| b.fail(t).as_secs()).collect();
        assert_eq!(&delays[..5], &[2, 4, 8, 16, 32]);
        assert!(delays.iter().all(|&d| d <= 300));
        assert_eq!(*delays.last().unwrap(), 300);
    }

    #[test]
    fn waits_until_the_delay_passed() {
        let mut b = Backoff::default();
        let t = Instant::now();
        assert!(b.ready(t));
        b.fail(t);
        assert!(!b.ready(t + Duration::from_secs(1)));
        assert!(b.ready(t + Duration::from_secs(2)));
    }

    #[test]
    fn lasting_once_after_30_s_of_failures() {
        let mut b = Backoff::default();
        let t = Instant::now();
        let mut after = Duration::ZERO;
        let mut told = Vec::new();
        for _ in 0..12 {
            let delay = b.fail(t);
            if b.lasting() {
                told.push(after.as_secs());
            }
            after += delay;
        }
        assert_eq!(told, [30]);
        b.reset();
        assert!(!b.lasting());
        let again = (0..12).filter(|_| {
            b.fail(t);
            b.lasting()
        });
        assert_eq!(again.count(), 1);
    }

    #[test]
    fn reset_starts_over() {
        let mut b = Backoff::default();
        let t = Instant::now();
        b.fail(t);
        b.fail(t);
        b.reset();
        assert!(b.ready(t));
        assert_eq!(b.fail(t), FIRST);
    }
}
