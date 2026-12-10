use std::collections::HashMap;
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use serde::Serialize;
use tracing::{debug, info, warn};
use crate::config::loader::Config;
use nodetunnel_protocol::packet::Packet;
use crate::relay::apps::Apps;
use crate::relay::clients::{ClientState, Clients};
use crate::relay::handlers::auth::{AuthHandler, AuthState};
use crate::relay::replay::ReplayCache;
use crate::relay::handlers::disconnect::DisconnectHandler;
use crate::relay::handlers::game_data::GameDataHandler;
use crate::relay::handlers::joiner_keys;
use crate::relay::handlers::room::RoomHandler;
use crate::relay::revocations::{HeartbeatReply, Revocation, Revocations};
use crate::relay::join_limiter::JoinLimiter;
use crate::relay::usage::{UsageBatch, UsageOutbox};
use crate::relay::whitelist::{RemoteResult, Whitelist};
use crate::udp::common::{TransferChannel, ServerEvent};
use crate::udp::paper_interface::PaperInterface;
use crate::udp::sessions::SESSION_LIMIT_REASON;

pub struct RelayServer {
    udp: PaperInterface,
    http_client: reqwest::Client,

    auth: AuthState,
    whitelist_results: mpsc::UnboundedReceiver<RemoteResult>,
    /// Bans the lobby sent back in heartbeat replies.
    revocations_tx: mpsc::UnboundedSender<Vec<Revocation>>,
    revocations_rx: mpsc::UnboundedReceiver<Vec<Revocation>>,
    join_limiter: JoinLimiter,

    /// Fingerprint of the rooms in the last heartbeat sent.
    last_rooms_sent: Option<u64>,
    /// Whether the last heartbeat was delivered. A failed one is retried
    /// on the next room check instead of waiting for the regular interval.
    heartbeat_delivered: Arc<AtomicBool>,
    last_heartbeat_at: Option<Instant>,
    usage: UsageOutbox,

    config: Config,
    apps: Apps,
    clients: Clients,
}

// Remote app checks run off the relay loop; this bounds how long a client waits.
const WHITELIST_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Sessions idle for longer than this are considered dead and removed.
/// Clients send a keepalive every 5s, so this tolerates two lost keepalives.
const SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// "Banned" plus the reason, short enough for the client's string limit.
pub(crate) fn ban_message(reason: &str) -> String {
    let reason: String = reason.chars().take(48).collect();
    if reason.is_empty() { "Banned".to_string() } else { format!("Banned: {reason}") }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[derive(Serialize)]
struct Heartbeat<'a> {
    relay_id: &'a str,
    version: &'a str,
    players: usize,
    rooms: usize,
    /// Where players connect, if configured.
    address: &'a str,
    /// Every room, so a lobby can list them and route joins by code.
    room_list: Vec<HeartbeatRoom<'a>>,
    /// Authenticated players per app right now.
    app_players: HashMap<&'a str, usize>,
    /// Counters since the last delivered batch. See `usage.rs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<UsageBatch>,
}

#[derive(Serialize, Hash)]
struct HeartbeatRoom<'a> {
    code: &'a str,
    app: &'a str,
    public: bool,
    metadata: &'a str,
    players: usize,
    /// The host's player ID, if it connected with a ticket.
    host: Option<&'a str>,
}

/// How often to check whether rooms changed. A lobby learns about a new room
/// within this long, instead of waiting for the next regular heartbeat.
const ROOM_CHANGE_CHECK: Duration = Duration::from_secs(1);
const HEARTBEAT_RETRY_DELAY: Duration = Duration::from_secs(5);

fn heartbeat_rooms<'a>(apps: &'a Apps, clients: &'a Clients) -> Vec<HeartbeatRoom<'a>> {
    apps.iter()
        .flat_map(|app| app.rooms.iter().map(move |room| (app, room)))
        .map(|(app, room)| HeartbeatRoom {
            code: &room.join_code,
            app: &app.token,
            public: room.is_public,
            metadata: &room.metadata,
            players: room.get_clients().len(),
            host: clients.get(room.get_host())
                .and_then(|c| c.player.as_ref())
                .map(|p| p.id.as_str()),
        })
        .collect()
}

