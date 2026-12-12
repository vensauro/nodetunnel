//! The relays this lobby can send players to, and the rooms on them.
//!
//! Relays report themselves with heartbeats (address, load, rooms). This is
//! in memory: it rebuilds itself from heartbeats within one interval after a
//! restart. Several lobby instances would each need the heartbeats, or a
//! shared store; that comes with scaling the lobby out.

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use nodetunnel_ticket::RelayPublicKey;
use serde::{Deserialize, Serialize};

use crate::stats::UsageBatch;

/// What a relay POSTs to `/v1/relays/heartbeat`.
#[derive(Debug, Clone, Deserialize)]
pub struct Heartbeat {
    pub relay_id: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub players: usize,
    /// `host:port` clients should use. Empty if the relay doesn't know it.
    #[serde(default)]
    pub address: String,
    /// Every room on the relay. Missing from older relays.
    #[serde(default)]
    pub room_list: Vec<RelayRoom>,
    /// Connected players per app.
    #[serde(default)]
    pub app_players: HashMap<String, usize>,
    #[serde(default)]
    pub usage: Option<UsageBatch>,
    /// Where to encrypt session keys to. Missing from older relays, whose
    /// players connect unencrypted.
    #[serde(default)]
    pub public_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RelayRoom {
    pub code: String,
    pub app: String,
    pub public: bool,
    #[serde(default)]
    pub metadata: String,
    pub players: usize,
    /// Player ID of the host, when it connected with a ticket.
    #[serde(default)]
    pub host: Option<String>,
}

struct LiveRelay {
    address: String,
    players: usize,
    rooms: Vec<RelayRoom>,
    app_players: HashMap<String, usize>,
    public_key: Option<RelayPublicKey>,
    last_seen: Instant,
}

/// A relay a player can be sent to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub relay_id: String,
    pub address: String,
    /// Set when the relay takes encrypted connections.
    pub public_key: Option<RelayPublicKey>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PublicRoom {
    pub code: String,
    pub metadata: String,
    pub players: usize,
    pub relay_id: String,
}

pub struct Relays {
    /// From config: always up, address fixed.
    fixed: HashMap<String, String>,
    live: RwLock<HashMap<String, LiveRelay>>,
    timeout: Duration,
}

impl Relays {
    /// `fixed` entries are `relay_id=host:port`.
    pub fn new(fixed: &[String], timeout: Duration) -> Result<Self, String> {
        let mut map = HashMap::new();
        for spec in fixed.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let (id, addr) = spec.split_once('=').ok_or_else(|| format!("RELAYS entry `{spec}` must be relay_id=host:port"))?;
            map.insert(id.trim().to_string(), addr.trim().to_string());
        }
        Ok(Self { fixed: map, live: RwLock::new(HashMap::new()), timeout })
    }

    pub fn heartbeat(&self, hb: Heartbeat, public_key: Option<RelayPublicKey>, now: Instant) {
        let mut live = self.live.write().expect("relays lock");
        live.insert(hb.relay_id, LiveRelay {
            address: hb.address,
            players: hb.players,
            rooms: hb.room_list,
            app_players: hb.app_players,
            public_key,
            last_seen: now,
        });
    }

    fn is_up(&self, relay: &LiveRelay, now: Instant) -> bool {
        now.duration_since(relay.last_seen) < self.timeout
    }

    /// Where clients reach `relay_id`: the configured address wins.
    fn address_of(&self, id: &str, relay: Option<&LiveRelay>) -> Option<String> {
        self.fixed.get(id).cloned()
            .or_else(|| relay.map(|r| r.address.clone()).filter(|a| !a.is_empty()))
    }

