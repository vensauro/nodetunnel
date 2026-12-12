use std::time::Instant;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use nodetunnel_ticket::RelayPublicKey;
use serde::Serialize;
use tracing::debug;

use crate::error::{ApiError, ApiResult};
use crate::relays::Heartbeat;
use crate::state::{unix_now, AppState};

const MAX_RELAY_ID_LEN: usize = 64;

/// Compares without leaking where the first difference is.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Player bans the relay should apply: it kicks matching players and
/// refuses their tickets for a while.
#[derive(Serialize)]
pub struct HeartbeatReply {
    revoked: Vec<Revocation>,
}

#[derive(Serialize)]
pub struct Revocation {
    player: String,
    /// `null` = every app.
    app: Option<String>,
    /// Shown to the player after "Banned: ". Moderator reasons stay private.
    reason: String,
}

pub async fn heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut hb): Json<Heartbeat>,
) -> ApiResult<Json<HeartbeatReply>> {
    let expected = &state.config.relay_token;
    let given = headers.get("x-relay-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    if expected.is_empty() || !same_secret(given, expected) {
        return Err(ApiError::Unauthorized("Bad relay token".into()));
    }
    if hb.relay_id.is_empty() || hb.relay_id.len() > MAX_RELAY_ID_LEN {
        return Err(ApiError::BadRequest("Invalid relay_id".into()));
    }
    // Refused rather than ignored: players would silently lose encryption.
    let public_key = hb.public_key.as_deref().map(RelayPublicKey::parse).transpose()
        .map_err(|_| ApiError::BadRequest("Invalid public_key".into()))?;
    debug!("heartbeat from {}: {} players, {} rooms", hb.relay_id, hb.players, hb.room_list.len());
    let usage = hb.usage.take();
    let apps: Vec<String> = hb.app_players.keys().cloned().collect();
    state.relays.heartbeat(hb, public_key, Instant::now());

    let now = unix_now();
    if state.config.analytics {
        let players: Vec<(String, usize)> = apps.into_iter()
            .map(|app| {
                let n = state.relays.players_of(&app, Instant::now());
                (app, n)
            })
            .collect();
        state.store.record_peaks(&players, now).await?;
        // An error makes the relay resend the batch.
        if let Some(usage) = usage {
            state.store.record_usage(&usage, now).await?;
        }
    }

    let window = i64::try_from(state.config.revocation_window_secs).unwrap_or(i64::MAX);
    let revoked = state.store.recent_player_bans(now.saturating_sub(window), now).await?
        .into_iter()
        .map(|ban| Revocation {
            reason: crate::bans::player_message(&ban).trim_start_matches("You are banned").trim().to_string(),
            player: ban.target,
            app: ban.app,
        })
        .collect();
    Ok(Json(HeartbeatReply { revoked }))
}
