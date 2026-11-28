//! When a supervised connection retries after a failed attempt (noli-mobile#3,
//! after T3 Code's connection supervisor): jittered exponential backoff with
//! a cap.

use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

/// Delays before retries. The ceiling starts at `initial` and doubles with
/// each failure up to `max`; each delay is drawn uniformly between half the
/// ceiling and the ceiling. Machines that dropped together (a server restart,
/// a network change) so spread their retries instead of arriving together,
/// and no retry comes sooner than half its step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// The first retry's ceiling.
    pub initial: Duration,
    /// No delay is longer.
    pub max: Duration,
}

impl Backoff {
    pub const fn new(initial: Duration, max: Duration) -> Self {
        Self { initial, max }
    }

    /// The longest delay before retry `failure` (1 for the first retry):
    /// `initial` doubled `failure - 1` times, at most `max`.
    pub fn ceiling(&self, failure: u32) -> Duration {
        2u32.checked_pow(failure.saturating_sub(1))
            .and_then(|factor| self.initial.checked_mul(factor))
            .map_or(self.max, |step| step.min(self.max))
    }

    /// The delay before retry `failure` for `sample`, a value drawn
    /// uniformly from all of `u64`: from half the ceiling (`sample` 0) to the
    /// ceiling (`u64::MAX`).
    pub fn delay(&self, failure: u32, sample: u64) -> Duration {
        let ceiling = self.ceiling(failure);
        let floor = ceiling / 2;
        let span = (ceiling - floor).as_nanos();
        let jitter = span.saturating_mul(u128::from(sample)) / u128::from(u64::MAX);
        floor
            .saturating_add(Duration::from_nanos(u64::try_from(jitter).unwrap_or(u64::MAX)))
            .min(ceiling)
    }

    /// The delay before retry `failure`, with fresh jitter.
    pub fn next(&self, failure: u32) -> Duration {
        self.delay(failure, random())
    }
}

/// A random `u64` for jitter, without a dependency: each `RandomState` hashes
/// with fresh keys (seeded from the OS once per thread, then stepped), so
/// hashing nothing yields an unpredictable value. Jitter needs spread, not
/// secrecy.
fn random() -> u64 {
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    const MOBILE: Backoff = Backoff::new(SECOND, Duration::from_secs(300));

    #[test]
    fn the_ceiling_doubles_from_initial_up_to_the_cap() {
        let ceilings: Vec<u64> = (1..=11).map(|failure| MOBILE.ceiling(failure).as_secs()).collect();
        assert_eq!(ceilings, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
        // Retry 0 (never asked for) and counts past any doubling stay in range.
        assert_eq!(MOBILE.ceiling(0), SECOND);
        for failure in [32, 33, 64, 1000, u32::MAX] {
            assert_eq!(MOBILE.ceiling(failure), Duration::from_secs(300), "retry {failure}");
        }
    }

    #[test]
    fn every_delay_is_between_half_the_ceiling_and_the_ceiling() {
        for failure in (1..=40).chain([u32::MAX]) {
            let ceiling = MOBILE.ceiling(failure);
            assert_eq!(MOBILE.delay(failure, 0), ceiling / 2, "retry {failure}");
            assert_eq!(MOBILE.delay(failure, u64::MAX), ceiling, "retry {failure}");
            let middle = MOBILE.delay(failure, u64::MAX / 2);
            assert!(middle > ceiling / 2 && middle < ceiling, "retry {failure}: {middle:?}");
            for _ in 0..64 {
                let delay = MOBILE.next(failure);
                assert!(delay >= ceiling / 2 && delay <= ceiling, "retry {failure}: {delay:?} outside {ceiling:?}");
            }
        }
    }

    #[test]
    fn no_delay_exceeds_five_minutes() {
        for failure in 1..=200 {
            assert!(MOBILE.delay(failure, u64::MAX) <= Duration::from_secs(300));
        }
        // Even a cap no clock reaches gives a delay within the bounds.
        let unbounded = Backoff::new(SECOND, Duration::MAX);
        for sample in [0, u64::MAX / 2, u64::MAX] {
            let delay = unbounded.delay(u32::MAX, sample);
            assert!(delay >= Duration::MAX / 2, "{delay:?}");
        }
    }

    #[test]
    fn jitter_spreads_retries() {
        let delays: std::collections::BTreeSet<Duration> = (0..32).map(|_| MOBILE.next(9)).collect();
        // 32 draws over a 128 s range all landing on a few values would mean
        // the source isn't random.
        assert!(delays.len() > 16, "{delays:?}");
    }
}
