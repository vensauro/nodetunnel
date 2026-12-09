use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use nodetunnel_ticket::{RoomGrant, TicketRequest, Trust};
use serde::Serialize;

use crate::error::{ApiError, ApiResult};
use crate::relays::{PublicRoom, Target};
use crate::state::AppState;
use crate::store::Session;

const MAX_LISTED_ROOMS: usize = 200;
const MAX_CODE_LEN: usize = 16;

#[derive(Serialize)]
pub struct RoomList {
    rooms: Vec<PublicRoom>,
}

pub async fn list(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<RoomList>> {
    let session = state.session(&headers).await?;
    Ok(Json(RoomList { rooms: state.relays.public_rooms(&session.app, MAX_LISTED_ROOMS, Instant::now()) }))
}

/// Where to connect and the ticket to connect with.
#[derive(Serialize)]
pub struct Admission {
    relay_id: String,
    relay_address: String,
    ticket: String,
    expires_in: u64,
}

/// A ticket to host a new room on the least loaded relay.
pub async fn create(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Admission>> {
    let session = state.session(&headers).await?;
    let target = state.relays.pick(Instant::now())
        .ok_or_else(|| ApiError::Unavailable("No relay is available right now".into()))?;
    admit(&state, &session, target, RoomGrant::Create)
}

/// A ticket to join room `code`, on the relay that hosts it.
pub async fn join(State(state): State<AppState>, headers: HeaderMap, Path(code): Path<String>) -> ApiResult<Json<Admission>> {
    let session = state.session(&headers).await?;
    let code = code.trim().to_ascii_uppercase();
    if code.is_empty() || code.len() > MAX_CODE_LEN || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(ApiError::BadRequest("Invalid room code".into()));
    }
    let target = state.relays.find_room(&session.app, &code, Instant::now())
        .ok_or_else(|| ApiError::NotFound("Room not found".into()))?;
    admit(&state, &session, target, RoomGrant::Join(code))
}

fn admit(state: &AppState, session: &Session, target: Target, room: RoomGrant) -> ApiResult<Json<Admission>> {
    if !state.tickets_per_player.hit(&session.player_id, Instant::now()) {
        return Err(ApiError::TooManyRequests);
    }
    let ttl = state.config.ticket_ttl_secs;
    let ticket = state.signer.sign(&TicketRequest {
        audience: target.relay_id.clone(),
        player: session.player_id.clone(),
        app: session.app.clone(),
        room,
        trust: Trust::parse(&session.trust).unwrap_or(Trust::Anonymous),
        ttl: Duration::from_secs(ttl),
    }).map_err(|e| ApiError::Internal(format!("signing a ticket: {e}")))?;

    Ok(Json(Admission { relay_id: target.relay_id, relay_address: target.address, ticket, expires_in: ttl }))
}