/// Order-independent fingerprint of the room list.
fn rooms_fingerprint(rooms: &[HeartbeatRoom<'_>]) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let state = std::hash::BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default();
    rooms.iter().fold(rooms.len() as u64, |acc, room| {
        let mut h = state.build_hasher();
        std::hash::Hash::hash(room, &mut h);
        acc.wrapping_add(h.finish())
    })
}

impl RelayServer {
    pub fn new(transport: PaperInterface, config: Config) -> Self {
        let http_client = reqwest::Client::builder()
            .timeout(WHITELIST_REQUEST_TIMEOUT)
            .build()
            .expect("failed to build the HTTP client");

        let (results_tx, whitelist_results) = mpsc::unbounded_channel();
        let whitelist = if config.remote_whitelist_endpoint.is_empty() || config.remote_whitelist_token.is_empty() {
            Whitelist::local(config.whitelist.clone())
        } else {
            info!("checking app IDs against {}", config.remote_whitelist_endpoint);
            Whitelist::remote(
                config.whitelist.clone(),
                config.remote_whitelist_endpoint.clone(),
                config.remote_whitelist_token.clone(),
                http_client.clone(),
                results_tx,
            )
        };

        let settings = config.auth_settings().expect("auth settings are checked when the config loads");
        let banned_ips = config.banned_ip_nets().expect("banned_ips is checked when the config loads");
        if !banned_ips.is_empty() {
            info!("{} banned IP range(s)", banned_ips.len());
        }
        let (revocations_tx, revocations_rx) = mpsc::unbounded_channel();
        let modes = settings.modes;
        info!("auth modes: open={} app_id={} ticket={}", modes.open, modes.app_id, modes.ticket);
        if modes.open {
            warn!("AUTH_MODES includes open: any client can use this relay. Fine for LAN and private relays, not for public ones.");
        } else if modes.app_id && whitelist.is_empty() {
            warn!("WHITELIST is empty and no remote whitelist is set: every app ID will be rejected. Set WHITELIST=* to allow all apps.");
        } else if modes.app_id && whitelist.allows_everything() {
            warn!("WHITELIST=* allows every app ID to use this relay");
        }
        if let Some(verifier) = &settings.verifier {
            info!("accepting tickets from {} issuer(s) for relay {}", verifier.issuer_count(), config.relay_id);
        }

        Self {
            udp: transport,
            http_client,
            auth: AuthState {
                settings,
                whitelist,
                replay: ReplayCache::new(),
                banned_ips,
                revoked: Revocations::new(),
            },
            revocations_tx,
            revocations_rx,
            whitelist_results,
            join_limiter: JoinLimiter::new(),
            last_rooms_sent: None,
            heartbeat_delivered: Arc::new(AtomicBool::new(false)),
            last_heartbeat_at: None,
            usage: UsageOutbox::new(),
            config,
            apps: Apps::new(),
            clients: Clients::new(),
        }
    }

    /// Starts the server loop.
    pub async fn run(&mut self) -> Result<(), Box<dyn Error>> {
        // TODO: remove magic numbers
        let mut cleanup = tokio::time::interval(Duration::from_secs(2));
        // TODO: remove magic numbers
        let mut resend  = tokio::time::interval(Duration::from_millis(50));
        let mut heartbeat = tokio::time::interval(Duration::from_secs(self.config.heartbeat_interval_secs));
        let mut room_check = tokio::time::interval(ROOM_CHANGE_CHECK);
        room_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        resend.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                result = self.udp.recv_events() => {
                    let events = result?;
                    for event in events {
                        self.handle_event(event).await;
                    }
                }

                Some(result) = self.whitelist_results.recv() => {
                    AuthHandler::new(
                        &mut self.udp,
                        &mut self.auth,
                        &mut self.clients,
                        &mut self.apps,
                        &self.config,
                    ).complete_remote_check(&result).await;
                }

                Some(revoked) = self.revocations_rx.recv() => {
                    self.apply_revocations(revoked).await;
                }

                _ = cleanup.tick() => {
                    self.join_limiter.prune(Instant::now());
                    self.auth.revoked.prune(Instant::now());
                    self.auth.replay.prune(unix_now());
                    // TODO: remove magic numbers
                    for (client_id, reason) in self.udp.connection_manager.expired_sessions(SESSION_IDLE_TIMEOUT) {
                        let cause = if reason == SESSION_LIMIT_REASON { "session_limit" } else { "timeout" };
                        if cause == "session_limit" {
                            self.count_limit_hit(client_id, "session");
                        }
                        DisconnectHandler::new(
                            &mut self.udp,
                            &mut self.clients,
                            &mut self.apps,
                        ).drop_client(client_id, reason, cause).await;
                    }
                }

                _ = resend.tick() => {
                    // TODO: remove magic numbers
                    self.udp.do_resends(Duration::from_millis(100)).await;
                }

                _ = heartbeat.tick() => {
                    self.send_heartbeat(true);
                }

                _ = room_check.tick() => {
                    self.send_heartbeat(false);
                }
            }
        }
    }

    /// Sends a heartbeat. Unless `always`, only when the rooms changed.
    fn send_heartbeat(&mut self, always: bool) {
        if self.config.heartbeat_endpoint.is_empty() {
            return;
        }

        let fingerprint = rooms_fingerprint(&heartbeat_rooms(&self.apps, &self.clients));
        if !always {
            let now = Instant::now();
            let delivered = self.heartbeat_delivered.load(Ordering::Relaxed);
            let changed = self.last_rooms_sent != Some(fingerprint);
            // Retrying a failed heartbeat waits a bit, so a lobby outage
            // doesn't fill the log every second.
            let retry_due = self.last_heartbeat_at
                .is_none_or(|at| now.duration_since(at) >= HEARTBEAT_RETRY_DELAY);
            if !(changed || (!delivered && retry_due)) {
                return;
            }
        }
        self.last_heartbeat_at = Some(Instant::now());

        let token = if self.config.heartbeat_token.is_empty() {
            &self.config.remote_whitelist_token
        } else {
            &self.config.heartbeat_token
        };
        let usage = self.usage.batch(self.apps.usages_mut());
        let usage_seq = usage.as_ref().map_or(0, |b| b.seq);
        let usage_confirmed = self.usage.confirmed();

        let room_list = heartbeat_rooms(&self.apps, &self.clients);
        let mut app_players: HashMap<&str, usize> = HashMap::new();
        for id in self.clients.ids() {
            if let Some(app) = self.clients.get(id).and_then(|c| c.state.app_id()).and_then(|id| self.apps.get(id)) {
                *app_players.entry(&app.token).or_default() += 1;
            }
        }
        let body = Heartbeat {
            relay_id: &self.config.relay_id,
            version: env!("CARGO_PKG_VERSION"),
            players: self.clients.player_count(),
            rooms: room_list.len(),
            address: &self.config.public_address,
            room_list,
            app_players,
            usage,
        };

        let request = self.http_client
            .post(&self.config.heartbeat_endpoint)
            .header("X-Relay-Token", token)
            .json(&body);
        self.last_rooms_sent = Some(fingerprint);
        // Pessimistic until it lands, so the next check doesn't skip a
        // change that is still in flight or lost.
        self.heartbeat_delivered.store(false, Ordering::Relaxed);
        let delivered_flag = self.heartbeat_delivered.clone();
        let revocations = self.revocations_tx.clone();

        tokio::spawn(async move {
            let delivered = match request.send().await {
                Ok(res) if res.status().is_success() => {
                    debug!("heartbeat sent");
                    usage_confirmed.fetch_max(usage_seq, Ordering::Relaxed);
                    // A lobby replies with bans to apply; other endpoints may not.
                    if let Ok(reply) = res.json::<HeartbeatReply>().await {
                        if !reply.revoked.is_empty() {
                            let _ = revocations.send(reply.revoked);
                        }
                    }
                    true
                }
                Ok(res) => {
                    warn!("heartbeat rejected: {}", res.status());
                    false
                }
                Err(e) => {
                    warn!("heartbeat failed: {}", e);
                    false
                }
            };
            delivered_flag.store(delivered, Ordering::Relaxed);
        });
    }

    fn count_limit_hit(&mut self, client_id: u64, kind: &'static str) {
        let Some(client) = self.clients.get(client_id) else { return };
        let Some(app) = client.state.app_id().and_then(|id| self.apps.get_mut(id)) else { return };
        app.usage.limit_hit(kind, client.player.as_ref().map(|p| p.id.as_str()));
    }

    /// Remembers lobby bans and kicks the matching players.
    async fn apply_revocations(&mut self, revoked: Vec<Revocation>) {
        let now = Instant::now();
        let mut to_kick: Vec<(u64, String)> = Vec::new();

        for id in self.clients.ids() {
            let Some(client) = self.clients.get(id) else { continue };
            let Some(player) = &client.player else { continue };
            let app_id = match client.state {
                ClientState::Authenticated { app_id } | ClientState::InRoom { app_id, .. } => app_id,
                ClientState::Connected => continue,
            };
            let Some(app) = self.apps.get(app_id) else { continue };
            if let Some(r) = revoked.iter().find(|r| r.matches(&player.id, &app.token)) {
                to_kick.push((id, ban_message(&r.reason)));
            }
        }

        for r in revoked {
            info!("lobby banned {} ({})", r.player, r.app.as_deref().unwrap_or("all apps"));
            self.auth.revoked.add(r, now);
        }

        let mut dh = DisconnectHandler::new(&mut self.udp, &mut self.clients, &mut self.apps);
        for (id, msg) in to_kick {
            info!("kicking banned client {}", id);
            dh.drop_client(id, &msg, "lobby_ban").await;
        }
    }

    /// Handles an event from the UDP layer.
    async fn handle_event(&mut self, event: ServerEvent) {
        match event {
            ServerEvent::ClientConnected { client_id } => {
                self.clients.create(client_id);
            }
            ServerEvent::ClientRemoved { client_id } => {
                // Without this the client would keep its player slot and room forever.
                DisconnectHandler::new(
                    &mut self.udp,
                    &mut self.clients,
                    &mut self.apps,
                ).handle_disconnect(client_id, "bad_packet").await;
            }
            ServerEvent::PacketReceived { client_id, data, channel } => {
                debug!("got packet: {:?}", data);
                self.handle_packet(client_id, data, channel).await;
            }
        }
    }

    /// Handles a packet received from `PaperUDP`.
    /// This checks the state of the client and routes packets based on the state.
    async fn handle_packet(&mut self, from_client_id: u64, data: Vec<u8>, channel: TransferChannel) {
        let Some(client) = self.clients.get(from_client_id) else {
            // This means that the client is not in the list of connected clients.
            // Likely a bug in the client or a malicious client.
            warn!("received a packet from an invalid peer");
            return;
        };

        let Ok(packet) = Packet::from_client_bytes(&data) else {
            warn!("received an invalid packet from {}", from_client_id);
            return;
        };

        if matches!(packet, Packet::Leave) {
            DisconnectHandler::new(
                &mut self.udp,
                &mut self.clients,
                &mut self.apps,
            ).handle_leave(from_client_id).await;
            return;
        }

        match client.state {
            ClientState::Connected => self.handle_unauthenticated_packet(from_client_id, &packet).await,
            ClientState::Authenticated { app_id } => self.handle_authenticated_packet(from_client_id, app_id, &packet).await,
            ClientState::InRoom { app_id, room_id } => self.handle_in_room_packet(from_client_id, app_id, room_id, &packet, &channel).await
        }
    }

    /// Delegates packets to various handlers when the client has yet to authenticate.
    async fn handle_unauthenticated_packet(&mut self, from_client_id: u64, packet: &Packet) {
        match packet {
            Packet::Authenticate { app_id, version } => {
                AuthHandler::new(
                    &mut self.udp,
                    &mut self.auth,
                    &mut self.clients,
                    &mut self.apps,
                    &self.config
                ).authenticate_client(from_client_id, app_id, version).await;
            }
            Packet::AuthenticateTicket { version, ticket } => {
                AuthHandler::new(
                    &mut self.udp,
                    &mut self.auth,
                    &mut self.clients,
                    &mut self.apps,
                    &self.config
                ).authenticate_ticket(from_client_id, ticket, version).await;
            }
            _ => {
                // TODO: should probably alert the client that they need to authenticate first!
                warn!("unexpected packet type from {} in un-authenticated state: {:?}.", from_client_id, packet);
            }
        }
    }

    /// Delegates packets to various handlers when the client is authenticated, but not in a room.
    async fn handle_authenticated_packet(&mut self, from_client_id: u64, client_app_id: u64, packet: &Packet) {
        let (grant, limits) = self.clients.get(from_client_id)
            .map(|c| (c.room_grant.clone(), c.limits.clone()))
            .unwrap_or_default();
        let refusal = match packet {
            Packet::CreateRoom { .. } if !grant.allows_create() => Some("Your ticket does not allow this room"),
            Packet::CreateRoom { is_public, .. } if !limits.allows_hosting(*is_public) => Some(
                if limits.can_host == Some(false) { "Your ticket does not allow hosting" }
                else { "Your ticket does not allow public rooms" }
            ),
            Packet::ReqJoin { room_id, .. } if !grant.allows_join(room_id) => Some("Your ticket does not allow this room"),
            _ => None,
        };
        if let Some(msg) = refusal {
            warn!("client {} tried a room action its ticket does not allow: {:?}", from_client_id, packet);
            RoomHandler::new(&mut self.udp, &mut self.apps, &mut self.clients)
                .send_err(from_client_id, msg).await;
            return;
        }

        let mut rh = RoomHandler::new(
            &mut self.udp,
            &mut self.apps,
            &mut self.clients,
        );

        match packet {
            Packet::CreateRoom { is_public, metadata } =>
                rh.create_room(from_client_id, client_app_id, *is_public, metadata, limits.max_room_size).await,
            Packet::ReqJoin { room_id, metadata } => {
                let now = Instant::now();
                let ip = self.udp.connection_manager.get_by_id(&from_client_id).map(|s| s.addr.ip());
                let joiner = joiner_keys(&self.clients, &mut self.udp, from_client_id);
                let mut rh = RoomHandler::new(
                    &mut self.udp,
                    &mut self.apps,
                    &mut self.clients,
                );

                if ip.is_some_and(|ip| self.join_limiter.is_blocked(ip, now)) {
                    warn!("client {} hit the failed-join limit", from_client_id);
                    rh.send_err(from_client_id, "Too many join attempts, wait a minute").await;
                    self.count_limit_hit(from_client_id, "join_attempts");
                    return;
                }

                let found = rh.recv_join_req(from_client_id, client_app_id, room_id, metadata, &joiner).await;
                if let (false, Some(ip)) = (found, ip) {
                    self.join_limiter.record_failure(ip, now);
                }
            }
            Packet::ReqRooms =>
                rh.send_rooms(from_client_id, client_app_id).await,
            _ => {
                // TODO: should probably alert the client that they are in an unexpected state?
                warn!("unexpected packet type from {} in authenticated state: {:?}.", from_client_id, packet);
            }
        }
    }

    /// Delegates packets to various handlers when the client is in a room.
    async fn handle_in_room_packet(&mut self, from_client_id: u64, client_app_id: u64, client_room_id: u64, packet: &Packet, channel: &TransferChannel) {
        match packet {
            Packet::UpdateRoom { metadata, room_id: _room_id } => {
                RoomHandler::new(
                    &mut self.udp,
                    &mut self.apps,
                    &mut self.clients,
                ).update_room(from_client_id, client_app_id, client_room_id, metadata).await;
            }
            Packet::JoinRes { target_id, allowed, room_id: _room_id } =>
                RoomHandler::new(
                    &mut self.udp,
                    &mut self.apps,
                    &mut self.clients,
                ).recv_join_res(client_app_id, *target_id, client_room_id, allowed).await,
            Packet::BanPeer { peer_id } => {
                DisconnectHandler::new(
                    &mut self.udp,
                    &mut self.clients,
                    &mut self.apps,
                ).ban_peer(from_client_id, client_app_id, client_room_id, *peer_id).await;
            }
            Packet::KickPeer { peer_id } => {
                DisconnectHandler::new(
                    &mut self.udp,
                    &mut self.clients,
                    &mut self.apps,
                ).kick_peer(from_client_id, client_app_id, client_room_id, *peer_id).await;
            }
            Packet::GameData { from_peer, data } => {
                GameDataHandler::new(
                    &mut self.udp,
                    &mut self.apps,
                ).route_game_data(from_client_id, client_app_id, client_room_id, *from_peer, data, channel).await;
            }
            _ => {
                // TODO: should probably alert the client that they are in an unexpected state?
                warn!("unexpected packet type from {} in room state: {:?}.", from_client_id, packet);
            }
        }
    }

    /// Forcefully disconnects all clients from the server.
    /// Should be called when the server shuts down.
    pub async fn cleanup(&mut self) {
        let disconnects = self.clients.ids();
        let mut to_remove: Vec<(u64, u64)> = Vec::new();

        for app in self.apps.iter() {
            for room in app.rooms.iter() {
                to_remove.push((app.id, room.id));
            }
        }

        info!("disconnecting {} peers", disconnects.len());

        let mut dh = DisconnectHandler::new(
            &mut self.udp,
            &mut self.clients,
            &mut self.apps
        );

        for id in disconnects {
            dh.notify_and_disconnect(id, "Relay is shutting down").await;
        }

        let mut rh = RoomHandler::new(
            &mut self.udp,
            &mut self.apps,
            &mut self.clients,
        );

        for (app_id, room_id) in to_remove {
            rh.remove_room(app_id, room_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::TrafficLimits;
    use tokio::net::UdpSocket;

    #[tokio::test]
    async fn a_bad_packet_frees_the_player_slot() {
        let config: Config = toml::from_str("auth_modes = [\"open\"]").unwrap();
        let udp = PaperInterface::new("127.0.0.1:0".parse().unwrap(), TrafficLimits::from_config(&config)).await.unwrap();
        let addr = udp.socket.local_addr().unwrap();
        let mut server = RelayServer::new(udp, config);

        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let id = server.udp.connection_manager.create_session(socket.local_addr().unwrap()).id;
        let app_id = server.apps.create("game".into());
        server.clients.create(id);
        server.clients.get_mut(id).unwrap().state = ClientState::Authenticated { app_id };
        assert_eq!(server.clients.player_count(), 1);

        // A reliable packet cut off before its sequence number.
        socket.send_to(&[2], addr).await.unwrap();
        for event in server.udp.recv_events().await.unwrap() {
            server.handle_event(event).await;
        }

        assert_eq!(server.clients.player_count(), 0);
        assert_eq!(server.apps.get(app_id).unwrap().usage.disconnects["bad_packet"], 1);
    }
}
