//! Fixed-window counters for rate limits, kept in memory.
//! Per lobby instance; several instances behind a balancer each count alone.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct RateLimiter {
    limit: u32,
    window: Duration,
    windows: Mutex<HashMap<String, (Instant, u32)>>,
}

impl RateLimiter {
    pub fn new(limit: u32, window: Duration) -> Self {
        Self { limit, window, windows: Mutex::new(HashMap::new()) }
    }

    /// Counts one event for `key`. Returns `false` if it is over the limit.
    pub fn hit(&self, key: &str, now: Instant) -> bool {
        self.hit_with_limit(key, self.limit, now)
    }

    /// Like `hit`, with a limit for this key instead of the default.
    pub fn hit_with_limit(&self, key: &str, limit: u32, now: Instant) -> bool {
        let mut windows = self.windows.lock().expect("limiter lock");
        let entry = windows.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(entry.0) >= self.window {
            *entry = (now, 0);
        }
        if entry.1 >= limit {
            return false;
        }
        entry.1 += 1;
        true
    }

    /// Whether `key` still has room, without counting anything.
    pub fn allows(&self, key: &str, now: Instant) -> bool {
        let windows = self.windows.lock().expect("limiter lock");
        match windows.get(key) {
            Some((start, count)) => now.duration_since(*start) >= self.window || *count < self.limit,
            None => true,
        }
    }

    pub fn prune(&self, now: Instant) {
        let window = self.window;
        self.windows.lock().expect("limiter lock").retain(|_, (start, _)| now.duration_since(*start) < window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_within_a_window_and_resets_after() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(limiter.hit("a", t0));
        assert!(limiter.hit("a", t0));
        assert!(!limiter.allows("a", t0));
        assert!(!limiter.hit("a", t0));
        assert!(limiter.hit("b", t0), "keys are independent");
        assert!(limiter.hit("a", t0 + Duration::from_secs(61)));
    }
}
