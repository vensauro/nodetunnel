//! App and global bans on players and IPs. Room bans live on the relay.

use std::net::IpAddr;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};

use crate::apps::is_valid_app_id;

pub const MAX_TARGET_LEN: usize = 128;
pub const MAX_REASON_LEN: usize = 500;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Ban {
    pub id: i64,
    pub scope: String,
    pub app: Option<String>,
    pub target_kind: String,
    pub target: String,
    pub reason: String,
    pub author: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub lifted_at: Option<i64>,
    pub lifted_by: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBan {
    /// `app` or `global`.
    pub scope: String,
    #[serde(default)]
    pub app: Option<String>,
    /// `player` or `ip`.
    pub target_kind: String,
    /// A player ID (`device:…`), an IP, or a CIDR range.
    pub target: String,
    pub reason: String,
    /// Who is banning, for the audit log (e.g. the dashboard user's email).
    pub author: String,
    /// Omit for a permanent ban.
    #[serde(default)]
    pub expires_in_secs: Option<i64>,
}

impl NewBan {
    pub fn validate(&self) -> Result<(), String> {
        match (self.scope.as_str(), &self.app) {
            ("app", Some(app)) if is_valid_app_id(app) => {}
            ("app", _) => return Err("scope `app` needs a valid `app`".into()),
            ("global", None) => {}
            ("global", Some(_)) => return Err("scope `global` takes no `app`".into()),
            (other, _) => return Err(format!("unknown scope `{other}`; use app or global")),
        }
        match self.target_kind.as_str() {
            "player" => {
                if self.target.is_empty() || self.target.len() > MAX_TARGET_LEN || !self.target.contains(':') {
                    return Err("player targets look like provider:subject".into());
                }
            }
            "ip" => {
                if parse_net(&self.target).is_none() {
                    return Err(format!("`{}` is not an IP or CIDR range", self.target));
                }
            }
            other => return Err(format!("unknown target_kind `{other}`; use player or ip")),
        }
        if self.reason.trim().is_empty() || self.reason.len() > MAX_REASON_LEN {
            return Err(format!("reason is required, up to {MAX_REASON_LEN} bytes"));
        }
        if self.author.trim().is_empty() || self.author.len() > MAX_TARGET_LEN {
            return Err("author is required".into());
        }
        if self.expires_in_secs.is_some_and(|s| s <= 0) {
            return Err("expires_in_secs must be positive".into());
        }
        Ok(())
    }
}

pub fn parse_net(s: &str) -> Option<IpNet> {
    let s = s.trim();
    s.parse::<IpNet>().ok().or_else(|| s.parse::<IpAddr>().ok().map(IpNet::from))
}

/// The first IP ban that covers `ip`.
pub fn find_ip_ban(bans: &[Ban], ip: IpAddr) -> Option<&Ban> {
    bans.iter().find(|b| parse_net(&b.target).is_some_and(|net| net.contains(&ip)))
}

/// What a player sees. Reasons are written for moderators, so only a
/// generic message goes out.
pub fn player_message(ban: &Ban) -> String {
    match ban.expires_at {
        Some(at) => format!("You are banned until {}", format_unix(at)),
        None => "You are banned".to_string(),
    }
}

pub(crate) fn format_unix(at: i64) -> String {
    time_fmt(at).unwrap_or_else(|| at.to_string())
}

fn time_fmt(at: i64) -> Option<String> {
    // Days since the epoch → civil date (Howard Hinnant's algorithm), UTC.
    let days = at.div_euclid(86_400);
    let secs = at.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(format!("{year:04}-{month:02}-{day:02} {:02}:{:02} UTC", secs / 3600, secs % 3600 / 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_ban(scope: &str, app: Option<&str>, kind: &str, target: &str) -> NewBan {
        NewBan {
            scope: scope.into(),
            app: app.map(Into::into),
            target_kind: kind.into(),
            target: target.into(),
            reason: "spam".into(),
            author: "mod@example.com".into(),
            expires_in_secs: None,
        }
    }

    #[test]
    fn valid_bans_pass() {
        assert!(new_ban("app", Some("game"), "player", "device:abc").validate().is_ok());
        assert!(new_ban("global", None, "ip", "198.51.100.0/24").validate().is_ok());
        assert!(new_ban("global", None, "ip", "2001:db8::1").validate().is_ok());
    }

    #[test]
    fn invalid_bans_fail() {
        assert!(new_ban("app", None, "player", "device:abc").validate().is_err());
        assert!(new_ban("global", Some("game"), "player", "device:abc").validate().is_err());
        assert!(new_ban("room", None, "player", "device:abc").validate().is_err());
        assert!(new_ban("global", None, "player", "no-provider").validate().is_err());
        assert!(new_ban("global", None, "ip", "999.1.1.1").validate().is_err());
        assert!(new_ban("global", None, "device", "x:y").validate().is_err());
    }

    #[test]
    fn ip_bans_match_ranges() {
        let ban = |target: &str| Ban {
            id: 1, scope: "global".into(), app: None, target_kind: "ip".into(), target: target.into(),
            reason: String::new(), author: String::new(), created_at: 0, expires_at: None,
            lifted_at: None, lifted_by: None,
        };
        let bans = vec![ban("10.0.0.0/8"), ban("192.0.2.5")];
        assert!(find_ip_ban(&bans, "10.1.2.3".parse().unwrap()).is_some());
        assert!(find_ip_ban(&bans, "192.0.2.5".parse().unwrap()).is_some());
        assert!(find_ip_ban(&bans, "192.0.2.6".parse().unwrap()).is_none());
    }

    #[test]
    fn expiry_is_shown_as_a_date() {
        assert_eq!(format_unix(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_unix(1_798_675_200), "2026-12-31 00:00 UTC");
    }
}
