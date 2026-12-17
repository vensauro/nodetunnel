use std::net::SocketAddr;
use std::time::Instant;
use tracing::{debug, info, warn};
use crate::config::auth::AuthSettings;
use crate::config::loader::Config;
use nodetunnel_protocol::packet::Packet;
use nodetunnel_protocol::secure::{self, DirectKey, Hello, SecureSession};
use nodetunnel_ticket::{RelayKey, Ticket};
use crate::relay::apps::Apps;
use crate::relay::clients::{ClientState, Clients, Player};
use crate::relay::handlers::disconnect::DisconnectHandler;
use crate::relay::replay::ReplayCache;
use crate::relay::revocations::Revocations;
use crate::relay::server::ban_message;
use crate::relay::whitelist::{is_valid_app_id, Decision, RemoteResult, Whitelist};
use crate::udp::common::{TrafficClass, TransferChannel};
use crate::udp::paper_interface::PaperInterface;

// Counts authenticated clients, so random traffic cannot fill the slots.
const MAX_PLAYERS: usize = 100;
/// How far a DIRECT's clock may be from the relay's. Also how long it is
/// remembered, so a copy is refused.
const DIRECT_CLOCK_SKEW_SECS: i64 = 300;

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

// Error messages quote client input and must fit the client's MAX_STRING_LEN.
// 64 chars of up to 4 bytes each always fits in 256 bytes.
const MAX_ERROR_MESSAGE_CHARS: usize = 64;

fn client_safe_error(msg: &str) -> String {
    msg.chars().take(MAX_ERROR_MESSAGE_CHARS).collect()
}

/// Everything the relay keeps to decide who may connect.
pub struct AuthState {
    pub settings: AuthSettings,
    /// Opens the session keys in tickets. New on every start.
    pub relay_key: RelayKey,
    /// Opens the session keys in DIRECT hellos. From `encryption_key_file`.
    pub direct_key: Option<DirectKey>,
    pub whitelist: Whitelist,
    pub replay: ReplayCache,
    /// The same for DIRECT hellos, apart: anyone can make those with the
    /// public key, and a flood of them must not lock out lobby tickets.
    pub direct_replay: ReplayCache,
    /// `BANNED_IPS`: refused before any other check.
    pub banned_ips: Vec<ipnet::IpNet>,
    /// Players the lobby banned, from heartbeat replies.
    pub revoked: Revocations,
}

/// Why a hello got no session.
struct Refusal {
    /// Empty if unknown.
    app: String,
    /// What it is counted under.
    label: &'static str,
    /// `secure::REFUSED_*`, sent to the client.
    reason: u8,
}

impl Refusal {
    fn new(app: &str, label: &'static str, reason: u8) -> Self {
        Self { app: app.to_string(), label, reason }
    }
}

pub struct AuthHandler<'a> {
    udp: &'a mut PaperInterface,
    auth: &'a mut AuthState,

    clients: &'a mut Clients,
    apps: &'a mut Apps,
    config: &'a Config,
}

impl<'a> AuthHandler<'a> {
    pub fn new(udp: &'a mut PaperInterface,
               auth: &'a mut AuthState,
               clients: &'a mut Clients,
               apps: &'a mut Apps,
               config: &'a Config
    ) -> Self {
        Self {
            udp,
            auth,
            clients,
            apps,
            config
        }
    }

    /// Checks what every auth packet has in common. Returns `false` if the
    /// client was rejected or is still waiting on an earlier attempt.
    async fn precheck(&mut self, sender_id: u64, app: &str, version: &str) -> bool {
        match self.clients.get(sender_id) {
            Some(client) if client.auth_pending => return false,
            Some(_) => {}
            None => {
                warn!("attempted to authenticate a missing client {}", sender_id);
                return false;
            }
        }

        let ip = self.udp.connection_manager.get_by_id(&sender_id).map(|s| s.addr.ip());
        if ip.is_some_and(|ip| self.auth.banned_ips.iter().any(|net| net.contains(&ip))) {
            info!("rejecting {}: banned IP", sender_id);
            self.reject(sender_id, app, "banned", "Banned").await;
            return false;
        }

        if !self.is_version_allowed(version) {
            let msg = format!("Version {version} is not allowed.");
            self.reject(sender_id, app, "version", &msg).await;
            return false;
        }

        if self.clients.player_count() >= MAX_PLAYERS {
            warn!("rejecting {}: already at the {} player cap", sender_id, MAX_PLAYERS);
            self.reject(sender_id, app, "full", "Server is full").await;
            return false;
        }

        true
    }

