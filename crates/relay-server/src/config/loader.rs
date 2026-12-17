use crate::config::error::ConfigError;
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;

#[derive(Deserialize, Debug)]
pub struct Config {
    #[serde(default = "defaults::udp_bind_address")]
    pub udp_bind_address: String,

    /// How clients authenticate: any of `open`, `app_id`, `ticket`.
    #[serde(default = "defaults::auth_modes")]
    pub auth_modes: Vec<String>,

    /// Trusted ticket issuers, `name:k4.public.…`. Needed for `ticket` mode.
    #[serde(default = "defaults::empty_list")]
    pub ticket_issuers: Vec<String>,

    /// Ignore every unencrypted packet. Needs `encryption_key_file`, or
    /// `ticket` as the only mode and a lobby that gets this relay's heartbeats.
    #[serde(default)]
    pub require_encryption: bool,

    /// File with this relay's long-term key, made on first start. With it,
    /// players connecting without a lobby can encrypt: give them the public
    /// key the relay logs at start. Empty: only lobby tickets encrypt.
    #[serde(default = "defaults::empty_string")]
    pub encryption_key_file: String,

    #[serde(default = "defaults::whitelist")]
    pub whitelist: Vec<String>,

    /// IPs or CIDR ranges refused at authentication, e.g. `203.0.113.7,198.51.100.0/24`.
    #[serde(default = "defaults::empty_list")]
    pub banned_ips: Vec<String>,

    #[serde(default = "defaults::allowed_versions")]
    pub allowed_versions: Vec<String>,

    #[serde(default = "defaults::empty_string")]
    pub remote_whitelist_endpoint: String,

    #[serde(default = "defaults::empty_string")]
    pub remote_whitelist_token: String,

    #[serde(default = "defaults::empty_string")]
    pub relay_id: String,

    /// Endpoint the relay POSTs a liveness heartbeat to. Empty disables it.
    /// With a lobby: `https://<lobby>/v1/relays/heartbeat`.
    #[serde(default = "defaults::empty_string")]
    pub heartbeat_endpoint: String,

    /// Seconds between regular heartbeats. A lobby's bans reach this relay
    /// with the next heartbeat reply, so this is how long a banned player
    /// can stay connected.
    #[serde(default = "defaults::heartbeat_interval_secs")]
    pub heartbeat_interval_secs: u64,

    /// Sent as `X-Relay-Token` with heartbeats. Empty uses `remote_whitelist_token`.
    #[serde(default = "defaults::empty_string")]
    pub heartbeat_token: String,

    /// `host:port` players should connect to, reported in heartbeats so a
    /// lobby can send players here. Empty if the lobby configures it.
    #[serde(default = "defaults::empty_string")]
    pub public_address: String,

    /// Sustained egress allowed to a single client.
    #[serde(default = "defaults::max_client_bytes_per_sec")]
    pub max_client_bytes_per_sec: u64,

    /// Sustained egress allowed across every client at once.
    #[serde(default = "defaults::max_global_bytes_per_sec")]
    pub max_global_bytes_per_sec: u64,

    /// Relayed gameplay egress allowed in a day. This is what bounds the bill.
    #[serde(default = "defaults::max_daily_bytes")]
    pub max_daily_bytes: u64,

    /// Control-plane egress allowed in a day, on top of `max_daily_bytes`.
    /// Kept separate so a throttled relay can still tell clients why.
    #[serde(default = "defaults::max_daily_control_bytes")]
    pub max_daily_control_bytes: u64,

    /// Window the rate limits are sliced into.
    #[serde(default = "defaults::traffic_interval_ms")]
    pub traffic_interval_ms: u64,

    /// Lifetime egress to one session before it is dropped.
    #[serde(default = "defaults::max_session_bytes")]
    pub max_session_bytes: u64,

    /// How long a single session may live.
    #[serde(default = "defaults::max_session_secs")]
    pub max_session_secs: u64,
}

impl Config {
    /// `banned_ips` parsed. A plain IP is a single-address range.
    pub fn banned_ip_nets(&self) -> Result<Vec<ipnet::IpNet>, ConfigError> {
        self.banned_ips.iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.parse::<ipnet::IpNet>()
                    .or_else(|_| s.parse::<std::net::IpAddr>().map(ipnet::IpNet::from))
                    .map_err(|_| ConfigError::Invalid(format!("banned_ips: `{s}` is not an IP or CIDR range")))
            })
            .collect()
    }
}

pub fn load_config(path: &str) -> Result<Config, ConfigError> {
    let config_path = PathBuf::from(path);

    let config = if config_path.exists() {
        let config_str = fs::read_to_string(path)?;
        toml::from_str(&config_str)?
    } else {
        // Fatal on purpose. Falling back to defaults would silently drop every limit.
        envy::from_env::<Config>()?
    };

    validate(&config)?;

    Ok(config)
}

