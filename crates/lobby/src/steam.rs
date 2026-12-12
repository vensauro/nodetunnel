//! The `steam` identity provider. The game gets a ticket from the Steam
//! client (`GetAuthTicketForWebApi`), and the lobby asks Steam who it belongs
//! to and whether they own the game.
//!
//! Tickets are made for an *identity*, and Steam refuses them for any other.
//! Ours comes from the lobby's address, as the game sees it. Anyone can run a
//! lobby, and with a shared identity one lobby could use the tickets it
//! receives to log in to another as its players.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{error, warn};

pub const PROVIDER: &str = "steam";
/// Steam tickets have at most 2560 bytes, sent as hex.
const MAX_TICKET_HEX_LEN: usize = 2 * 2560;
const TIMEOUT: Duration = Duration::from_secs(5);

/// How one app logs in with Steam.
pub struct SteamApp {
    pub steam_app_id: u32,
    /// Publisher Web API key of the Steamworks account that owns the app.
    pub web_api_key: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SteamUser {
    pub steam_id: u64,
    /// Someone else when the game is borrowed through Family Sharing.
    pub owner_id: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SteamError {
    BadTicket,
    /// Banned from the game by its publisher, on Steam.
    PublisherBanned,
    NotOwned,
    /// Steam is down, or refuses our key.
    Unavailable,
}

/// The identity tickets for the lobby at `url` are made for. The plugin does
/// the same in `steam_identity()`. Hashed, so long host names are no problem.
pub fn identity_for(url: &str) -> String {
    let url = url.trim().to_ascii_lowercase();
    let host = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or_default();
    let hash = Sha256::digest(format!("nodetunnel-steam-v1\n{host}"));
    hash.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

pub struct Steam {
    http: reqwest::Client,
    api_url: String,
    identity: String,
}

#[derive(Deserialize)]
struct AuthReply {
    response: AuthResponse,
}

#[derive(Deserialize)]
struct AuthResponse {
    params: Option<AuthParams>,
    error: Option<AuthErrorInfo>,
}

#[derive(Deserialize)]
struct AuthParams {
    result: String,
    steamid: String,
    ownersteamid: String,
    #[serde(default)]
    publisherbanned: bool,
}

#[derive(Deserialize)]
struct AuthErrorInfo {
    errorcode: i64,
    #[serde(default)]
    errordesc: String,
}

#[derive(Deserialize)]
struct OwnershipReply {
    appownership: Ownership,
}

#[derive(Deserialize)]
struct Ownership {
    ownsapp: bool,
}

impl Steam {
    pub fn new(api_url: &str, public_url: &str) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            // A redirect would carry the publisher key along.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            api_url: api_url.trim_end_matches('/').to_string(),
            identity: identity_for(public_url),
        })
    }

    /// Who `ticket` belongs to, if they own the game.
    pub async fn verify(&self, app: &SteamApp, ticket: &str) -> Result<SteamUser, SteamError> {
        if ticket.is_empty() || ticket.len() > MAX_TICKET_HEX_LEN || !ticket.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(SteamError::BadTicket);
        }
        let app_id = app.steam_app_id.to_string();

        let auth: AuthReply = self.get(app, "ISteamUserAuth/AuthenticateUserTicket/v1", &[
            ("appid", &app_id),
            ("ticket", ticket),
            ("identity", &self.identity),
        ]).await?;
        let params = match auth.response {
            AuthResponse { params: Some(params), error: None } if params.result == "OK" => params,
            AuthResponse { error: Some(e), .. } => {
                warn!("Steam refused a ticket for app {app_id}: {} {}", e.errorcode, e.errordesc);
                return Err(SteamError::BadTicket);
            }
            _ => return Err(SteamError::BadTicket),
        };
        if params.publisherbanned {
            return Err(SteamError::PublisherBanned);
        }
        let parse = |id: &str| id.parse::<u64>().ok().filter(|id| *id > 0).ok_or_else(|| {
            error!("Steam returned an invalid Steam ID");
            SteamError::Unavailable
        });
        let user = SteamUser { steam_id: parse(&params.steamid)?, owner_id: parse(&params.ownersteamid)? };

        let owned: OwnershipReply = self.get(app, "ISteamUser/CheckAppOwnership/v4", &[
            ("appid", &app_id),
            ("steamid", &user.steam_id.to_string()),
        ]).await?;
        if !owned.appownership.ownsapp {
            return Err(SteamError::NotOwned);
        }
        Ok(user)
    }

    async fn get<T: DeserializeOwned>(&self, app: &SteamApp, method: &str, query: &[(&str, &str)]) -> Result<T, SteamError> {
        // Errors are logged without the URL, which contains the ticket.
        let unavailable = |e: reqwest::Error| {
            error!("Steam {method} failed: {}", e.without_url());
            SteamError::Unavailable
        };
        let res = self.http
            .get(format!("{}/{method}/", self.api_url))
            .header("x-webapi-key", &app.web_api_key)
            .query(query)
            .send()
            .await
            .map_err(unavailable)?;
        if !res.status().is_success() {
            error!("Steam {method} for app {} returned {}; 403 means a wrong key or app ID", app.steam_app_id, res.status());
            return Err(SteamError::Unavailable);
        }
        res.json().await.map_err(unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_depends_only_on_the_host() {
        let id = identity_for("https://lobby.example.com");
        // The plugin computes the same value; see steam_test.gd.
        assert_eq!(id, "89ac8928f1f8d795922e8d32");
        assert_eq!(identity_for("https://Lobby.Example.com/"), id);
        assert_eq!(identity_for("lobby.example.com/path"), id);
        assert_ne!(identity_for("https://evil.example.com"), id);
        assert_ne!(identity_for("https://lobby.example.com:8443"), id);
    }
}
