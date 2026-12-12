//! The HTTP API end to end, against an in-memory database.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_compact::{KeyPair, Seed};
use http_body_util::BodyExt;
use nodetunnel_lobby::config::{defaults, Config};
use nodetunnel_lobby::device::login_message;
use nodetunnel_lobby::state::State;
use nodetunnel_lobby::store::Store;
use nodetunnel_ticket::{generate_keypair, RoomGrant, Trust, Verifier};
use serde_json::{json, Value};
use tower::ServiceExt;

const RELAY_TOKEN: &str = "relay-secret";
const ADMIN_TOKEN: &str = "admin-secret";

fn config(secret: String) -> Config {
    Config {
        bind_address: defaults::bind_address(),
        database_url: String::new(),
        issuer_name: "lobby".into(),
        issuer_secret_key: secret,
        apps: vec!["game".into()],
        apps_endpoint: String::new(),
        apps_token: String::new(),
        relay_token: RELAY_TOKEN.into(),
        relays: vec![],
        relay_timeout_secs: 90,
        ticket_ttl_secs: 60,
        session_ttl_secs: 3600,
        challenge_secret: String::new(),
        admin_token: ADMIN_TOKEN.into(),
        default_policy: String::new(),
        revocation_window_secs: 6 * 3600,
        analytics: true,
        public_url: "https://lobby.example.com".into(),
        secrets_key: "0123456789abcdef0123456789abcdef".into(),
        steam_api_url: defaults::steam_api_url(),
        trust_proxy: false,
        new_devices_per_ip_per_hour: 3,
        logins_per_ip_per_minute: 100,
        tickets_per_player_per_minute: 100,
    }
}

struct Lobby {
    app: Router,
    verifier_for: Box<dyn Fn(&str) -> Verifier>,
}

async fn lobby() -> Lobby {
    lobby_with(|_| {}).await
}

async fn lobby_with(tweak: impl FnOnce(&mut Config)) -> Lobby {
    let (secret, public) = generate_keypair().unwrap();
    let mut config = config(secret);
    tweak(&mut config);
    config.validate().unwrap();
    let state = Arc::new(State::new(config, Store::memory().await.unwrap()).unwrap());
    Lobby {
        app: nodetunnel_lobby::router(state),
        verifier_for: Box::new(move |relay_id| {
            let mut v = Verifier::new(relay_id);
            v.add_issuer(&format!("lobby:{public}")).unwrap();
            v
        }),
    }
}