    /// The least loaded relay that is up and has an address.
    pub fn pick(&self, now: Instant) -> Option<Target> {
        let live = self.live.read().expect("relays lock");
        let mut candidates: Vec<(usize, Target)> = Vec::new();

        for (id, relay) in live.iter().filter(|(_, r)| self.is_up(r, now)) {
            if let Some(address) = self.address_of(id, Some(relay)) {
                candidates.push((relay.players, Target { relay_id: id.clone(), address, public_key: relay.public_key.clone() }));
            }
        }
        for (id, address) in &self.fixed {
            if !live.get(id).is_some_and(|r| self.is_up(r, now)) {
                candidates.push((usize::MAX / 2, Target { relay_id: id.clone(), address: address.clone(), public_key: None }));
            }
        }

        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.relay_id.cmp(&b.1.relay_id)));
        candidates.into_iter().next().map(|(_, t)| t)
    }

    /// Players of `app` connected right now, across every relay that is up.
    pub fn players_of(&self, app: &str, now: Instant) -> usize {
        let live = self.live.read().expect("relays lock");
        live.values()
            .filter(|r| self.is_up(r, now))
            .filter_map(|r| r.app_players.get(app))
            .fold(0, |sum, n| sum.saturating_add(*n))
    }

    /// The relay hosting room `code` of `app`.
    pub fn find_room(&self, app: &str, code: &str, now: Instant) -> Option<Target> {
        let live = self.live.read().expect("relays lock");
        live.iter()
            .filter(|(_, r)| self.is_up(r, now))
            .find(|(_, r)| r.rooms.iter().any(|room| room.app == app && room.code == code))
            .and_then(|(id, r)| Some(Target { relay_id: id.clone(), address: self.address_of(id, Some(r))?, public_key: r.public_key.clone() }))
    }

    /// Public rooms of `app` across every relay that is up.
    pub fn public_rooms(&self, app: &str, limit: usize, now: Instant) -> Vec<PublicRoom> {
        let live = self.live.read().expect("relays lock");
        let mut rooms: Vec<PublicRoom> = live.iter()
            .filter(|(_, r)| self.is_up(r, now))
            .flat_map(|(id, r)| {
                r.rooms.iter()
                    .filter(|room| room.app == app && room.public)
                    .map(move |room| PublicRoom {
                        code: room.code.clone(),
                        metadata: room.metadata.clone(),
                        players: room.players,
                        relay_id: id.clone(),
                    })
            })
            .collect();
        rooms.sort_by(|a, b| a.code.cmp(&b.code));
        rooms.truncate(limit);
        rooms
    }

    pub fn prune(&self, now: Instant) {
        let timeout = self.timeout;
        self.live.write().expect("relays lock").retain(|_, r| now.duration_since(r.last_seen) < timeout * 4);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hb(id: &str, players: usize, rooms: Vec<RelayRoom>) -> Heartbeat {
        Heartbeat {
            relay_id: id.into(),
            version: "0.1.0".into(),
            players,
            address: format!("{id}.example:8080"),
            room_list: rooms,
            app_players: HashMap::new(),
            usage: None,
            public_key: None,
        }
    }

    fn room(code: &str, app: &str, public: bool) -> RelayRoom {
        RelayRoom { code: code.into(), app: app.into(), public, metadata: String::new(), players: 1, host: None }
    }

    #[test]
    fn picks_the_least_loaded_live_relay() {
        let relays = Relays::new(&[], Duration::from_secs(90)).unwrap();
        let now = Instant::now();
        assert_eq!(relays.pick(now), None);
        relays.heartbeat(hb("busy", 50, vec![]), None, now);
        relays.heartbeat(hb("quiet", 3, vec![]), None, now);
        assert_eq!(relays.pick(now).unwrap().relay_id, "quiet");
        assert_eq!(relays.pick(now + Duration::from_secs(91)), None, "both timed out");
    }

    #[test]
    fn fixed_relays_are_a_fallback_and_override_addresses() {
        let relays = Relays::new(&["main=1.2.3.4:8080".into()], Duration::from_secs(90)).unwrap();
        let now = Instant::now();
        assert_eq!(relays.pick(now).unwrap().address, "1.2.3.4:8080");

        relays.heartbeat(hb("main", 10, vec![room("ABC123", "game", true)]), None, now);
        assert_eq!(relays.find_room("game", "ABC123", now).unwrap().address, "1.2.3.4:8080");
    }

    #[test]
    fn rooms_are_found_per_app_and_listed_when_public() {
        let relays = Relays::new(&[], Duration::from_secs(90)).unwrap();
        let now = Instant::now();
        relays.heartbeat(hb("r1", 2, vec![room("AAAAAA", "game", true), room("BBBBBB", "game", false)]), None, now);
        relays.heartbeat(hb("r2", 2, vec![room("CCCCCC", "other", true)]), None, now);

        assert_eq!(relays.find_room("game", "BBBBBB", now).unwrap().relay_id, "r1");
        assert_eq!(relays.find_room("other", "AAAAAA", now), None);

        let listed: Vec<_> = relays.public_rooms("game", 10, now).into_iter().map(|r| r.code).collect();
        assert_eq!(listed, vec!["AAAAAA"]);
    }

    #[test]
    fn bad_fixed_entries_are_rejected() {
        assert!(Relays::new(&["no-equals".into()], Duration::from_secs(1)).is_err());
    }
}
