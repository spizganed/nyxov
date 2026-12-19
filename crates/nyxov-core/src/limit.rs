//! The soft limiter of the audio mix. Save, the capture mixer and the
//! preview player share it, so the three sums sound the same.

/// Level where the limiter starts to bend the sum.
const KNEE: f32 = 0.8;

/// Keep a sample up to `KNEE` as it is. Bend a louder sample towards 1.0
/// with `tanh`, so a loud sum does not clip hard.
pub fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        let room = 1.0 - KNEE;
        x.signum() * (KNEE + room * ((a - KNEE) / room).tanh())
    }
}

#[cfg(test)]
mod tests {
    use super::soft_limit as limit;

    #[test]
    fn limiter_keeps_quiet_samples_and_bounds_loud_ones() {
        assert_eq!(limit(0.5), 0.5);
        assert_eq!(limit(-0.8), -0.8);
        assert!((0.99..=1.0).contains(&limit(3.0)));
        assert!((-1.0..=-0.99).contains(&limit(-3.0)));
        assert!(limit(1.0) > limit(0.9));
    }
}
