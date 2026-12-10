use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("environment config could not be parsed: {0}")]
    Env(#[from] envy::Error),
    #[error("invalid config: {0}")]
    Invalid(String),
}

/// Lobby settings, read from the environment (and `.env`).
#[derive(Deserialize, Debug, Clone)]
pub struct Config {
    /// HTTP address to listen on.
    #[serde(default = "defaults::bind_address")]
    pub bind_address: String,

    /// `sqlite://path/to/lobby.db`. Created if missing.
    #[serde(default = "defaults::database_url")]
    pub database_url: String,

    /// Name relays know this lobby by: the `name` in their `TICKET_ISSUERS`.
    #[serde(default = "defaults::issuer_name")]
    pub issuer_name: String,

    /// `k4.secret.…` from `nodetunnel-ticket keygen`. Required.
    #[serde(default)]
    pub issuer_secret_key: String,

    /// App IDs this lobby serves. `*` serves any well-formed app ID.
    #[serde(default)]
    pub apps: Vec<String>,

    /// Optional control plane app check: `GET {endpoint}/{app_id}` with
    /// `X-Relay-Token`, 200 = allowed, 404 = denied. Falls back to `APPS`.
    #[serde(default)]
    pub apps_endpoint: String,
    #[serde(default)]
    pub apps_token: String,

    /// Shared secret relays send as `X-Relay-Token` with their heartbeats.
    #[serde(default)]
    pub relay_token: String,

    /// Relays known without a heartbeat, `relay_id=host:port`. Useful when
    /// relays can't reach the lobby; they are always treated as up.
    #[serde(default)]
    pub relays: Vec<String>,

    /// A relay that hasn't sent a heartbeat for this long is considered down.
    #[serde(default = "defaults::relay_timeout_secs")]
    pub relay_timeout_secs: u64,

    #[serde(default = "defaults::ticket_ttl_secs")]
    pub ticket_ttl_secs: u64,

    #[serde(default = "defaults::session_ttl_secs")]
    pub session_ttl_secs: u64,

    /// Key for login challenges. Set it when running several lobby
    /// instances; otherwise a random one is made at startup.
    #[serde(default)]
    pub challenge_secret: String,

    /// Token for the `/v1/admin` API (`X-Admin-Token`). Empty disables it.
    #[serde(default)]
    pub admin_token: String,

    /// Policy for apps without their own, as JSON (see policy.rs).
    /// Empty allows everything.
    #[serde(default)]
    pub default_policy: String,

    /// Player bans younger than this are sent to relays with every heartbeat
    /// reply, so they kick connected players. Keep it above the relays'
    /// `MAX_SESSION_SECS`.
    #[serde(default = "defaults::revocation_window_secs")]
    pub revocation_window_secs: u64,

    /// Keep usage statistics per app and day (see stats.rs).
    #[serde(default)]
    pub analytics: bool,

    /// The address games use for this lobby, e.g. `https://lobby.example.com`.
    /// Steam login needs it: tickets are only valid for this host (steam.rs).
    #[serde(default)]
    pub public_url: String,

    /// Encrypts the Steam keys in the database. Steam login needs it. Changing
    /// it means entering the keys again.
    #[serde(default)]
    pub secrets_key: String,

    /// Where the Steam Web API is. Only tests change it.
    #[serde(default = "defaults::steam_api_url")]
    pub steam_api_url: String,

    /// Read the client IP from `X-Forwarded-For`. Only behind a proxy you run.
    #[serde(default)]
    pub trust_proxy: bool,

    /// New device identities allowed per IP per hour.
    #[serde(default = "defaults::new_devices_per_ip_per_hour")]
    pub new_devices_per_ip_per_hour: u32,

    /// Login attempts allowed per IP per minute.
    #[serde(default = "defaults::logins_per_ip_per_minute")]
    pub logins_per_ip_per_minute: u32,

    /// Tickets a player may request per minute.
    #[serde(default = "defaults::tickets_per_player_per_minute")]
    pub tickets_per_player_per_minute: u32,
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        let config: Config = envy::from_env()?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |msg: &str| Err(ConfigError::Invalid(msg.to_string()));
        if self.issuer_secret_key.trim().is_empty() {
            return invalid("ISSUER_SECRET_KEY is required (make one with `nodetunnel-ticket keygen`)");
        }
        if self.apps.iter().all(|a| a.trim().is_empty()) && self.apps_endpoint.is_empty() {
            return invalid("set APPS (or APPS=* for any app) or APPS_ENDPOINT");
        }
        if self.ticket_ttl_secs == 0 || self.ticket_ttl_secs > 600 {
            return invalid("TICKET_TTL_SECS must be 1..=600; tickets are meant to be short-lived");
        }
        if self.public_url.is_empty() != self.secrets_key.is_empty() {
            return invalid("Steam login needs both PUBLIC_URL and SECRETS_KEY");
        }
        if !self.secrets_key.is_empty() {
            crate::secrets::Secrets::new(&self.secrets_key).map_err(ConfigError::Invalid)?;
        }
        self.parsed_default_policy().map_err(ConfigError::Invalid)?;
        if self.session_ttl_secs == 0 {
            return invalid("SESSION_TTL_SECS must be positive");
        }
        for (name, v) in [
            ("NEW_DEVICES_PER_IP_PER_HOUR", self.new_devices_per_ip_per_hour),
            ("LOGINS_PER_IP_PER_MINUTE", self.logins_per_ip_per_minute),
            ("TICKETS_PER_PLAYER_PER_MINUTE", self.tickets_per_player_per_minute),
        ] {
            if v == 0 {
                return Err(ConfigError::Invalid(format!("{name} is 0; it must be positive")));
            }
        }
        Ok(())
    }
}

impl Config {
    pub fn parsed_default_policy(&self) -> Result<crate::policy::AppPolicy, String> {
        if self.default_policy.trim().is_empty() {
            return Ok(crate::policy::AppPolicy::default());
        }
        let policy: crate::policy::AppPolicy = serde_json::from_str(&self.default_policy)
            .map_err(|e| format!("DEFAULT_POLICY: {e}"))?;
        policy.validate().map_err(|e| format!("DEFAULT_POLICY: {e}"))?;
        Ok(policy)
    }
}

pub mod defaults {
    pub fn steam_api_url() -> String { "https://partner.steam-api.com".into() }
    pub fn revocation_window_secs() -> u64 { 6 * 60 * 60 }
    pub fn bind_address() -> String { "0.0.0.0:8090".into() }
    pub fn database_url() -> String { "sqlite://lobby.db".into() }
    pub fn issuer_name() -> String { "lobby".into() }
    pub fn relay_timeout_secs() -> u64 { 90 }
    pub fn ticket_ttl_secs() -> u64 { 60 }
    pub fn session_ttl_secs() -> u64 { 24 * 60 * 60 }
    pub fn new_devices_per_ip_per_hour() -> u32 { 20 }
    pub fn logins_per_ip_per_minute() -> u32 { 30 }
    pub fn tickets_per_player_per_minute() -> u32 { 30 }
}
