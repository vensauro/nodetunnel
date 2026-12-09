use std::time::Instant;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use tracing::debug;

use crate::error::{ApiError, ApiResult};
use crate::relays::Heartbeat;
use crate::state::AppState;

const MAX_RELAY_ID_LEN: usize = 64;

/// Compares without leaking where the first difference is.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub async fn heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(hb): Json<Heartbeat>,
) -> ApiResult<StatusCode> {
    let expected = &state.config.relay_token;
    let given = headers.get("x-relay-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    if expected.is_empty() || !same_secret(given, expected) {
        return Err(ApiError::Unauthorized("Bad relay token".into()));
    }
    if hb.relay_id.is_empty() || hb.relay_id.len() > MAX_RELAY_ID_LEN {
        return Err(ApiError::BadRequest("Invalid relay_id".into()));
    }
    debug!("heartbeat from {}: {} players, {} rooms", hb.relay_id, hb.players, hb.room_list.len());
    state.relays.heartbeat(hb, Instant::now());
    Ok(StatusCode::NO_CONTENT)
}
