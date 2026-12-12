//! Admin API for policies, bans and statistics, for operators and the control plane.
//! Authenticated with `X-Admin-Token`; disabled when `ADMIN_TOKEN` is empty.

use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{info, warn};

use crate::apps::is_valid_app_id;
use crate::bans::{Ban, NewBan};
use crate::error::{ApiError, ApiResult};
use crate::policy::AppPolicy;
use crate::state::{unix_now, AppState};
use crate::stats::{DayStats, LimitedPlayer, STATS_RETENTION_DAYS};
use crate::store::AuditEntry;

const MAX_LIST: i64 = 500;

fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn authorize(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    let expected = &state.config.admin_token;
    if expected.is_empty() {
        return Err(ApiError::NotFound("Admin API is disabled".into()));
    }
    let given = headers.get("x-admin-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !same_secret(given, expected) {
        return Err(ApiError::Unauthorized("Bad admin token".into()));
    }
    Ok(())
}

fn check_app(app: &str) -> ApiResult<()> {
    if is_valid_app_id(app) { Ok(()) } else { Err(ApiError::BadRequest("Invalid app ID".into())) }
}

#[derive(Deserialize)]
pub struct Actor {
    /// Who made the change, for the audit log.
    actor: String,
}

pub async fn get_policy(State(state): State<AppState>, headers: HeaderMap, Path(app): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    authorize(&state, &headers)?;
    check_app(&app)?;
    let stored = state.store.policy(&app).await?;
    let policy = state.policy_for(&app).await?;
    Ok(Json(json!({ "app": app, "custom": stored.is_some(), "policy": policy })))
}

#[derive(Deserialize)]
pub struct PutPolicy {
    actor: String,
    policy: serde_json::Value,
}

pub async fn put_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(app): Path<String>,
    Json(req): Json<PutPolicy>,
) -> ApiResult<Json<AppPolicy>> {
    authorize(&state, &headers)?;
    check_app(&app)?;
    if req.actor.trim().is_empty() {
        return Err(ApiError::BadRequest("actor is required".into()));
    }
    let policy: AppPolicy = serde_json::from_value(req.policy)
        .map_err(|e| ApiError::BadRequest(format!("Invalid policy: {e}")))?;
    policy.validate().map_err(|e| ApiError::BadRequest(format!("Invalid policy: {e}")))?;

    let json = serde_json::to_string(&policy).map_err(|e| ApiError::Internal(e.to_string()))?;
    let now = unix_now();
    state.store.set_policy(&app, &json, &req.actor, now).await?;
    state.store.audit(&req.actor, "policy.set", Some(&app), &serde_json::to_value(&policy).unwrap_or_default(), now).await?;
    info!("{} set the policy of {app}", req.actor);
    Ok(Json(policy))
}

