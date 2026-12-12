//! Players the lobby has banned, from heartbeat replies. Connected matches
//! are kicked; new tickets for them are refused for a while, in case one was
//! issued just before the ban.

use std::time::{Duration, Instant};

use serde::Deserialize;

/// Long enough to outlive any ticket the lobby issued before the ban.
pub const REVOCATION_MEMORY: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Revocation {
    pub player: String,
    /// `None` bans the player in every app.
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub reason: String,
}

impl Revocation {
    pub fn matches(&self, player: &str, app: &str) -> bool {
        self.player == player && self.app.as_deref().is_none_or(|a| a == app)
    }
}

/// The body a lobby returns for a heartbeat. Other relays' endpoints may
/// return nothing, which is fine.
#[derive(Debug, Default, Deserialize)]
pub struct HeartbeatReply {
    #[serde(default)]
    pub revoked: Vec<Revocation>,
}

#[derive(Default)]
pub struct Revocations {
    entries: Vec<(Revocation, Instant)>,
}

impl Revocations {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, revocation: Revocation, now: Instant) {
        let until = now + REVOCATION_MEMORY;
        match self.entries.iter_mut().find(|(r, _)| r.player == revocation.player && r.app == revocation.app) {
            Some(entry) => *entry = (revocation, until),
            None => self.entries.push((revocation, until)),
        }
    }

    pub fn find(&self, player: &str, app: &str) -> Option<&Revocation> {
        self.entries.iter().map(|(r, _)| r).find(|r| r.matches(player, app))
    }

    pub fn prune(&mut self, now: Instant) {
        self.entries.retain(|(_, until)| *until > now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rev(player: &str, app: Option<&str>) -> Revocation {
        Revocation { player: player.into(), app: app.map(Into::into), reason: "cheating".into() }
    }

    #[test]
    fn app_bans_match_one_app_and_global_bans_match_all() {
        let mut r = Revocations::new();
        let now = Instant::now();
        r.add(rev("device:a", Some("game")), now);
        r.add(rev("device:b", None), now);
        assert!(r.find("device:a", "game").is_some());
        assert!(r.find("device:a", "other").is_none());
        assert!(r.find("device:b", "anything").is_some());
        assert!(r.find("device:c", "game").is_none());
    }

    #[test]
    fn revocations_are_forgotten_after_a_while() {
        let mut r = Revocations::new();
        let now = Instant::now();
        r.add(rev("device:a", None), now);
        r.add(rev("device:a", None), now);
        r.prune(now + REVOCATION_MEMORY + Duration::from_secs(1));
        assert!(r.find("device:a", "game").is_none());
    }

    #[test]
    fn lobby_replies_parse() {
        let reply: HeartbeatReply = serde_json::from_str(
            r#"{"revoked":[{"player":"device:a","app":null,"reason":"x"},{"player":"device:b","app":"game"}]}"#,
        ).unwrap();
        assert_eq!(reply.revoked.len(), 2);
        let empty: HeartbeatReply = serde_json::from_str("{}").unwrap();
        assert!(empty.revoked.is_empty());
    }
}
