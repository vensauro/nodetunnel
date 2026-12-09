//! Per-app policy: which login providers an app accepts and what each trust
//! level may do. Stored as JSON per app; apps without one use the lobby's
//! default policy.
//!
//! ```json
//! {
//!   "providers": ["device"],
//!   "default":   { "can_host": true, "max_room_size": 16 },
//!   "trust": {
//!     "anonymous":      { "can_host_public": false, "bandwidth_bytes_per_sec": 32768, "rooms_per_hour": 5 },
//!     "platform_owner": { "bandwidth_bytes_per_sec": 65536, "rooms_per_hour": 60 }
//!   }
//! }
//! ```
//! A trust entry overrides `default` field by field. Missing fields mean
//! "allowed" / "no extra limit".

use std::collections::BTreeMap;

use nodetunnel_ticket::{Limits, Trust};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppPolicy {
    /// Login providers this app accepts. `None` accepts every provider the
    /// lobby has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<Vec<String>>,
    #[serde(default)]
    pub default: Rules,
    /// Keyed by trust level: `anonymous`, `account`, `attested`, `platform_owner`.
    #[serde(default)]
    pub trust: BTreeMap<String, Rules>,
}

/// What a player may do. `None` = allowed / unlimited.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_join: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_host: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_host_public: Option<bool>,
    /// Players in a hosted room, host included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_room_size: Option<u32>,
    /// Relay egress to the player.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_bytes_per_sec: Option<u64>,
    /// Host tickets per player per hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rooms_per_hour: Option<u32>,
}

impl Rules {
    fn or(&self, fallback: &Rules) -> Rules {
        Rules {
            can_join: self.can_join.or(fallback.can_join),
            can_host: self.can_host.or(fallback.can_host),
            can_host_public: self.can_host_public.or(fallback.can_host_public),
            max_room_size: self.max_room_size.or(fallback.max_room_size),
            bandwidth_bytes_per_sec: self.bandwidth_bytes_per_sec.or(fallback.bandwidth_bytes_per_sec),
            rooms_per_hour: self.rooms_per_hour.or(fallback.rooms_per_hour),
        }
    }

    pub fn may_join(&self) -> bool {
        self.can_join != Some(false)
    }

    pub fn may_host(&self) -> bool {
        self.can_host != Some(false)
    }

    /// The `lim` claim for a host ticket.
    pub fn host_limits(&self) -> Limits {
        Limits {
            bandwidth_bytes_per_sec: self.bandwidth_bytes_per_sec,
            max_room_size: self.max_room_size,
            can_host: None, // the lobby already refused the ticket if not allowed
            can_host_public: self.can_host_public,
        }
    }

    /// The `lim` claim for a join ticket.
    pub fn join_limits(&self) -> Limits {
        Limits { bandwidth_bytes_per_sec: self.bandwidth_bytes_per_sec, ..Limits::default() }
    }
}

impl AppPolicy {
    pub fn rules_for(&self, trust: Trust) -> Rules {
        match self.trust.get(trust.as_str()) {
            Some(rules) => rules.or(&self.default),
            None => self.default.clone(),
        }
    }

    pub fn accepts_provider(&self, provider: &str) -> bool {
        self.providers.as_ref().is_none_or(|list| list.iter().any(|p| p == provider))
    }

    /// Rejects policies that parse but can't be right.
    pub fn validate(&self) -> Result<(), String> {
        for key in self.trust.keys() {
            if Trust::parse(key).is_none() {
                return Err(format!(
                    "unknown trust level `{key}`; use anonymous, account, attested or platform_owner"
                ));
            }
        }
        for rules in std::iter::once(&self.default).chain(self.trust.values()) {
            if rules.max_room_size == Some(0) || rules.max_room_size == Some(1) {
                return Err("max_room_size must be at least 2 (it counts the host)".into());
            }
            if rules.bandwidth_bytes_per_sec == Some(0) {
                return Err("bandwidth_bytes_per_sec must be positive".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(json: &str) -> AppPolicy {
        let p: AppPolicy = serde_json::from_str(json).unwrap();
        p.validate().unwrap();
        p
    }

    #[test]
    fn empty_policy_allows_everything() {
        let rules = AppPolicy::default().rules_for(Trust::Anonymous);
        assert!(rules.may_join() && rules.may_host());
        assert!(rules.host_limits().is_empty());
        assert!(AppPolicy::default().accepts_provider("steam"));
    }

    #[test]
    fn trust_entries_override_the_default_field_by_field() {
        let p = policy(r#"{
            "default": { "max_room_size": 16, "bandwidth_bytes_per_sec": 65536 },
            "trust": { "anonymous": { "can_host_public": false, "bandwidth_bytes_per_sec": 32768 } }
        }"#);
        let anon = p.rules_for(Trust::Anonymous);
        assert_eq!(anon.bandwidth_bytes_per_sec, Some(32768));
        assert_eq!(anon.max_room_size, Some(16), "inherited");
        assert_eq!(anon.can_host_public, Some(false));

        let owner = p.rules_for(Trust::PlatformOwner);
        assert_eq!(owner.bandwidth_bytes_per_sec, Some(65536));
        assert_eq!(owner.can_host_public, None);

        let lim = anon.host_limits();
        assert!(!lim.allows_hosting(true) && lim.allows_hosting(false));
        assert_eq!(anon.join_limits().max_room_size, None, "join tickets carry no room size");
    }

    #[test]
    fn providers_list_restricts_logins() {
        let p = policy(r#"{ "providers": ["steam"] }"#);
        assert!(!p.accepts_provider("device"));
        assert!(p.accepts_provider("steam"));
    }

    #[test]
    fn bad_policies_are_rejected() {
        assert!(serde_json::from_str::<AppPolicy>(r#"{ "defualt": {} }"#).is_err(), "typos are caught");
        let p: AppPolicy = serde_json::from_str(r#"{ "trust": { "vip": {} } }"#).unwrap();
        assert!(p.validate().is_err());
        let p: AppPolicy = serde_json::from_str(r#"{ "default": { "max_room_size": 1 } }"#).unwrap();
        assert!(p.validate().is_err());
    }
}
