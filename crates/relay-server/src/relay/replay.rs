//! Remembers ticket IDs (`jti`) until they expire, so a ticket works once.

use std::collections::HashMap;

/// Tickets live about a minute, so this stays small. The cap only matters if
/// a trusted issuer floods the relay; past it, new tickets are refused.
const MAX_ENTRIES: usize = 100_000;

#[derive(Default)]
pub struct ReplayCache {
    seen: HashMap<String, i64>,
}

impl ReplayCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `id`. Returns `false` if it was already used or the cache is full.
    pub fn first_use(&mut self, id: &str, expires_at: i64) -> bool {
        if self.seen.contains_key(id) || self.seen.len() >= MAX_ENTRIES {
            return false;
        }
        self.seen.insert(id.to_string(), expires_at);
        true
    }

    /// Forgets tickets that have expired; they are rejected on `exp` anyway.
    pub fn prune(&mut self, now_unix: i64) {
        self.seen.retain(|_, exp| *exp >= now_unix);
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_id_works_once() {
        let mut cache = ReplayCache::new();
        assert!(cache.first_use("a", 100));
        assert!(!cache.first_use("a", 100));
        assert!(cache.first_use("b", 100));
    }

    #[test]
    fn expired_ids_are_pruned() {
        let mut cache = ReplayCache::new();
        cache.first_use("old", 10);
        cache.first_use("new", 50);
        cache.prune(20);
        assert_eq!(cache.len(), 1);
        assert!(!cache.first_use("new", 50));
    }
}
