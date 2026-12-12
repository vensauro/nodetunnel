//! `AUTH_MODES` and `TICKET_ISSUERS`: how this relay trusts clients.
//! See `docs/design/player-auth.md`, "Rule zero".

use nodetunnel_ticket::Verifier;

use crate::config::error::ConfigError;
use crate::config::loader::Config;

pub const MODE_OPEN: &str = "open";
pub const MODE_APP_ID: &str = "app_id";
pub const MODE_TICKET: &str = "ticket";

/// The auth modes this relay accepts. Several can be on at once.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AuthModes {
    /// Any well-formed app ID, no whitelist. For LAN and private relays.
    pub open: bool,
    /// App IDs on the whitelist (local or remote).
    pub app_id: bool,
    /// Tickets signed by a trusted issuer.
    pub ticket: bool,
}

impl AuthModes {
    /// Whether a plain `AUTHENTICATE { app_id }` can ever succeed.
    pub fn accepts_app_id(self) -> bool {
        self.open || self.app_id
    }
}

pub struct AuthSettings {
    pub modes: AuthModes,
    /// Set when `ticket` mode is on.
    pub verifier: Option<Verifier>,
}

impl Config {
    /// Parses and checks the auth settings. Called once by `validate`,
    /// so the relay can rely on it succeeding afterwards.
    pub fn auth_settings(&self) -> Result<AuthSettings, ConfigError> {
        let mut modes = AuthModes::default();
        for mode in self.auth_modes.iter().map(|m| m.trim()).filter(|m| !m.is_empty()) {
            match mode {
                MODE_OPEN => modes.open = true,
                MODE_APP_ID => modes.app_id = true,
                MODE_TICKET => modes.ticket = true,
                other => {
                    return Err(ConfigError::Invalid(format!(
                        "unknown auth mode `{other}`; use {MODE_OPEN}, {MODE_APP_ID} or {MODE_TICKET}"
                    )));
                }
            }
        }

        if modes == AuthModes::default() {
            return Err(ConfigError::Invalid(
                "auth_modes is empty; set at least one of open, app_id, ticket".into(),
            ));
        }

        let issuers: Vec<&str> = self.ticket_issuers.iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();

        if !modes.ticket {
            if !issuers.is_empty() {
                return Err(ConfigError::Invalid(
                    "ticket_issuers is set but auth_modes does not include ticket".into(),
                ));
            }
            return Ok(AuthSettings { modes, verifier: None });
        }

        // Tickets name the relay they are for. Without an ID, a ticket for
        // any relay that trusts the same issuer would work here.
        let relay_id = self.relay_id.trim();
        if relay_id.is_empty() {
            return Err(ConfigError::Invalid(
                "ticket mode needs relay_id: tickets are only accepted by the relay they name".into(),
            ));
        }
        if issuers.is_empty() {
            return Err(ConfigError::Invalid(
                "ticket mode needs ticket_issuers (name:k4.public.…)".into(),
            ));
        }

        let mut verifier = Verifier::new(relay_id);
        for spec in issuers {
            verifier.add_issuer(spec).map_err(|e| ConfigError::Invalid(format!("ticket_issuers: {e}")))?;
        }

        Ok(AuthSettings { modes, verifier: Some(verifier) })
    }
}