pub async fn delete_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(app): Path<String>,
    Query(actor): Query<Actor>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers)?;
    check_app(&app)?;
    if state.store.delete_policy(&app).await? {
        state.store.audit(&actor.actor, "policy.reset", Some(&app), &json!({}), unix_now()).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Binds an encrypted key to its app.
pub fn steam_key_context(app: &str) -> String {
    format!("steam_web_api_key:{app}")
}

/// The key itself is never returned.
pub async fn get_steam(State(state): State<AppState>, headers: HeaderMap, Path(app): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    authorize(&state, &headers)?;
    check_app(&app)?;
    let row = state.store.steam_app(&app).await?.ok_or_else(|| ApiError::NotFound("Steam login is not set up for this app".into()))?;
    Ok(Json(json!({ "app": app, "steam_app_id": row.steam_app_id, "updated_at": row.updated_at, "updated_by": row.updated_by })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutSteam {
    actor: String,
    steam_app_id: u32,
    /// Publisher Web API key.
    web_api_key: String,
}

pub async fn put_steam(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(app): Path<String>,
    Json(req): Json<PutSteam>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers)?;
    check_app(&app)?;
    let Some(steam) = &state.steam else {
        return Err(ApiError::BadRequest("Set PUBLIC_URL and SECRETS_KEY on the lobby first".into()));
    };
    if req.actor.trim().is_empty() {
        return Err(ApiError::BadRequest("actor is required".into()));
    }
    let key = req.web_api_key.trim();
    if req.steam_app_id == 0 || key.is_empty() || key.len() > 128 || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(ApiError::BadRequest("Invalid steam_app_id or web_api_key".into()));
    }
    let encrypted = steam.secrets.encrypt(key, &steam_key_context(&app)).map_err(ApiError::Internal)?;
    let now = unix_now();
    state.store.set_steam_app(&app, req.steam_app_id, &encrypted, &req.actor, now).await?;
    state.store.audit(&req.actor, "steam.set", Some(&app), &json!({ "steam_app_id": req.steam_app_id }), now).await?;
    info!("{} set up Steam login for {app}", req.actor);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_steam(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(app): Path<String>,
    Query(actor): Query<Actor>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers)?;
    check_app(&app)?;
    if state.store.delete_steam_app(&app).await? {
        state.store.audit(&actor.actor, "steam.delete", Some(&app), &json!({}), unix_now()).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct BanFilter {
    app: Option<String>,
    target: Option<String>,
    /// Include lifted and expired bans.
    #[serde(default)]
    all: bool,
    limit: Option<i64>,
}

pub async fn list_bans(State(state): State<AppState>, headers: HeaderMap, Query(f): Query<BanFilter>) -> ApiResult<Json<Vec<Ban>>> {
    authorize(&state, &headers)?;
    let limit = f.limit.unwrap_or(100).clamp(1, MAX_LIST);
    Ok(Json(state.store.list_bans(f.app.as_deref(), f.target.as_deref(), !f.all, limit, unix_now()).await?))
}

pub async fn create_ban(State(state): State<AppState>, headers: HeaderMap, Json(ban): Json<NewBan>) -> ApiResult<(StatusCode, Json<Ban>)> {
    authorize(&state, &headers)?;
    ban.validate().map_err(ApiError::BadRequest)?;
    let now = unix_now();
    let id = state.store.create_ban(&ban, now).await?;

    // Logins end now; relays kick connected players on their next heartbeat.
    let ended = if ban.target_kind == "player" {
        state.store.delete_sessions_of(ban.target.trim(), ban.app.as_deref()).await?
    } else {
        0
    };

    let created = state.store.ban(id).await?.ok_or_else(|| ApiError::Internal("ban vanished".into()))?;
    state.store.audit(&ban.author, "ban.create", ban.app.as_deref(), &json!({ "ban": created, "sessions_ended": ended }), now).await?;
    if state.config.analytics
        && let Err(e) = state.store.count_ban(ban.app.as_deref(), now).await
    {
        warn!("counting a ban failed: {e}");
    }
    info!("{} banned {} {} ({}, ban #{id})", ban.author, ban.target_kind, created.target, ban.scope);
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn lift_ban(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(actor): Query<Actor>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers)?;
    let ban = state.store.ban(id).await?.ok_or_else(|| ApiError::NotFound("No such ban".into()))?;
    let now = unix_now();
    if !state.store.lift_ban(id, &actor.actor, now).await? {
        return Err(ApiError::NotFound("Ban is not active".into()));
    }
    state.store.audit(&actor.actor, "ban.lift", ban.app.as_deref(), &json!({ "ban_id": id }), now).await?;
    info!("{} lifted ban #{id}", actor.actor);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct AuditFilter {
    app: Option<String>,
    limit: Option<i64>,
}

pub async fn audit(State(state): State<AppState>, headers: HeaderMap, Query(f): Query<AuditFilter>) -> ApiResult<Json<Vec<AuditEntry>>> {
    authorize(&state, &headers)?;
    let limit = f.limit.unwrap_or(100).clamp(1, MAX_LIST);
    Ok(Json(state.store.list_audit(f.app.as_deref(), limit).await?))
}

#[derive(Deserialize)]
pub struct StatsRange {
    days: Option<i64>,
}

#[derive(Serialize)]
pub struct AppStats {
    /// `false` when `ANALYTICS` is off; the numbers are then old or zero.
    enabled: bool,
    players_now: usize,
    /// Oldest first, ending today (UTC).
    days: Vec<DayStats>,
    /// Players who hit limits most. Covers at most the last 30 days.
    limited_players: Vec<LimitedPlayer>,
}

pub async fn stats(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(app): Path<String>,
    Query(range): Query<StatsRange>,
) -> ApiResult<Json<AppStats>> {
    authorize(&state, &headers)?;
    check_app(&app)?;
    let days = range.days.unwrap_or(30).clamp(1, STATS_RETENTION_DAYS);
    let now = unix_now();
    Ok(Json(AppStats {
        enabled: state.config.analytics,
        players_now: state.relays.players_of(&app, Instant::now()),
        days: state.store.daily_stats(&app, days, now).await?,
        limited_players: state.store.limited_players(&app, days, now).await?,
    }))
}