    /// `AUTHENTICATE { app_id }`, accepted in `open` and `app_id` modes.
    pub async fn authenticate_client(&mut self, sender_id: u64, app_token: &str, version: &str) {
        let modes = self.auth.settings.modes;
        if !modes.accepts_app_id() {
            self.reject(sender_id, app_token, "ticket_required", "This relay requires a ticket").await;
            return;
        }

        if !self.precheck(sender_id, app_token, version).await {
            return;
        }

        if modes.open {
            if is_valid_app_id(app_token) {
                self.accept(sender_id, app_token).await;
            } else {
                self.reject_app(sender_id, app_token).await;
            }
            return;
        }

        match self.auth.whitelist.check(sender_id, app_token, Instant::now()) {
            Decision::Allowed => self.accept(sender_id, app_token).await,
            Decision::Denied => self.reject_app(sender_id, app_token).await,
            Decision::Busy => {
                warn!("rejecting {}: too many app checks in flight", sender_id);
                self.reject(sender_id, app_token, "busy", "Server busy, try again").await;
            }
            Decision::Pending => {
                if let Some(client) = self.clients.get_mut(sender_id) {
                    client.auth_pending = true;
                }
            }
        }
    }

    /// Opens an encrypted session if the hello has a good ticket and proves the
    /// client knows its session key. `AUTHENTICATE_TICKET` follows inside it,
    /// so the remaining checks can answer over the encrypted connection.
    pub async fn handle_hello(&mut self, addr: SocketAddr, datagram: &[u8]) {
        let Some(hello) = Hello::parse(datagram) else { return };
        let existing = self.udp.connection_manager.get_by_addr(addr)
            .map(|s| (s.id, s.secure.is_some(), s.is_closing()));
        // Opened by an earlier copy of this hello, still in use, or closing. The
        // client sends again, and that one goes to the session or finds it gone.
        if matches!(existing, Some((_, true, _))) {
            return;
        }

        let checked = if hello.direct {
            self.check_direct(&hello, datagram).map(|(session, packet)| (None, session, packet))
        } else {
            self.check_hello(&hello, datagram).map(|(ticket, session, packet)| (Some(ticket), session, packet))
        };
        match checked {
            Ok((ticket, session, packet)) => {
                // Anyone can fake an unencrypted session, so it doesn't block this one.
                if let Some((old, _, closing)) = existing {
                    self.udp.remove_client(&old);
                    // A closing session's client is already gone.
                    if !closing {
                        DisconnectHandler::new(self.udp, self.clients, self.apps)
                            .handle_disconnect(old, "replaced").await;
                    }
                }
                let id = self.udp.accept_hello(addr, session, &packet).await;
                self.clients.create(id);
                if let Some(client) = self.clients.get_mut(id) {
                    client.hello_ticket = ticket;
                }
            }
            Err(Refusal { app, label, reason }) => {
                debug!("refusing an encrypted connection from {}: {}", addr, label);
                self.apps.usage_mut(&app).reject(label);
                self.udp.refuse_hello(addr, &hello.random, reason).await;
            }
        }
    }

    /// A DIRECT: the session key sealed to this relay's long-term key. The
    /// client authenticates inside it as usual (`AUTHENTICATE { app_id }`).
    fn check_direct(&mut self, hello: &Hello<'_>, datagram: &[u8]) -> Result<(SecureSession, Vec<u8>), Refusal> {
        let Some(direct_key) = &self.auth.direct_key else {
            return Err(Refusal::new("", "direct_unsupported", secure::REFUSED_NO_KEY));
        };
        let invalid = || Refusal::new("", "direct_invalid", secure::REFUSED_DIRECT_INVALID);
        let (key, sent_at) = direct_key.open(hello.ticket, &hello.random).ok_or_else(invalid)?;
        let now = unix_now();
        if (now - sent_at).abs() > DIRECT_CLOCK_SKEW_SECS {
            return Err(Refusal::new("", "direct_clock", secure::REFUSED_DIRECT_INVALID));
        }
        let (session, packet) = SecureSession::accept(&key, hello, datagram).ok_or_else(invalid)?;
        if self.clients.player_count() >= MAX_PLAYERS || self.udp.connection_manager.is_full() {
            return Err(Refusal::new("", "full", secure::REFUSED_FULL));
        }
        // A copied DIRECT would start a second session with the same keys and
        // counters. Each is accepted once while its clock is within reach.
        let id = format!("direct:{}", secure::base64url_encode(&hello.random));
        if !self.auth.direct_replay.first_use(&id, sent_at + DIRECT_CLOCK_SKEW_SECS) {
            return Err(Refusal::new("", "direct_reused", secure::REFUSED_DIRECT_INVALID));
        }
        Ok((session, packet))
    }

