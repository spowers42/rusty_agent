//! Token-bucket rate limiting for inbound frames.

use std::time::Instant;

const SCALE: u128 = 1_000_000;

/// A token bucket refilled at `rate` tokens per second up to `burst`.
///
/// Time is passed in rather than read, so tests and replay are
/// deterministic.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    rate_per_sec: u128,
    capacity: u128,
    tokens: u128,
    last: Instant,
}

impl RateLimiter {
    /// A full bucket of `burst` tokens refilling at `rate_per_sec`.
    #[must_use]
    pub fn new(rate_per_sec: u32, burst: u32, now: Instant) -> Self {
        let capacity = u128::from(burst) * SCALE;
        Self {
            rate_per_sec: u128::from(rate_per_sec),
            capacity,
            tokens: capacity,
            last: now,
        }
    }

    /// Take one token if available.
    pub fn try_acquire(&mut self, now: Instant) -> bool {
        self.try_acquire_n(1, now)
    }

    /// Take `n` tokens if all are available; take none otherwise.
    pub fn try_acquire_n(&mut self, n: u64, now: Instant) -> bool {
        let cost = u128::from(n) * SCALE;
        let elapsed_us = now.saturating_duration_since(self.last).as_micros();
        self.last = self.last.max(now);
        self.tokens = self.capacity.min(
            self.tokens
                .saturating_add(elapsed_us.saturating_mul(self.rate_per_sec)),
        );
        if self.tokens >= cost {
            self.tokens -= cost;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn allows_burst_then_refills() {
        let t0 = Instant::now();
        let mut rl = RateLimiter::new(10, 3, t0);
        assert!(rl.try_acquire(t0));
        assert!(rl.try_acquire(t0));
        assert!(rl.try_acquire(t0));
        assert!(!rl.try_acquire(t0));
        assert!(rl.try_acquire(t0 + Duration::from_millis(100)));
        assert!(!rl.try_acquire(t0 + Duration::from_millis(100)));
        // Long idle refills only up to the burst.
        let later = t0 + Duration::from_secs(60);
        for _ in 0..3 {
            assert!(rl.try_acquire(later));
        }
        assert!(!rl.try_acquire(later));
    }

    #[test]
    fn clock_going_backwards_is_harmless() {
        let t0 = Instant::now() + Duration::from_secs(1);
        let mut rl = RateLimiter::new(1, 1, t0);
        assert!(rl.try_acquire(t0));
        assert!(!rl.try_acquire(t0.checked_sub(Duration::from_millis(500)).unwrap()));
    }
}
