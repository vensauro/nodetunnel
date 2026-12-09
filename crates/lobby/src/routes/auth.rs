use std::time::Instant;

use axum::extract::State;
use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::Json;
use nodetunnel_ticket::Trust;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::device::{self, CHALLENGE_TTL_SECS};
use crate::error::{ApiError, ApiResult};
use crate::state::{hash_token, new_session_token, unix_now, AppState};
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

    let token = new_session_token();
    let ttl = state.config.session_ttl_secs;
    let session = Session {
        player_id,
        app: req.app,
        trust: Trust::Anonymous.as_str().into(),
    };
    let expires_at = unix.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX));
    state.store.create_session(&hash_token(&token), &session, unix, expires_at).await?;

    state.count_action(&session, "logins", device::PROVIDER).await;

    Ok(Json(LoginResponse {
        session: token,
        player_id: session.player_id,
        trust: Trust::Anonymous.as_str(),
        expires_in: ttl,
    }))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<StatusCode> {
    if let Some(token) = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")) {
        state.store.delete_session(&hash_token(token.trim())).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
