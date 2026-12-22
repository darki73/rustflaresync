//! Retry delays: exponential, capped, with jitter so failing records do not retry in lockstep.

use std::time::Duration;

/// Delay before retry number `attempt` (0-based). `jitter` is a random value in [0, 1) supplied by the caller and
/// spreads the delay over 80-120 % of the nominal value.
pub fn delay(attempt: u32, base: Duration, max: Duration, jitter: f64) -> Duration {
    let nominal = base
        .saturating_mul(2u32.saturating_pow(attempt.min(16)))
        .min(max);
    nominal.mul_f64(0.8 + 0.4 * jitter.clamp(0.0, 1.0)).min(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_and_caps() {
        let b = Duration::from_secs(5);
        let m = Duration::from_secs(300);
        assert_eq!(delay(0, b, m, 0.5), Duration::from_secs(5));
        assert_eq!(delay(1, b, m, 0.5), Duration::from_secs(10));
        assert_eq!(delay(3, b, m, 0.5), Duration::from_secs(40));
        assert_eq!(delay(20, b, m, 0.5), m);
    }

    #[test]
    fn jitter_stays_in_bounds() {
        let b = Duration::from_secs(10);
        let m = Duration::from_secs(300);
        assert_eq!(delay(0, b, m, 0.0), Duration::from_secs(8));
        assert_eq!(delay(0, b, m, 1.0), Duration::from_secs(12));
    }
}