    fn check_hello(&mut self, hello: &Hello<'_>, datagram: &[u8]) -> Result<(Ticket, SecureSession, Vec<u8>), Refusal> {
        let Some(verifier) = &self.auth.settings.verifier else {
            return Err(Refusal::new("", "ticket_unsupported", secure::REFUSED_NO_TICKETS));
        };
        let invalid = || Refusal::new("", "ticket_invalid", secure::REFUSED_INVALID);
        let ticket = verifier.verify(hello.ticket).map_err(|_| invalid())?;
        let key = self.auth.relay_key.session_key(&ticket).map_err(|_| invalid())?;
        let (session, packet) = SecureSession::accept(&key, hello, datagram).ok_or_else(invalid)?;

        self.apps.get_or_create(&ticket.app);
        // Before the ticket is used up, so the client can retry with it.
        if self.clients.player_count() >= MAX_PLAYERS || self.udp.connection_manager.is_full() {
            return Err(Refusal::new(&ticket.app, "full", secure::REFUSED_FULL));
        }
        // Must come before the session exists: see `SecureSession::accept`.
        if !self.auth.replay.first_use(&ticket.id, ticket.expires_at) {
            return Err(Refusal::new(&ticket.app, "ticket_reused", secure::REFUSED_USED));
        }
        Ok((ticket, session, packet))
    }

    /// `AUTHENTICATE_TICKET { ticket }`, accepted in `ticket` mode.
    /// The signature, expiry and audience are checked offline. On an encrypted
    /// connection the ticket came with the hello and the one here is empty.
    pub async fn authenticate_ticket(&mut self, sender_id: u64, ticket: &[u8], version: &str) {
        let Some(verifier) = &self.auth.settings.verifier else {
            self.reject(sender_id, "", "ticket_unsupported", "This relay does not accept tickets").await;
            return;
        };

        let from_hello = self.clients.get(sender_id).and_then(|c| c.hello_ticket.clone());
        let encrypted = from_hello.is_some();

        let ticket = match from_hello.map_or_else(|| verifier.verify(ticket), Ok) {
            Ok(ticket) => ticket,
            Err(e) => {
                info!("rejecting ticket from {}: {}", sender_id, e);
                self.reject(sender_id, "", "ticket_invalid", &format!("Invalid ticket: {e}")).await;
                return;
            }
        };

        // The issuer vouches for the app, so rejections from here on count for it.
        self.apps.get_or_create(&ticket.app);

        // Someone reading the network could have copied it before its owner's
        // packet arrived. Encrypted, it is useless without the session key.
        if ticket.sealed_key.is_some() && !encrypted {
            self.reject(sender_id, &ticket.app, "unencrypted", "Pass the lobby's session_key to connect_with_ticket").await;
            return;
        }

        if !self.precheck(sender_id, &ticket.app, version).await {
            return;
        }

        if let Some(r) = self.auth.revoked.find(&ticket.player, &ticket.app) {
            let msg = ban_message(&r.reason);
            info!("rejecting {}: {} is banned", sender_id, ticket.player);
            self.reject(sender_id, &ticket.app, "banned", &msg).await;
            return;
        }

        // Only after the other checks, so a client rejected for being over
        // the cap can retry with the same ticket.
        if !encrypted && !self.auth.replay.first_use(&ticket.id, ticket.expires_at) {
            warn!("rejecting {}: ticket {} was already used", sender_id, ticket.id);
            self.reject(sender_id, &ticket.app, "ticket_reused", "Ticket was already used").await;
            return;
        }

        if let Some(client) = self.clients.get_mut(sender_id) {
            client.player = Some(Player {
                issuer: ticket.issuer.clone(),
                id: ticket.player.clone(),
                trust: ticket.trust,
            });
            client.room_grant = ticket.room.clone();
            client.limits = ticket.limits.clone();
        }
        if let Some(rate) = ticket.limits.bandwidth_bytes_per_sec {
            self.udp.connection_manager.set_client_rate(sender_id, rate);
        }
        info!(
            "client {} is {} ({:?}, issuer {})",
            sender_id, ticket.player, ticket.trust, ticket.issuer
        );
        self.accept(sender_id, &ticket.app).await;
    }

