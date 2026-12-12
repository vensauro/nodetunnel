use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use nodetunnel_ticket::{Limits, RoomGrant, TicketRequest, Trust};
use serde::Serialize;

use crate::error::{ApiError, ApiResult};
use crate::policy::Rules;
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
    /// For `connect_with_ticket`, which encrypts the connection with it. Empty
    /// if the relay doesn't support that.
    session_key: String,
    expires_in: u64,
}

/// The session's rules, after checking the player is not banned. The session
/// may predate a ban, so this runs on every ticket.
async fn rules(state: &AppState, session: &Session) -> ApiResult<(Trust, Rules)> {
    state.check_player(&session.player_id, &session.app).await?;
    let trust = Trust::parse(&session.trust).unwrap_or(Trust::Anonymous);
    Ok((trust, state.policy_for(&session.app).await?.rules_for(trust)))
}

/// A ticket to host a new room on the least loaded relay.
pub async fn create(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Admission>> {
    let session = state.session(&headers).await?;
    let (trust, rules) = rules(&state, &session).await?;
    if !rules.may_host() {
        return Err(ApiError::Forbidden("You can't host rooms in this game".into()));
    }
    let target = state.relays.pick(Instant::now())
        .ok_or_else(|| ApiError::Unavailable("No relay is available right now".into()))?;
    if let Some(limit) = rules.rooms_per_hour {
        let key = format!("{}|{}", session.app, session.player_id);
        if !state.rooms_per_player.hit_with_limit(&key, limit, Instant::now()) {
            state.count_limit_hit(&session, "rooms_per_hour").await;
            return Err(ApiError::TooManyRequests);
        }
    }
    admit(&state, &session, trust, target, RoomGrant::Create, rules.host_limits()).await
}

/// A ticket to join room `code`, on the relay that hosts it.
pub async fn join(State(state): State<AppState>, headers: HeaderMap, Path(code): Path<String>) -> ApiResult<Json<Admission>> {
    let session = state.session(&headers).await?;
    let code = code.trim().to_ascii_uppercase();
    if code.is_empty() || code.len() > MAX_CODE_LEN || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(ApiError::BadRequest("Invalid room code".into()));
    }
    let (trust, rules) = rules(&state, &session).await?;
    if !rules.may_join() {
        return Err(ApiError::Forbidden("You can't join rooms in this game".into()));
    }
    let target = state.relays.find_room(&session.app, &code, Instant::now())
        .ok_or_else(|| ApiError::NotFound("Room not found".into()))?;
    admit(&state, &session, trust, target, RoomGrant::Join(code), rules.join_limits()).await
}

async fn admit(state: &AppState, session: &Session, trust: Trust, target: Target, room: RoomGrant, limits: Limits) -> ApiResult<Json<Admission>> {
    if !state.tickets_per_player.hit(&session.player_id, Instant::now()) {
        state.count_limit_hit(session, "tickets_per_minute").await;
        return Err(ApiError::TooManyRequests);
    }
    let kind = if matches!(room, RoomGrant::Join(_)) { "join" } else { "host" };
    let ttl = state.config.ticket_ttl_secs;
    let request = TicketRequest {
        audience: target.relay_id.clone(),
        player: session.player_id.clone(),
        app: session.app.clone(),
        room,
        trust,
        limits,
        ttl: Duration::from_secs(ttl),
    };
    let (ticket, session_key) = match &target.public_key {
        Some(relay) => state.signer.sign_encrypted(&request, relay)
            .map(|(ticket, key)| (ticket, URL_SAFE_NO_PAD.encode(key))),
        None => state.signer.sign(&request).map(|ticket| (ticket, String::new())),
    }.map_err(|e| ApiError::Internal(format!("signing a ticket: {e}")))?;

    state.count_action(session, "tickets", kind).await;
    Ok(Json(Admission { relay_id: target.relay_id, relay_address: target.address, ticket, session_key, expires_in: ttl }))
}
