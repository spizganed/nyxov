//! Frame pacing to a constant frame rate.
//!
//! The output has one slot for each frame period: slot `n` starts at
//! `n / fps` seconds on the frame clock. [`FramePacer`] gives each frame a
//! slot, or drops the frame when its slot already has a frame. A producer
//! that is faster than `fps` thus gives at most `fps` frames per second.
//!
//! The pacer puts a frame into the nearest slot. When the nearest slot is
//! the slot of the last frame, but the frame is at least 3/4 of a period
//! after the last frame, the pacer puts it into the next slot. Thus a
//! producer at the same rate as `fps` loses no frames when its phase is
//! near the middle between two slots. The slot is then at most one slot
//! after the nearest slot, so the output does not drift away from the
//! frame clock.

use std::sync::{Arc, Mutex};

const NS_PER_S: u128 = 1_000_000_000;

/// Gives frames slots of a constant frame rate. See the module text.
#[derive(Debug, Clone)]
pub struct FramePacer {
    fps: u64,
    /// Slot and time of the last frame that got a slot.
    last: Option<(u64, u64)>,
}

impl FramePacer {
    /// A pacer for `fps` frames per second (0 counts as 1).
    pub fn new(fps: u32) -> Self {
        Self {
            fps: u64::from(fps.max(1)),
            last: None,
        }
    }

    pub fn fps(&self) -> u32 {
        self.fps as u32
    }

    /// The nearest slot of time `t_ns`.
    pub fn nearest_slot(&self, t_ns: u64) -> u64 {
        ((u128::from(t_ns) * u128::from(self.fps) + NS_PER_S / 2) / NS_PER_S) as u64
    }

    /// The slot that contains time `t_ns`: the last slot that starts at
    /// or before `t_ns`.
    pub fn slot_at(&self, t_ns: u64) -> u64 {
        (u128::from(t_ns) * u128::from(self.fps) / NS_PER_S) as u64
    }

    /// The start time of `slot` in nanoseconds, rounded up, so that
    /// `slot_at(slot_ns(n))` is `n`.
    pub fn slot_ns(&self, slot: u64) -> u64 {
        (u128::from(slot) * NS_PER_S).div_ceil(u128::from(self.fps)) as u64
    }

    /// The length of one slot in nanoseconds (rounded down).
    pub fn period_ns(&self) -> u64 {
        (NS_PER_S / u128::from(self.fps)) as u64
    }

    /// The slot of the last frame that got a slot.
    pub fn last_slot(&self) -> Option<u64> {
        self.last.map(|(s, _)| s)
    }

    /// The slot that [`FramePacer::accept`] gives a frame at `pts_ns`, or
    /// `None` when it drops the frame. Changes nothing.
    pub fn slot_for(&self, pts_ns: u64) -> Option<u64> {
        let nearest = self.nearest_slot(pts_ns);
        match self.last {
            None => Some(nearest),
            Some((last, _)) if nearest > last => Some(nearest),
            // 4 * gap * fps >= 3 * 1 s: the gap is 3/4 of a period or more.
            Some((last, last_pts))
                if nearest == last
                    && u128::from(pts_ns.saturating_sub(last_pts)) * u128::from(self.fps) * 4
                        >= 3 * NS_PER_S =>
            {
                Some(last + 1)
            }
            Some(_) => None,
        }
    }

    /// The slot for a frame at `pts_ns`, or `None` when the frame must be
    /// dropped (its slot has a frame). A frame that gets a slot becomes the
    /// last frame.
    pub fn accept(&mut self, pts_ns: u64) -> Option<u64> {
        let slot = self.slot_for(pts_ns)?;
        self.last = Some((slot, pts_ns));
        Some(slot)
    }

    /// Forget the last frame. The next frame gets its nearest slot.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// The consumer's pacer as of its last frame that kept its slot for good
/// (after the DMA-BUF acquire wait). The capture thread drops the frames
/// that this pacer drops before it copies or holds them, so a monitor
/// above the target rate does not fill the channel.
///
/// The consumer stays the only authority: its pacer only moves forward
/// from a committed state (a slot given back after an acquire timeout was
/// never committed), and a pacer that is further ahead drops every frame
/// that this one drops. So the gate drops only frames that the consumer
/// would drop for sure.
#[derive(Debug, Clone)]
pub struct PaceGate(Arc<Mutex<FramePacer>>);

impl PaceGate {
    pub fn new(fps: u32) -> Self {
        Self(Arc::new(Mutex::new(FramePacer::new(fps))))
    }

    pub fn fps(&self) -> u32 {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).fps()
    }