fn validate(config: &Config) -> Result<(), ConfigError> {
    // 0 never means "unlimited".
    let limits = [
        ("max_client_bytes_per_sec", config.max_client_bytes_per_sec),
        ("max_global_bytes_per_sec", config.max_global_bytes_per_sec),
        ("max_daily_bytes", config.max_daily_bytes),
        ("max_daily_control_bytes", config.max_daily_control_bytes),
        ("traffic_interval_ms", config.traffic_interval_ms),
        ("max_session_bytes", config.max_session_bytes),
        ("max_session_secs", config.max_session_secs),
    ];

    for (name, value) in limits {
        if value == 0 {
            return Err(ConfigError::Invalid(format!(
                "{name} is 0; it must be a positive value (0 does not mean unlimited)"
            )));
        }
    }

    if config.max_client_bytes_per_sec > config.max_global_bytes_per_sec {
        return Err(ConfigError::Invalid(format!(
            "max_client_bytes_per_sec ({}) is above max_global_bytes_per_sec ({}), \
             so the per-client limit could never be reached",
            config.max_client_bytes_per_sec, config.max_global_bytes_per_sec
        )));
    }

    let modes = config.auth_settings()?.modes;
    if config.require_encryption && !config.encryption_key_file.is_empty() {
        if modes.ticket && config.heartbeat_endpoint.is_empty() {
            return Err(ConfigError::Invalid(
                "require_encryption with ticket mode needs heartbeat_endpoint: that is how the lobby gets this relay's key".into(),
            ));
        }
    } else if config.require_encryption {
        if modes.accepts_app_id() || !modes.ticket {
            return Err(ConfigError::Invalid(
                "require_encryption needs encryption_key_file, or auth_modes=ticket so lobby tickets carry the keys".into(),
            ));
        }
        if config.heartbeat_endpoint.is_empty() {
            return Err(ConfigError::Invalid(
                "require_encryption needs heartbeat_endpoint: that is how the lobby gets this relay's key".into(),
            ));
        }
    }
    config.banned_ip_nets()?;

    if !(1..=300).contains(&config.heartbeat_interval_secs) {
        return Err(ConfigError::Invalid(format!(
            "heartbeat_interval_secs ({}) must be 1..=300",
            config.heartbeat_interval_secs
        )));
    }

    if config.traffic_interval_ms > 60_000 {
        return Err(ConfigError::Invalid(format!(
            "traffic_interval_ms ({}) is above 60000; a window that long lets a \
             burst run for a minute before the limit applies",
            config.traffic_interval_ms
        )));
    }

    Ok(())
}

mod defaults {
    pub fn udp_bind_address() -> String { "0.0.0.0:8080".to_string() }
    pub fn whitelist() -> Vec<String> { vec![] }
    /// Today's behavior, so existing configs keep working.
    pub fn auth_modes() -> Vec<String> { vec!["app_id".to_string()] }
    pub fn empty_list() -> Vec<String> { vec![] }
    pub fn heartbeat_interval_secs() -> u64 { 30 }
    pub fn allowed_versions() -> Vec<String> { vec![] }
    pub fn empty_string() -> String { "".to_string() }