impl Lobby {
    async fn call(&self, method: &str, uri: &str, auth: Option<&str>, body: Value) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri).header("content-type", "application/json");
        if let Some(token) = auth {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
        let res = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn heartbeat(&self, token: &str, body: Value) -> StatusCode {
        self.heartbeat_reply(token, body).await.0
    }

    async fn heartbeat_reply(&self, token: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::post("/v1/relays/heartbeat")
            .header("content-type", "application/json")
            .header("x-relay-token", token)
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn admin(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri)
            .header("content-type", "application/json")
            .header("x-admin-token", ADMIN_TOKEN);
        if body.is_null() {
            req = req.header("content-length", "0");
        }
        let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
        let res = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn session(&self, kp: &KeyPair) -> (String, String) {
        let (status, login) = self.login(kp, "game").await;
        assert_eq!(status, StatusCode::OK, "{login}");
        (login["session"].as_str().unwrap().into(), login["player_id"].as_str().unwrap().into())
    }

    /// Logs in a device and returns (session, player_id).
    async fn login(&self, kp: &KeyPair, app: &str) -> (StatusCode, Value) {
        let (status, body) = self.call("POST", "/v1/auth/device/challenge", None, json!({ "app": app })).await;
        if status != StatusCode::OK {
            return (status, body);
        }
        let challenge = body["challenge"].as_str().unwrap().to_string();
        let sig = kp.sk.sign(login_message(app, &challenge), None);
        self.call("POST", "/v1/auth/device/login", None, json!({
            "app": app,
            "challenge": challenge,
            "public_key": B64.encode(*kp.pk),
            "signature": B64.encode(*sig),
        })).await
    }
}

fn relay_heartbeat(rooms: Value) -> Value {
    json!({ "relay_id": "relay-1", "version": "0.1.0", "players": 1, "address": "relay.example:8080", "room_list": rooms })
}

#[tokio::test]
async fn device_login_create_and_join() {
    let lobby = lobby().await;
    let host = KeyPair::from_seed(Seed::generate());
    let guest = KeyPair::from_seed(Seed::generate());

    let (status, login) = lobby.login(&host, "game").await;
    assert_eq!(status, StatusCode::OK, "{login}");
    let host_session = login["session"].as_str().unwrap().to_string();
    let host_player = login["player_id"].as_str().unwrap().to_string();
    assert!(host_player.starts_with("device:"));

    // Same key, same player.
    let (_, again) = lobby.login(&host, "game").await;
    assert_eq!(again["player_id"], host_player.as_str());

    // No relay has reported in yet.
    let (status, _) = lobby.call("POST", "/v1/rooms", Some(&host_session), Value::Null).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    assert_eq!(lobby.heartbeat(RELAY_TOKEN, relay_heartbeat(json!([]))).await, StatusCode::OK);

    let (status, created) = lobby.call("POST", "/v1/rooms", Some(&host_session), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["relay_id"], "relay-1");
    assert_eq!(created["relay_address"], "relay.example:8080");
    let ticket = (lobby.verifier_for)("relay-1").verify(created["ticket"].as_str().unwrap().as_bytes()).unwrap();
    assert_eq!(ticket.player, host_player);
    assert_eq!(ticket.app, "game");
    assert_eq!(ticket.room, RoomGrant::Create);
    assert_eq!(ticket.trust, Trust::Anonymous);

    // The host made room QWE123 on the relay, and the relay reports it.
    let rooms = json!([
        { "code": "QWE123", "app": "game", "public": true, "metadata": "fun", "players": 1, "host": host_player },
        { "code": "PRIV99", "app": "game", "public": false, "players": 1 },
        { "code": "OTHER1", "app": "other", "public": true, "players": 1 },
    ]);
    lobby.heartbeat(RELAY_TOKEN, relay_heartbeat(rooms)).await;

    let (_, login) = lobby.login(&guest, "game").await;
    let guest_session = login["session"].as_str().unwrap().to_string();

    let (status, list) = lobby.call("GET", "/v1/rooms", Some(&guest_session), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let codes: Vec<&str> = list["rooms"].as_array().unwrap().iter().map(|r| r["code"].as_str().unwrap()).collect();
    assert_eq!(codes, vec!["QWE123"], "only this app's public rooms");

    let (status, joined) = lobby.call("POST", "/v1/rooms/qwe123/join", Some(&guest_session), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    let ticket = (lobby.verifier_for)("relay-1").verify(joined["ticket"].as_str().unwrap().as_bytes()).unwrap();
    assert_eq!(ticket.room, RoomGrant::Join("QWE123".into()));

    // Private rooms are joinable by code, other apps' rooms are not.
    let (status, _) = lobby.call("POST", "/v1/rooms/PRIV99/join", Some(&guest_session), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = lobby.call("POST", "/v1/rooms/OTHER1/join", Some(&guest_session), Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Logging out ends the session.
    lobby.call("POST", "/v1/auth/logout", Some(&guest_session), Value::Null).await;
    let (status, _) = lobby.call("GET", "/v1/rooms", Some(&guest_session), Value::Null).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn requests_without_a_valid_session_are_refused() {
    let lobby = lobby().await;
    for auth in [None, Some("made-up")] {
        let (status, _) = lobby.call("POST", "/v1/rooms", auth, Value::Null).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn unknown_apps_cannot_log_in() {
    let lobby = lobby().await;
    let kp = KeyPair::from_seed(Seed::generate());
    let (status, _) = lobby.login(&kp, "not-registered").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn heartbeats_need_the_relay_token() {
    let lobby = lobby().await;
    assert_eq!(lobby.heartbeat("wrong", relay_heartbeat(json!([]))).await, StatusCode::UNAUTHORIZED);
    assert_eq!(lobby.heartbeat("", relay_heartbeat(json!([]))).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn new_devices_are_rate_limited_per_ip_but_returning_ones_are_not() {
    let lobby = lobby().await; // 3 new devices per IP per hour
    let first = KeyPair::from_seed(Seed::generate());
    assert_eq!(lobby.login(&first, "game").await.0, StatusCode::OK);
    for _ in 0..2 {
        assert_eq!(lobby.login(&KeyPair::from_seed(Seed::generate()), "game").await.0, StatusCode::OK);
    }
    assert_eq!(lobby.login(&KeyPair::from_seed(Seed::generate()), "game").await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(lobby.login(&first, "game").await.0, StatusCode::OK, "known device still logs in");
}

#[tokio::test]
async fn ticket_requests_are_rate_limited_per_player() {
    let lobby = lobby_with(|c| c.tickets_per_player_per_minute = 2).await;
    lobby.heartbeat(RELAY_TOKEN, relay_heartbeat(json!([]))).await;
    let (_, login) = lobby.login(&KeyPair::from_seed(Seed::generate()), "game").await;
    let session = login["session"].as_str().unwrap();
    for _ in 0..2 {
        assert_eq!(lobby.call("POST", "/v1/rooms", Some(session), Value::Null).await.0, StatusCode::OK);
    }
    assert_eq!(lobby.call("POST", "/v1/rooms", Some(session), Value::Null).await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn app_policy_shapes_tickets() {
    let lobby = lobby().await;
    lobby.heartbeat(RELAY_TOKEN, relay_heartbeat(json!([{ "code": "ROOM01", "app": "game", "public": true, "players": 1 }]))).await;
    let (session, _) = lobby.session(&KeyPair::from_seed(Seed::generate())).await;

    let (status, _) = lobby.admin("PUT", "/v1/admin/apps/game/policy", json!({
        "actor": "dev@example.com",
        "policy": {
            "default": { "max_room_size": 8, "bandwidth_bytes_per_sec": 65536 },
            "trust": { "anonymous": { "can_host_public": false, "bandwidth_bytes_per_sec": 32768, "rooms_per_hour": 1 } }
        }
    })).await;
    assert_eq!(status, StatusCode::OK);

    let (_, created) = lobby.call("POST", "/v1/rooms", Some(&session), Value::Null).await;
    let ticket = (lobby.verifier_for)("relay-1").verify(created["ticket"].as_str().unwrap().as_bytes()).unwrap();
    assert_eq!(ticket.limits.max_room_size, Some(8));
    assert_eq!(ticket.limits.bandwidth_bytes_per_sec, Some(32768));
    assert_eq!(ticket.limits.can_host_public, Some(false));

    let (status, _) = lobby.call("POST", "/v1/rooms", Some(&session), Value::Null).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "rooms_per_hour = 1");

    let (_, joined) = lobby.call("POST", "/v1/rooms/ROOM01/join", Some(&session), Value::Null).await;
    let ticket = (lobby.verifier_for)("relay-1").verify(joined["ticket"].as_str().unwrap().as_bytes()).unwrap();
    assert_eq!(ticket.limits.bandwidth_bytes_per_sec, Some(32768));
    assert_eq!(ticket.limits.max_room_size, None);

    // No hosting at all, then no anonymous logins.
    lobby.admin("PUT", "/v1/admin/apps/game/policy", json!({ "actor": "dev", "policy": { "default": { "can_host": false } } })).await;
    assert_eq!(lobby.call("POST", "/v1/rooms", Some(&session), Value::Null).await.0, StatusCode::FORBIDDEN);
    lobby.admin("PUT", "/v1/admin/apps/game/policy", json!({ "actor": "dev", "policy": { "providers": ["steam"] } })).await;
    assert_eq!(lobby.login(&KeyPair::from_seed(Seed::generate()), "game").await.0, StatusCode::FORBIDDEN);

    // Bad policies are refused; the audit log saw the three changes.
    let (status, _) = lobby.admin("PUT", "/v1/admin/apps/game/policy", json!({ "actor": "dev", "policy": { "trust": { "vip": {} } } })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, log) = lobby.admin("GET", "/v1/admin/audit?app=game", Value::Null).await;
    assert_eq!(log.as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn player_bans_block_logins_and_tickets_and_reach_relays() {
    let lobby = lobby().await;
    lobby.heartbeat(RELAY_TOKEN, relay_heartbeat(json!([]))).await;
    let cheater = KeyPair::from_seed(Seed::generate());
    let (session, player) = lobby.session(&cheater).await;
    let (other_session, _) = lobby.session(&KeyPair::from_seed(Seed::generate())).await;

    let (status, ban) = lobby.admin("POST", "/v1/admin/bans", json!({
        "scope": "app", "app": "game", "target_kind": "player", "target": player,
        "reason": "aimbot", "author": "mod@example.com"
    })).await;
    assert_eq!(status, StatusCode::CREATED, "{ban}");

    // The existing session ended, a new login is refused, others are fine.
    assert_eq!(lobby.call("POST", "/v1/rooms", Some(&session), Value::Null).await.0, StatusCode::UNAUTHORIZED);
    let (status, body) = lobby.login(&cheater, "game").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "You are banned", "the moderator's reason stays private");
    assert_eq!(lobby.call("POST", "/v1/rooms", Some(&other_session), Value::Null).await.0, StatusCode::OK);

    // Relays hear about it in the heartbeat reply.
    let (_, reply) = lobby.heartbeat_reply(RELAY_TOKEN, relay_heartbeat(json!([]))).await;
    assert_eq!(reply["revoked"], json!([{ "player": player, "app": "game", "reason": "" }]));

    // Lifting it lets the player back in and stops the revocation.
    let id = ban["id"].as_i64().unwrap();
    assert_eq!(lobby.admin("DELETE", &format!("/v1/admin/bans/{id}?actor=mod"), Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(lobby.login(&cheater, "game").await.0, StatusCode::OK);
    let (_, reply) = lobby.heartbeat_reply(RELAY_TOKEN, relay_heartbeat(json!([]))).await;
    assert_eq!(reply["revoked"], json!([]));
    assert_eq!(lobby.admin("DELETE", &format!("/v1/admin/bans/{id}?actor=mod"), Value::Null).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ip_bans_and_temporary_bans() {
    let lobby = lobby().await;
    // Test requests have no socket address, so they come from 0.0.0.0.
    let (status, _) = lobby.admin("POST", "/v1/admin/bans", json!({
        "scope": "global", "target_kind": "ip", "target": "0.0.0.0/8",
        "reason": "abuse wave", "author": "ops", "expires_in_secs": 3600
    })).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = lobby.login(&KeyPair::from_seed(Seed::generate()), "game").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body["error"].as_str().unwrap().starts_with("You are banned until "), "{body}");

    let (_, bans) = lobby.admin("GET", "/v1/admin/bans?app=game", Value::Null).await;
    assert_eq!(bans.as_array().unwrap().len(), 1, "global bans show up under every app");
}

#[tokio::test]
async fn admin_api_needs_its_token() {
    let lobby = lobby().await;
    let req = Request::get("/v1/admin/bans").header("x-admin-token", "wrong").body(Body::empty()).unwrap();
    assert_eq!(lobby.app.clone().oneshot(req).await.unwrap().status(), StatusCode::UNAUTHORIZED);

    let off = lobby_with(|c| c.admin_token = String::new()).await;
    assert_eq!(off.admin("GET", "/v1/admin/bans", Value::Null).await.0, StatusCode::NOT_FOUND);

    let (status, _) = lobby.admin("POST", "/v1/admin/bans", json!({
        "scope": "global", "target_kind": "player", "target": "no-provider", "reason": "x", "author": "y"
    })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

fn total(counts: &Value) -> u64 {
    counts.as_object().unwrap().values().map(|v| v.as_u64().unwrap()).sum()
}

#[tokio::test]
async fn stats_combine_relay_usage_and_lobby_activity() {
    let lobby = lobby_with(|c| c.tickets_per_player_per_minute = 1).await;
    let mut hb = relay_heartbeat(json!([]));
    hb["app_players"] = json!({ "game": 3 });
    hb["usage"] = json!({ "boot_id": "b1", "seq": 1, "apps": [{
        "app": "game", "bytes": 1000, "rooms": 2,
        "disconnects": { "left": 4 }, "rejected": { "full": 1 },
        "limit_hits": { "join_attempts": 5 }, "limited_players": { "device:bad": 5 },
    }]});
    // The second one is a resend after a lost reply.
    assert_eq!(lobby.heartbeat(RELAY_TOKEN, hb.clone()).await, StatusCode::OK);
    assert_eq!(lobby.heartbeat(RELAY_TOKEN, hb).await, StatusCode::OK);
    let second = json!({ "relay_id": "relay-2", "app_players": { "game": 4 } });
    assert_eq!(lobby.heartbeat(RELAY_TOKEN, second).await, StatusCode::OK);

    let (session, player) = lobby.session(&KeyPair::from_seed(Seed::generate())).await;
    assert_eq!(lobby.call("POST", "/v1/rooms", Some(&session), Value::Null).await.0, StatusCode::OK);
    assert_eq!(lobby.call("POST", "/v1/rooms", Some(&session), Value::Null).await.0, StatusCode::TOO_MANY_REQUESTS);

    let (status, stats) = lobby.admin("GET", "/v1/admin/apps/game/stats?days=7", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{stats}");
    assert_eq!((&stats["enabled"], &stats["players_now"]), (&json!(true), &json!(7)));
    let days = stats["days"].as_array().unwrap();
    assert_eq!(days.len(), 7);
    let today = &days[6];
    assert_eq!((&today["bytes"], &today["rooms"], &today["peak_players"]), (&json!(1000), &json!(2), &json!(7)));
    assert_eq!(today["disconnects"], json!({ "left": 4 }));
    assert_eq!(today["logins"], json!({ "device": 1 }));
    assert_eq!(today["tickets"], json!({ "host": 1 }));
    assert_eq!(today["limit_hits"], json!({ "join_attempts": 5, "tickets_per_minute": 1 }));
    assert_eq!(total(&today["players"]), 2);
    assert_eq!(stats["limited_players"], json!([{ "player": "device:bad", "hits": 5 }, { "player": player, "hits": 1 }]));

    let (_, other) = lobby.admin("GET", "/v1/admin/apps/other/stats", Value::Null).await;
    assert!(other["days"].as_array().unwrap().iter().all(|d| d["bytes"] == 0));
    assert_eq!(lobby.call("GET", "/v1/admin/apps/game/stats", None, Value::Null).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn nothing_is_counted_when_analytics_is_off() {
    let lobby = lobby_with(|c| c.analytics = false).await;
    let mut hb = relay_heartbeat(json!([]));
    hb["app_players"] = json!({ "game": 3 });
    hb["usage"] = json!({ "boot_id": "b1", "seq": 1, "apps": [{ "app": "game", "bytes": 1000 }] });
    assert_eq!(lobby.heartbeat(RELAY_TOKEN, hb).await, StatusCode::OK);
    lobby.session(&KeyPair::from_seed(Seed::generate())).await;

    let (_, stats) = lobby.admin("GET", "/v1/admin/apps/game/stats?days=1", Value::Null).await;
    assert_eq!(stats["enabled"], false);
    let today = &stats["days"][0];
    assert_eq!((&today["bytes"], &today["peak_players"]), (&json!(0), &json!(0)));
    assert_eq!((total(&today["logins"]), total(&today["players"])), (0, 0));
}

const STEAM_KEY: &str = "PUBLISHERKEY123";
const OWNER: u64 = 76561190000000001;
const BORROWER: u64 = 76561190000000002;
const PIRATE: u64 = 76561190000000003;

/// A stand-in for the Steam Web API. Tickets: aa = owner, bb = borrows from
/// the owner, cc = doesn't own the game, dd = banned by the publisher.
async fn fake_steam() -> String {
    use axum::extract::Query;
    use axum::http::HeaderMap;
    use axum::routing::get;
    use axum::Json;
    use std::collections::HashMap;

    type Params = Query<HashMap<String, String>>;
    fn key_ok(headers: &HeaderMap, q: &HashMap<String, String>) -> bool {
        headers.get("x-webapi-key").is_some_and(|k| k == STEAM_KEY) && q["appid"] == "480" && !q.contains_key("key")
    }
    async fn auth(headers: HeaderMap, Query(q): Params) -> Result<Json<Value>, StatusCode> {
        if !key_ok(&headers, &q) {
            return Err(StatusCode::FORBIDDEN);
        }
        let expected = nodetunnel_lobby::steam::identity_for("https://lobby.example.com");
        let (id, owner) = match q["ticket"].as_str() {
            "aa" | "dd" if q["identity"] == expected => (OWNER, OWNER),
            "bb" => (BORROWER, OWNER),
            "cc" => (PIRATE, PIRATE),
            _ => return Ok(Json(json!({ "response": { "error": { "errorcode": 101, "errordesc": "Invalid ticket" } } }))),
        };
        Ok(Json(json!({ "response": { "params": {
            "result": "OK", "steamid": id.to_string(), "ownersteamid": owner.to_string(),
            "vacbanned": false, "publisherbanned": q["ticket"] == "dd",
        } } })))
    }
    async fn owns(headers: HeaderMap, Query(q): Params) -> Result<Json<Value>, StatusCode> {
        if !key_ok(&headers, &q) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(Json(json!({ "appownership": { "ownsapp": q["steamid"] != PIRATE.to_string(), "permanent": true, "result": "OK" } })))
    }

    let app = Router::new()
        .route("/ISteamUserAuth/AuthenticateUserTicket/v1/", get(auth))
        .route("/ISteamUser/CheckAppOwnership/v4/", get(owns));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

impl Lobby {
    async fn steam_login(&self, ticket: &str) -> (StatusCode, Value) {
        self.call("POST", "/v1/auth/steam/login", None, json!({ "app": "game", "ticket": ticket })).await
    }

    async fn set_steam(&self, key: &str) -> StatusCode {
        let body = json!({ "actor": "dev", "steam_app_id": 480, "web_api_key": key });
        self.admin("PUT", "/v1/admin/apps/game/steam", body).await.0
    }
}

#[tokio::test]
async fn steam_login_gives_platform_owner_tickets() {
    let url = fake_steam().await;
    let lobby = lobby_with(|c| c.steam_api_url = url).await;
    assert_eq!(lobby.steam_login("aa").await.0, StatusCode::FORBIDDEN, "not set up yet");
    assert_eq!(lobby.set_steam(STEAM_KEY).await, StatusCode::NO_CONTENT);

    let (status, login) = lobby.steam_login("aa").await;
    assert_eq!(status, StatusCode::OK, "{login}");
    assert_eq!(login["player_id"], format!("steam:{OWNER}"));
    assert_eq!(login["trust"], "platform_owner");

    lobby.heartbeat(RELAY_TOKEN, relay_heartbeat(json!([]))).await;
    let (_, room) = lobby.call("POST", "/v1/rooms", login["session"].as_str(), Value::Null).await;
    let ticket = (lobby.verifier_for)("relay-1").verify(room["ticket"].as_str().unwrap().as_bytes()).unwrap();
    assert_eq!((ticket.player, ticket.trust), (format!("steam:{OWNER}"), Trust::PlatformOwner));

    let (_, stats) = lobby.admin("GET", "/v1/admin/apps/game/stats?days=1", Value::Null).await;
    assert_eq!(stats["days"][0]["players"], json!({ "steam": 1 }));
}

#[tokio::test]
async fn steam_login_refusals() {
    let url = fake_steam().await;
    let lobby = lobby_with(|c| c.steam_api_url = url).await;
    lobby.set_steam(STEAM_KEY).await;

    for bad in ["", "zz", "ee", &"a".repeat(5121)] {
        assert_eq!(lobby.steam_login(bad).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(lobby.steam_login("cc").await.0, StatusCode::FORBIDDEN, "doesn't own the game");
    assert_eq!(lobby.steam_login("dd").await.0, StatusCode::FORBIDDEN, "banned by the publisher");

    // A ban on the owner also stops accounts that borrow the game from them.
    assert_eq!(lobby.steam_login("bb").await.0, StatusCode::OK);
    lobby.admin("POST", "/v1/admin/bans", json!({
        "scope": "app", "app": "game", "target_kind": "player", "target": format!("steam:{OWNER}"), "reason": "r", "author": "dev",
    })).await;
    assert_eq!(lobby.steam_login("aa").await.0, StatusCode::FORBIDDEN);
    assert_eq!(lobby.steam_login("bb").await.0, StatusCode::FORBIDDEN);

    // Our misconfiguration is not the player's fault.
    lobby.set_steam("WRONGKEY").await;
    assert_eq!(lobby.steam_login("aa").await.0, StatusCode::SERVICE_UNAVAILABLE);
    lobby.admin("PUT", "/v1/admin/apps/game/policy", json!({ "actor": "dev", "policy": { "providers": ["device"] } })).await;
    assert_eq!(lobby.steam_login("aa").await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn steam_tickets_for_another_lobby_are_refused() {
    let url = fake_steam().await;
    let lobby = lobby_with(|c| {
        c.steam_api_url = url;
        c.public_url = "https://evil.example.com".into();
    }).await;
    lobby.set_steam(STEAM_KEY).await;
    assert_eq!(lobby.steam_login("aa").await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_steam_key_never_comes_back_out() {
    let lobby = lobby().await;
    assert_eq!(lobby.admin("GET", "/v1/admin/apps/game/steam", Value::Null).await.0, StatusCode::NOT_FOUND);
    lobby.set_steam(STEAM_KEY).await;
    let (_, shown) = lobby.admin("GET", "/v1/admin/apps/game/steam", Value::Null).await;
    assert_eq!(shown["steam_app_id"], 480);
    let (_, audit) = lobby.admin("GET", "/v1/admin/audit", Value::Null).await;
    assert_eq!(audit[0]["action"], "steam.set");
    assert!(!format!("{shown}{audit}").contains(STEAM_KEY));

    assert_eq!(lobby.admin("DELETE", "/v1/admin/apps/game/steam?actor=dev", Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(lobby.admin("GET", "/v1/admin/apps/game/steam", Value::Null).await.0, StatusCode::NOT_FOUND);

    let off = lobby_with(|c| { c.public_url.clear(); c.secrets_key.clear(); }).await;
    assert_eq!(off.set_steam(STEAM_KEY).await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn relays_with_a_key_get_encrypted_session_keys() {
    let lobby = lobby().await;
    let (session, _) = lobby.session(&KeyPair::from_seed(Seed::generate())).await;
    let relay = nodetunnel_ticket::RelayKey::generate().unwrap();

    lobby.heartbeat(RELAY_TOKEN, relay_heartbeat(json!([]))).await;
    let (_, room) = lobby.call("POST", "/v1/rooms", Some(&session), json!({})).await;
    assert_eq!(room["session_key"], "", "older relay");

    let mut hb = relay_heartbeat(json!([{ "code": "ROOM01", "app": "game", "public": true, "players": 1 }]));
    hb["public_key"] = json!("nonsense");
    assert_eq!(lobby.heartbeat(RELAY_TOKEN, hb.clone()).await, StatusCode::BAD_REQUEST);
    hb["public_key"] = json!(relay.public_key());
    assert_eq!(lobby.heartbeat(RELAY_TOKEN, hb).await, StatusCode::OK);

    for path in ["/v1/rooms", "/v1/rooms/ROOM01/join"] {
        let (status, room) = lobby.call("POST", path, Some(&session), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let ticket = (lobby.verifier_for)("relay-1").verify(room["ticket"].as_str().unwrap().as_bytes()).unwrap();
        let key = relay.session_key(&ticket).unwrap();
        assert_eq!(room["session_key"], B64.encode(key));
    }
}
