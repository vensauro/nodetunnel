//! Usage counters per app, reported with heartbeats.
//!
//! Counters are collected into numbered batches. A batch is resent unchanged
//! until a heartbeat carrying it succeeds, and the lobby ignores a number it
//! has already stored, so a lost request or reply neither loses nor
//! double-counts usage. What has not been delivered is lost on restart.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::Serialize;

/// Players tracked per app and batch for "who hits limits".
const MAX_LIMITED_PLAYERS: usize = 20;
/// Apps per batch; the rest go in the next ones. Keeps heartbeats small.
const MAX_APPS_PER_BATCH: usize = 50;

type Counts = BTreeMap<&'static str, u64>;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Usage {
    /// Game data sent to players, with estimated framing. No acks or resends.
    pub bytes: u64,
    pub rooms: u64,
    pub disconnects: Counts,
    pub rejected: Counts,
    pub limit_hits: Counts,
    /// Limit hits by player ID, for clients with a ticket.
    pub limited_players: HashMap<String, u64>,
}

impl Usage {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn disconnect(&mut self, cause: &'static str) {
        *self.disconnects.entry(cause).or_default() += 1;
    }

    pub fn reject(&mut self, reason: &'static str) {
        *self.rejected.entry(reason).or_default() += 1;
    }

    pub fn limit_hit(&mut self, kind: &'static str, player: Option<&str>) {
        *self.limit_hits.entry(kind).or_default() += 1;
        let Some(player) = player else { return };
        if let Some(hits) = self.limited_players.get_mut(player) {
            *hits += 1;
        } else if self.limited_players.len() < MAX_LIMITED_PLAYERS {
            self.limited_players.insert(player.to_string(), 1);
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AppUsage {
    /// Empty for clients rejected before their app was known.
    pub app: String,
    #[serde(flatten)]
    pub usage: Usage,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageBatch {
    /// Random per process, so numbering can restart at 1.
    pub boot_id: String,
    pub seq: u64,
    pub apps: Vec<AppUsage>,
}

pub struct UsageOutbox {
    boot_id: String,
    next_seq: u64,
    unconfirmed: Option<UsageBatch>,
    /// Collected, but didn't fit the batches so far.
    waiting: VecDeque<AppUsage>,
    confirmed: Arc<AtomicU64>,
}

impl UsageOutbox {
    pub fn new() -> Self {
        Self {
            boot_id: format!("{:032x}", rand::random::<u128>()),
            next_seq: 1,
            unconfirmed: None,
            waiting: VecDeque::new(),
            confirmed: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The batch to send now: the unconfirmed one, or a new one made from
    /// what `sources` collected since. `None` when there is nothing to report.
    pub fn batch<'a>(&mut self, sources: impl Iterator<Item = (&'a str, &'a mut Usage)>) -> Option<UsageBatch> {
        if self.unconfirmed.as_ref().is_some_and(|b| b.seq <= self.confirmed.load(Ordering::Relaxed)) {
            self.unconfirmed = None;
        }
        if self.unconfirmed.is_none() {
            if self.waiting.is_empty() {
                self.waiting.extend(sources
                    .filter(|(_, usage)| !usage.is_empty())
                    .map(|(app, usage)| AppUsage { app: app.to_string(), usage: std::mem::take(usage) }));
            }
            let count = self.waiting.len().min(MAX_APPS_PER_BATCH);
            let apps: Vec<AppUsage> = self.waiting.drain(..count).collect();
            if !apps.is_empty() {
                self.unconfirmed = Some(UsageBatch { boot_id: self.boot_id.clone(), seq: self.next_seq, apps });
                self.next_seq += 1;
            }
        }
        self.unconfirmed.clone()
    }

    /// Raise this to a batch's `seq` once it was delivered.
    pub fn confirmed(&self) -> Arc<AtomicU64> {
        self.confirmed.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_is_resent_unchanged_until_confirmed() {
        let mut outbox = UsageOutbox::new();
        let mut usage = Usage { bytes: 100, ..Usage::default() };

        let first = outbox.batch([("game", &mut usage)].into_iter()).unwrap();
        assert_eq!((first.seq, first.apps[0].usage.bytes), (1, 100));

        // Usage collected meanwhile waits for the next batch.
        usage.bytes += 7;
        let again = outbox.batch([("game", &mut usage)].into_iter()).unwrap();
        assert_eq!((again.seq, again.apps[0].usage.bytes), (1, 100));

        outbox.confirmed().fetch_max(1, Ordering::Relaxed);
        let second = outbox.batch([("game", &mut usage)].into_iter()).unwrap();
        assert_eq!((second.seq, second.apps[0].usage.bytes), (2, 7));

        outbox.confirmed().fetch_max(2, Ordering::Relaxed);
        assert!(outbox.batch([("game", &mut usage)].into_iter()).is_none());
    }

    #[test]
    fn many_apps_are_split_over_batches() {
        let mut outbox = UsageOutbox::new();
        let mut usages = vec![Usage { bytes: 1, ..Usage::default() }; MAX_APPS_PER_BATCH + 1];
        let mut sizes = Vec::new();
        while let Some(batch) = outbox.batch(usages.iter_mut().map(|u| ("game", u))) {
            sizes.push(batch.apps.len());
            outbox.confirmed().fetch_max(batch.seq, Ordering::Relaxed);
        }
        assert_eq!(sizes, [MAX_APPS_PER_BATCH, 1]);
    }

    #[test]
    fn limited_players_are_bounded() {
        let mut usage = Usage::default();
        for i in 0..MAX_LIMITED_PLAYERS + 10 {
            usage.limit_hit("join_attempts", Some(&format!("device:{i}")));
        }
        usage.limit_hit("join_attempts", Some("device:0"));
        usage.limit_hit("join_attempts", None);
        assert_eq!(usage.limited_players.len(), MAX_LIMITED_PLAYERS);
        assert_eq!(usage.limited_players["device:0"], 2);
        assert_eq!(usage.limit_hits["join_attempts"], MAX_LIMITED_PLAYERS as u64 + 12);
    }
}