    /// The consumer: `pacer` keeps its last slot for good.
    pub fn commit(&self, pacer: &FramePacer) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = pacer.clone();
    }

    /// `true` when the consumer drops a frame at `pts_ns` for sure. Never
    /// waits: while the consumer commits, the frame passes.
    pub fn drops(&self, pts_ns: u64) -> bool {
        self.0
            .try_lock()
            .is_ok_and(|p| p.slot_for(pts_ns).is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames of a producer at `hz`, from `start_ns`, for `secs` seconds.
    fn kept(fps: u32, hz: f64, start_ns: u64, secs: f64) -> Vec<u64> {
        let mut p = FramePacer::new(fps);
        let n = (hz * secs) as u64;
        (0..n)
            .filter_map(|i| p.accept(start_ns + (i as f64 * 1e9 / hz) as u64))
            .collect()
    }

    fn strictly_increasing(v: &[u64]) -> bool {
        v.windows(2).all(|w| w[0] < w[1])
    }

    #[test]
    fn fast_producer_is_capped_to_fps() {
        for hz in [75.0, 100.0, 120.0, 144.0, 165.0, 240.0] {
            let s = kept(60, hz, 5_000_000_000, 10.0);
            assert!(strictly_increasing(&s), "{hz} Hz");
            // One frame for most slots, never more than one. The 10 s
            // span 601 slots, and the last frame can be one slot ahead.
            assert!((590..=602).contains(&s.len()), "{hz} Hz: {}", s.len());
        }
    }

    #[test]
    fn same_rate_producer_keeps_all_frames_at_any_phase() {
        let period = 1e9 / 60.0;
        for phase in [0.0, 0.25, 0.49, 0.5, 0.51, 0.75, 0.99] {
            let start = 7_000_000_000 + (phase * period) as u64;
            let s = kept(60, 60.0, start, 10.0);
            assert_eq!(s.len(), 600, "phase {phase}");
            assert!(strictly_increasing(&s));
        }
    }

    #[test]
    fn jitter_near_the_slot_middle_loses_no_frame() {
        let mut p = FramePacer::new(60);
        let period = 1e9 / 60.0;
        let mut slots = Vec::new();
        for i in 0..600u64 {
            // Phase 0.5 with +-2 ms jitter.
            let jitter = if i % 2 == 0 { 2e6 } else { -2e6 };
            let t = 9e9 + (i as f64 + 0.5) * period + jitter;
            slots.extend(p.accept(t as u64));
        }
        assert_eq!(slots.len(), 600);
        assert!(strictly_increasing(&slots));
    }

    #[test]
    fn slightly_fast_producer_does_not_drift() {
        let mut p = FramePacer::new(60);
        let start = 3_000_000_000u64;
        let n = (60.5 * 60.0) as u64;
        let mut last = (0, 0);
        for i in 0..n {
            let t = start + (i as f64 * 1e9 / 60.5) as u64;
            if let Some(s) = p.accept(t) {
                last = (s, t);
            }
        }
        // The last slot is at most one slot after the nearest slot.
        assert!(last.0 <= p.nearest_slot(last.1) + 1);
    }

    #[test]
    fn slow_producer_keeps_all_frames() {
        assert_eq!(kept(60, 30.0, 1_000_000_000, 10.0).len(), 300);
        assert_eq!(kept(60, 59.0, 1_000_000_000, 10.0).len(), 590);
    }

    /// A consumer `lag` frames behind the capture. Frame `i` with
    /// `i % 7 == 3` times out (the slot goes back). Returns the slots it
    /// fills and the frames that reach it.
    fn consume(hz: f64, lag: usize, gate: Option<&PaceGate>) -> (Vec<u64>, usize) {
        let mut pacer = FramePacer::new(60);
        let (mut queue, mut slots, mut passed) = (std::collections::VecDeque::new(), vec![], 0);
        let n = (hz * 10.0) as usize;
        for i in 0..n + lag {
            if i < n {
                let t = 5_000_000_000 + (i as f64 * 1e9 / hz) as u64;
                if !gate.is_some_and(|g| g.drops(t)) {
                    queue.push_back((i, t));
                    passed += 1;
                }
            }
            while queue.len() > lag || (i >= n && !queue.is_empty()) {
                let (j, t) = queue.pop_front().unwrap();
                let before = pacer.clone();
                let Some(slot) = pacer.accept(t) else {
                    continue;
                };
                if j % 7 == 3 {
                    pacer = before;
                    continue;
                }
                gate.inspect(|g| g.commit(&pacer));
                slots.push(slot);
            }
        }
        (slots, passed)
    }

    #[test]
    fn gate_drops_only_frames_the_consumer_drops() {
        for hz in [144.0, 240.0] {
            for lag in [0, 1, 2] {
                let (all, _) = consume(hz, lag, None);
                let gate = PaceGate::new(60);
                let (gated, passed) = consume(hz, lag, Some(&gate));
                assert_eq!(gated, all, "{hz} Hz, lag {lag}");
                // Without a lag, about the frames that fill a slot pass
                // (600, plus the timeouts and their next frame). A consumer
                // that lags commits later, so fewer frames are gated.
                if lag == 0 {
                    assert!(passed < 900, "{hz} Hz: {passed}");
                }
            }
        }
    }

    #[test]
    fn slot_times_round_trip() {
        let p = FramePacer::new(60);
        for slot in [0u64, 1, 59, 60, 123_456_789] {
            assert_eq!(p.nearest_slot(p.slot_ns(slot)), slot);
        }
        assert_eq!(p.period_ns(), 16_666_666);
        assert_eq!(p.slot_at(p.slot_ns(61)), 61);
        assert_eq!(p.slot_at(p.slot_ns(61) - 1), 60);
    }
}