    /// Finishes the authentications that were waiting on a remote app check.
    pub async fn complete_remote_check(&mut self, result: &RemoteResult) {
        for client_id in self.auth.whitelist.complete(result, Instant::now()) {
            let Some(client) = self.clients.get_mut(client_id) else {
                continue; // disconnected while waiting
            };
            if !client.auth_pending || !matches!(client.state, ClientState::Connected) {
                continue;
            }
            client.auth_pending = false;

            if !result.allowed {
                self.reject_app(client_id, &result.app).await;
            } else if self.clients.player_count() >= MAX_PLAYERS {
                self.reject(client_id, &result.app, "full", "Server is full").await;
            } else {
                self.accept(client_id, &result.app).await;
            }
        }
    }

    async fn accept(&mut self, sender_id: u64, app_token: &str) {
        let Some(client) = self.clients.get_mut(sender_id) else {
            warn!("attempted to authenticate a missing client {}", sender_id);
            return;
        };

        let app_id = self.apps.get_or_create(app_token);

        client.state = ClientState::Authenticated { app_id };
        info!("client {} authenticated for app {}", sender_id, app_token);
        self.send_packet(sender_id, &Packet::ClientAuthenticated, TransferChannel::Reliable, ).await;
    }

    async fn reject_app(&mut self, sender_id: u64, app_token: &str) {
        let msg = format!("App token {app_token} is not allowed.");
        self.reject(sender_id, app_token, "app_not_allowed", &msg).await;
    }

    /// `reason` is the label the rejection is counted under.
    async fn reject(&mut self, sender_id: u64, app: &str, reason: &'static str, msg: &str) {
        self.apps.usage_mut(app).reject(reason);
        self.send_err(sender_id, msg).await;
        self.force_disconnect(sender_id).await;
    }

    fn is_version_allowed(&self, version: &str) -> bool {
        let versions = &self.config.allowed_versions;
        versions.contains(&version.to_string())
    }

    async fn send_packet(&mut self, target: u64, packet: &Packet, channel: TransferChannel) {
        if let Err(e) = self.udp.send(target, packet.to_bytes(), channel, TrafficClass::Control).await {
            warn!("failed to send packet: {}", e);
        }
    }

    async fn send_err(&mut self, target: u64, msg: &str) {
        let msg = client_safe_error(msg);

        self.send_packet(
            target,
            &Packet::Error {
                error_code: 401,
                error_message: msg,
            },
            TransferChannel::Reliable,
        )
            .await;
    }

    async fn force_disconnect(&mut self, target: u64) {
        self.send_packet(target, &Packet::ForceDisconnect, TransferChannel::Reliable)
            .await;
        // Kept until the client acks, in case these are lost.
        self.udp.close_client(&target);
        // No disconnect event fires for a closed session, so clean up here.
        self.clients.remove(target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodetunnel_protocol::serialize::{push_string, read_string, MAX_STRING_LEN};

    fn survives_the_client(msg: &str) -> bool {
        let mut buf = Vec::new();
        push_string(&mut buf, &client_safe_error(msg));
        read_string(&buf).is_ok()
    }

    #[test]
    fn untruncated_messages_would_overflow_the_client_cap() {
        let token = "a".repeat(MAX_STRING_LEN);
        let raw = format!("App token {token} is not allowed.");

        let mut buf = Vec::new();
        push_string(&mut buf, &raw);
        assert!(read_string(&buf).is_err(), "the untruncated message should not fit");
    }

    #[test]
    fn truncated_messages_reach_the_client() {
        let token = "a".repeat(MAX_STRING_LEN);
        assert!(survives_the_client(&format!("App token {token} is not allowed.")));

        let version = "9".repeat(MAX_STRING_LEN);
        assert!(survives_the_client(&format!("Version {version} is not allowed.")));
    }

    #[test]
    fn multibyte_input_cannot_overflow_the_cap() {
        let token = "\u{1F600}".repeat(MAX_STRING_LEN);
        let truncated = client_safe_error(&format!("App token {token} is not allowed."));

        assert!(truncated.len() <= MAX_STRING_LEN, "{} bytes", truncated.len());
        assert!(survives_the_client(&format!("App token {token} is not allowed.")));
    }

    #[test]
    fn short_messages_are_left_alone() {
        assert_eq!(client_safe_error("Server is full"), "Server is full");
    }
}
