use std::time::Instant;

use axum::extract::State;
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::Json;
use nodetunnel_ticket::Trust;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::device::{self, CHALLENGE_TTL_SECS};
use crate::error::{ApiError, ApiResult};
use crate::routes::admin::steam_key_context;
use crate::state::{hash_token, new_session_token, unix_now, AppState};
use crate::steam::{self, SteamApp, SteamError};
use crate::store::Session;

#[derive(Deserialize)]
pub struct ChallengeRequest {
    app: String,
}

#[derive(Serialize)]
pub struct ChallengeResponse {
    challenge: String,
    expires_in: i64,
}

pub async fn device_challenge(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Extensions,
    Json(req): Json<ChallengeRequest>,
) -> ApiResult<Json<ChallengeResponse>> {
    if !state.apps.allows(&req.app).await {
        return Err(ApiError::Forbidden("Unknown app".into()));
    }
    if !state.policy_for(&req.app).await?.accepts_provider(device::PROVIDER) {
        return Err(ApiError::Forbidden("This game does not allow anonymous login".into()));
    }
    state.check_ip(&req.app, state.client_ip(&headers, &ext)).await?;
    Ok(Json(ChallengeResponse {
        challenge: state.challenges.issue(&req.app, unix_now()),
        expires_in: CHALLENGE_TTL_SECS,
    }))
}

#[derive(Deserialize)]
pub struct DeviceLogin {
    app: String,
    challenge: String,
    /// Ed25519 public key, base64url.
    public_key: String,
    /// Signature of `device::login_message(app, challenge)`, base64url.
    signature: String,
}

#[derive(Serialize)]
pub struct LoginResponse {
    session: String,
    player_id: String,
    trust: &'static str,
    expires_in: u64,
}

pub async fn device_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Extensions,
    Json(req): Json<DeviceLogin>,
) -> ApiResult<Json<LoginResponse>> {
    let client_ip = state.client_ip(&headers, &ext);
    let ip = client_ip.to_string();
    let now = Instant::now();
    if !state.logins_per_ip.hit(&ip, now) {
        return Err(ApiError::TooManyRequests);
    }
    if !state.apps.allows(&req.app).await {
        return Err(ApiError::Forbidden("Unknown app".into()));
    }
    if !state.policy_for(&req.app).await?.accepts_provider(device::PROVIDER) {
        return Err(ApiError::Forbidden("This game does not allow anonymous login".into()));
    }
    state.check_ip(&req.app, client_ip).await?;

    let unix = unix_now();
    let (device_id, public_key) = state.challenges
        .verify_login(&req.app, &req.challenge, &req.public_key, &req.signature, unix)
        .map_err(|e| ApiError::Unauthorized(e.message().into()))?;

    let player_id = format!("{}:{device_id}", device::PROVIDER);
    state.check_player(&player_id, &req.app).await?;

    // Making identities is free for the client, so new ones are limited per IP.
    if !state.store.device_exists(&device_id).await? {
        if !state.new_devices_per_ip.hit(&ip, now) {
            return Err(ApiError::TooManyRequests);
        }
        info!("new device {device_id} for app {}", req.app);
    }
    state.store.touch_device(&device_id, &public_key, unix).await?;

    start_session(&state, req.app, device::PROVIDER, player_id, Trust::Anonymous).await
}

#[derive(Deserialize)]
pub struct SteamLoginRequest {
    app: String,
    /// From `GetAuthTicketForWebApi`, as hex. See steam.rs for its identity.
    ticket: String,
}

pub async fn steam_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: Extensions,
    Json(req): Json<SteamLoginRequest>,
) -> ApiResult<Json<LoginResponse>> {
    let client_ip = state.client_ip(&headers, &ext);
    // First, since every attempt can cost two calls to Steam.
    if !state.logins_per_ip.hit(&client_ip.to_string(), Instant::now()) {
        return Err(ApiError::TooManyRequests);
    }
    if !state.apps.allows(&req.app).await {
        return Err(ApiError::Forbidden("Unknown app".into()));
    }
    let not_offered = || ApiError::Forbidden("This game does not offer Steam login".into());
    if !state.policy_for(&req.app).await?.accepts_provider(steam::PROVIDER) {
        return Err(not_offered());
    }
    let login = state.steam.as_ref().ok_or_else(not_offered)?;
    let row = state.store.steam_app(&req.app).await?.ok_or_else(not_offered)?;
    state.check_ip(&req.app, client_ip).await?;

    let web_api_key = login.secrets.decrypt(&row.encrypted_key, &steam_key_context(&req.app))
        .map_err(|e| ApiError::Internal(format!("Steam key of {}: {e}", req.app)))?;
    let app = SteamApp { steam_app_id: row.steam_app_id, web_api_key };
    let user = login.api.verify(&app, &req.ticket).await.map_err(|e| match e {
        SteamError::BadTicket => ApiError::Unauthorized("Steam did not accept the login, try again".into()),
        SteamError::PublisherBanned => ApiError::Forbidden("You are banned from this game on Steam".into()),
        SteamError::NotOwned => ApiError::Forbidden("This Steam account does not own the game".into()),
        SteamError::Unavailable => ApiError::Unavailable("Steam login is not available right now".into()),
    })?;

    let player_id = format!("{}:{}", steam::PROVIDER, user.steam_id);
    state.check_player(&player_id, &req.app).await?;
    if user.owner_id != user.steam_id {
        // Otherwise a banned player returns by lending the game to a new account.
        state.check_player(&format!("{}:{}", steam::PROVIDER, user.owner_id), &req.app).await?;
    }
    start_session(&state, req.app, steam::PROVIDER, player_id, Trust::PlatformOwner).await
}

/// Opens a session for a player whose identity was just verified.
async fn start_session(state: &AppState, app: String, provider: &str, player_id: String, trust: Trust) -> ApiResult<Json<LoginResponse>> {
    let unix = unix_now();
    let token = new_session_token();
    let ttl = state.config.session_ttl_secs;
    let session = Session { player_id, app, trust: trust.as_str().into() };
    let expires_at = unix.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX));
    state.store.create_session(&hash_token(&token), &session, unix, expires_at).await?;
    state.count_action(&session, "logins", provider).await;

    Ok(Json(LoginResponse {
        session: token,
        player_id: session.player_id,
        trust: trust.as_str(),
        expires_in: ttl,
    }))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<StatusCode> {
    if let Some(token) = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")) {
        state.store.delete_session(&hash_token(token.trim())).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
