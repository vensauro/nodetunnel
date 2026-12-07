//! Limits failed join attempts per IP, so join codes cannot be brute-forced.
//!
//! Only misses ("Room not found") count. Players behind one NAT joining real
//! rooms are never limited.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// Failed joins allowed per IP in one window.
pub const MAX_FAILED_JOINS: u32 = 10;
pub const WINDOW: Duration = Duration::from_secs(60);
/// Tracked IPs. Beyond this, the oldest windows are dropped first.
const MAX_TRACKED_IPS: usize = 10_000;

#[derive(Default)]
pub struct JoinLimiter {
    failures: HashMap<IpAddr, (u32, Instant)>,
}

impl JoinLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `ip` has used up its failed attempts for the current window.
    pub fn is_blocked(&self, ip: IpAddr, now: Instant) -> bool {
        self.failures.get(&ip).is_some_and(|&(count, start)| {
            now.duration_since(start) < WINDOW && count >= MAX_FAILED_JOINS
        })
    }

    pub fn record_failure(&mut self, ip: IpAddr, now: Instant) {
        if self.failures.len() >= MAX_TRACKED_IPS && !self.failures.contains_key(&ip) {
            self.prune(now);
            if self.failures.len() >= MAX_TRACKED_IPS {
                // Still full of live windows: drop the oldest one.
                if let Some(oldest) = self.failures.iter().min_by_key(|(_, (_, s))| *s).map(|(ip, _)| *ip) {
                    self.failures.remove(&oldest);
                }
            }
        }

        let entry = self.failures.entry(ip).or_insert((0, now));
        if now.duration_since(entry.1) >= WINDOW {
            *entry = (0, now);
        }
        entry.0 += 1;
    }

    /// Forgets windows that have ended.
    pub fn prune(&mut self, now: Instant) {
        self.failures.retain(|_, &mut (_, start)| now.duration_since(start) < WINDOW);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    const IP: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));
    const OTHER: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8));

    #[test]
    fn blocks_after_too_many_failures_then_recovers() {
        let mut l = JoinLimiter::new();
        let now = Instant::now();

        for _ in 0..MAX_FAILED_JOINS {
            assert!(!l.is_blocked(IP, now));
            l.record_failure(IP, now);
        }
        assert!(l.is_blocked(IP, now));
        assert!(!l.is_blocked(OTHER, now), "other IPs are unaffected");
        assert!(!l.is_blocked(IP, now + WINDOW), "the window resets");
    }

    #[test]
    fn prune_drops_finished_windows() {
        let mut l = JoinLimiter::new();
        let now = Instant::now();
        l.record_failure(IP, now);
        l.prune(now + WINDOW);
        assert!(l.failures.is_empty());
    }
}
