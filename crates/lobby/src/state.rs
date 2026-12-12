use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ConnectInfo;
use axum::http::{Extensions, HeaderMap};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use nodetunnel_ticket::SigningKey;
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::apps::AppCheck;
use crate::bans::{find_ip_ban, player_message};
use crate::policy::AppPolicy;
use crate::config::Config;
use crate::device::Challenges;
use crate::error::{ApiError, ApiResult};
use crate::limiter::RateLimiter;
use crate::relays::Relays;
use crate::secrets::Secrets;
use crate::steam::Steam;
use crate::store::{Session, Store};

pub struct State {
    pub config: Config,
    pub store: Store,
    pub signer: SigningKey,
    pub apps: AppCheck,
    pub relays: Relays,
    pub challenges: Challenges,
    pub new_devices_per_ip: RateLimiter,
    pub logins_per_ip: RateLimiter,
    pub tickets_per_player: RateLimiter,
    /// Host tickets per player per hour; the limit comes from the app policy.
    pub rooms_per_player: RateLimiter,
    pub default_policy: AppPolicy,
    /// `None` when Steam login isn't set up on this lobby.
    pub steam: Option<SteamLogin>,
}

pub struct SteamLogin {
    pub api: Steam,
    pub secrets: Secrets,
}

pub type AppState = Arc<State>;

impl State {
    pub fn new(config: Config, store: Store) -> Result<Self, String> {
        let signer = SigningKey::new(&config.issuer_name, &config.issuer_secret_key).map_err(|e| e.to_string())?;
        let default_policy = config.parsed_default_policy()?;
        let relays = Relays::new(&config.relays, Duration::from_secs(config.relay_timeout_secs))?;
        let challenge_secret = if config.challenge_secret.is_empty() {
            rand::random::<[u8; 32]>().to_vec()
        } else {
            config.challenge_secret.as_bytes().to_vec()
        };
        let steam = if config.secrets_key.is_empty() {
            None
        } else {
            Some(SteamLogin {
                api: Steam::new(&config.steam_api_url, &config.public_url)?,
                secrets: Secrets::new(&config.secrets_key)?,
            })
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|e| e.to_string())?;

        Ok(Self {
            apps: AppCheck::new(&config, http),
            signer,
            relays,
            challenges: Challenges::new(challenge_secret),
            new_devices_per_ip: RateLimiter::new(config.new_devices_per_ip_per_hour, Duration::from_secs(3600)),
            logins_per_ip: RateLimiter::new(config.logins_per_ip_per_minute, Duration::from_secs(60)),
            tickets_per_player: RateLimiter::new(config.tickets_per_player_per_minute, Duration::from_secs(60)),
            rooms_per_player: RateLimiter::new(u32::MAX, Duration::from_secs(3600)),
            default_policy,
            steam,
            store,
            config,
        })
    }

    /// Counts a player action for the statistics. Never fails the request.
    pub async fn count_action(&self, session: &Session, metric: &str, label: &str) {
        if self.config.analytics
            && let Err(e) = self.store.count_player_action(&session.app, &session.player_id, metric, label, unix_now()).await
        {
            warn!("counting {metric} failed: {e}");
        }
    }

    pub async fn count_limit_hit(&self, session: &Session, kind: &str) {
        if self.config.analytics
            && let Err(e) = self.store.count_limit_hit(&session.app, &session.player_id, kind, unix_now()).await
        {
            warn!("counting a limit hit failed: {e}");
        }
    }

    /// The caller's IP: the socket peer, or `X-Forwarded-For` behind a trusted proxy.
    pub fn client_ip(&self, headers: &HeaderMap, ext: &Extensions) -> IpAddr {
        if self.config.trust_proxy {
            let forwarded = headers.get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .and_then(|v| v.trim().parse().ok());
            if let Some(ip) = forwarded {
                return ip;
            }
        }
        ext.get::<ConnectInfo<SocketAddr>>()
            .map_or(IpAddr::from([0, 0, 0, 0]), |ConnectInfo(addr)| addr.ip())
    }

    /// The app's policy, or the lobby default.
    pub async fn policy_for(&self, app: &str) -> ApiResult<AppPolicy> {
        match self.store.policy(app).await? {
            Some(json) => serde_json::from_str(&json)
                .map_err(|e| ApiError::Internal(format!("stored policy for {app} is invalid: {e}"))),
            None => Ok(self.default_policy.clone()),
        }
    }

    /// Refuses banned IPs (app or global).
    pub async fn check_ip(&self, app: &str, ip: IpAddr) -> ApiResult<()> {
        let bans = self.store.ip_bans(app, unix_now()).await?;
        match find_ip_ban(&bans, ip) {
            Some(ban) => Err(ApiError::Forbidden(player_message(ban))),
            None => Ok(()),
        }
    }

    /// Refuses banned players (app or global).
    pub async fn check_player(&self, player: &str, app: &str) -> ApiResult<()> {
        match self.store.player_ban(player, app, unix_now()).await? {
            Some(ban) => Err(ApiError::Forbidden(player_message(&ban))),
            None => Ok(()),
        }
    }

    /// The session behind `Authorization: Bearer <token>`.
    pub async fn session(&self, headers: &HeaderMap) -> ApiResult<Session> {
        let token = headers.get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(|| ApiError::Unauthorized("Log in first".into()))?;
        self.store.session(&hash_token(token.trim()), unix_now()).await?
            .ok_or_else(|| ApiError::Unauthorized("Session expired, log in again".into()))
    }
}

pub fn new_session_token() -> String {
    B64.encode(rand::random::<[u8; 32]>())
}

/// Sessions are stored by hash, so a leaked database doesn't leak logins.
pub fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