    pub fn max_client_bytes_per_sec() -> u64 { 64 * 1024 }
    pub fn max_global_bytes_per_sec() -> u64 { 2_000_000 }
    pub fn max_daily_bytes() -> u64 { 5_000_000_000 }
    /// 5% of the gameplay budget.
    pub fn max_daily_control_bytes() -> u64 { 250_000_000 }
    /// At the default per-client rate one window is exactly `MAX_RELIABLE_SEND_BYTES`.
    pub fn traffic_interval_ms() -> u64 { 250 }
    pub fn max_session_bytes() -> u64 { 2_000_000_000 }
    pub fn max_session_secs() -> u64 { 4 * 60 * 60 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> Config {
        Config {
            udp_bind_address: defaults::udp_bind_address(),
            auth_modes: defaults::auth_modes(),
            banned_ips: defaults::empty_list(),
            ticket_issuers: defaults::empty_list(),
            require_encryption: false,
            encryption_key_file: defaults::empty_string(),
            whitelist: defaults::whitelist(),
            allowed_versions: defaults::allowed_versions(),
            remote_whitelist_endpoint: defaults::empty_string(),
            remote_whitelist_token: defaults::empty_string(),
            relay_id: defaults::empty_string(),
            heartbeat_endpoint: defaults::empty_string(),
            heartbeat_interval_secs: defaults::heartbeat_interval_secs(),
            heartbeat_token: defaults::empty_string(),
            public_address: defaults::empty_string(),
            max_client_bytes_per_sec: defaults::max_client_bytes_per_sec(),
            max_global_bytes_per_sec: defaults::max_global_bytes_per_sec(),
            max_daily_bytes: defaults::max_daily_bytes(),
            max_daily_control_bytes: defaults::max_daily_control_bytes(),
            traffic_interval_ms: defaults::traffic_interval_ms(),
            max_session_bytes: defaults::max_session_bytes(),
            max_session_secs: defaults::max_session_secs(),
        }
    }

    #[test]
    fn defaults_are_valid() {
        assert!(validate(&valid()).is_ok());
    }

    #[test]
    fn requiring_encryption_needs_tickets_and_a_lobby() {
        let (_, public) = nodetunnel_ticket::generate_keypair().unwrap();
        let mut config = valid();
        config.require_encryption = true;
        config.heartbeat_endpoint = "https://lobby.example/v1/relays/heartbeat".into();
        assert!(validate(&config).is_err(), "app_id mode");

        config.relay_id = "relay-1".into();
        config.ticket_issuers = vec![format!("lobby:{public}")];
        config.auth_modes = vec!["ticket".into(), "open".into()];
        assert!(validate(&config).is_err(), "open too");

        config.auth_modes = vec!["ticket".into()];
        assert!(validate(&config).is_ok());

        config.heartbeat_endpoint = String::new();
        assert!(validate(&config).is_err(), "no lobby");
    }

    #[test]
    fn requiring_encryption_with_a_key_file_allows_app_ids() {
        let mut config = valid();
        config.require_encryption = true;
        config.encryption_key_file = "relay.key".into();
        assert!(validate(&config).is_ok(), "app_id mode, encrypted with the relay's key");

        config.auth_modes = vec!["ticket".into(), "app_id".into()];
        assert!(validate(&config).is_err(), "tickets still need the lobby's heartbeats");
    }

    #[test]
    fn zero_is_rejected_rather_than_meaning_unlimited() {
        let cases: Vec<(&str, fn(&mut Config))> = vec![
            ("max_client_bytes_per_sec", |c| c.max_client_bytes_per_sec = 0),
            ("max_global_bytes_per_sec", |c| c.max_global_bytes_per_sec = 0),
            ("max_daily_bytes", |c| c.max_daily_bytes = 0),
            ("max_daily_control_bytes", |c| c.max_daily_control_bytes = 0),
            ("traffic_interval_ms", |c| c.traffic_interval_ms = 0),
            ("max_session_bytes", |c| c.max_session_bytes = 0),
            ("max_session_secs", |c| c.max_session_secs = 0),
        ];

        for (name, zero_it) in cases {
            let mut config = valid();
            zero_it(&mut config);
            assert!(validate(&config).is_err(), "{name} at 0 should be rejected");
        }
    }

    #[test]
    fn per_client_limit_above_the_global_one_is_rejected() {
        let mut config = valid();
        config.max_client_bytes_per_sec = config.max_global_bytes_per_sec + 1;

        assert!(validate(&config).is_err());
    }

    #[test]
    fn per_client_limit_equal_to_the_global_one_is_allowed() {
        let mut config = valid();
        config.max_client_bytes_per_sec = config.max_global_bytes_per_sec;

        assert!(validate(&config).is_ok());
    }

    fn modes(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn unknown_or_empty_auth_modes_are_rejected() {
        let mut config = valid();
        config.auth_modes = modes(&["tickets"]);
        assert!(validate(&config).is_err());

        config.auth_modes = vec![];
        assert!(validate(&config).is_err());
    }

    #[test]
    fn ticket_mode_needs_issuers_and_a_relay_id() {
        let (_, public) = nodetunnel_ticket::generate_keypair().unwrap();

        let mut config = valid();
        config.auth_modes = modes(&["ticket"]);
        config.relay_id = "relay-1".into();
        assert!(validate(&config).is_err(), "no issuers");

        config.ticket_issuers = vec![format!("lobby:{public}")];
        assert!(validate(&config).is_ok());

        config.relay_id = " ".into();
        assert!(validate(&config).is_err(), "blank relay_id");

        config.relay_id = "relay-1".into();
        config.ticket_issuers = vec!["lobby:k4.public.garbage".into()];
        assert!(validate(&config).is_err(), "bad key");
    }

    #[test]
    fn issuers_without_ticket_mode_are_rejected() {
        let mut config = valid();
        config.ticket_issuers = vec!["lobby:k4.public.AAAA".into()];
        assert!(validate(&config).is_err());
    }

    #[test]
    fn banned_ips_accept_addresses_and_ranges() {
        let mut config = valid();
        config.banned_ips = vec!["203.0.113.7".into(), " 198.51.100.0/24 ".into(), "2001:db8::/32".into()];
        let nets = config.banned_ip_nets().unwrap();
        assert!(nets[0].contains(&"203.0.113.7".parse::<std::net::IpAddr>().unwrap()));
        assert!(nets[1].contains(&"198.51.100.99".parse::<std::net::IpAddr>().unwrap()));

        config.banned_ips = vec!["not-an-ip".into()];
        assert!(validate(&config).is_err());
    }

    #[test]
    fn modes_combine() {
        let mut config = valid();
        config.auth_modes = modes(&["open", " app_id "]);
        let auth = config.auth_settings().unwrap();
        assert!(auth.modes.open && auth.modes.app_id && !auth.modes.ticket);
    }

    #[test]
    fn absurdly_long_traffic_windows_are_rejected() {
        let mut config = valid();
        config.traffic_interval_ms = 60_001;

        assert!(validate(&config).is_err());
    }
}
