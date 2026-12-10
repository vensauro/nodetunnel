use std::time::Instant;
use tracing::{info, warn};
use crate::config::auth::AuthSettings;
use crate::config::loader::Config;
use nodetunnel_protocol::packet::Packet;
use crate::relay::apps::Apps;
use crate::relay::clients::{ClientState, Clients, Player};
use crate::relay::replay::ReplayCache;
use crate::relay::revocations::Revocations;
use crate::relay::server::ban_message;
use crate::relay::whitelist::{is_valid_app_id, Decision, RemoteResult, Whitelist};
use crate::udp::common::{TrafficClass, TransferChannel};
use crate::udp::paper_interface::PaperInterface;

// Counts authenticated clients, so random traffic cannot fill the slots.
const MAX_PLAYERS: usize = 100;

// Error messages quote client input and must fit the client's MAX_STRING_LEN.
// 64 chars of up to 4 bytes each always fits in 256 bytes.
const MAX_ERROR_MESSAGE_CHARS: usize = 64;

fn client_safe_error(msg: &str) -> String {
    msg.chars().take(MAX_ERROR_MESSAGE_CHARS).collect()
}

/// Everything the relay keeps to decide who may connect.
pub struct AuthState {
    pub settings: AuthSettings,
    pub whitelist: Whitelist,
    pub replay: ReplayCache,
    /// `BANNED_IPS`: refused before any other check.
    pub banned_ips: Vec<ipnet::IpNet>,
    /// Players the lobby banned, from heartbeat replies.
    pub revoked: Revocations,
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

    /// `AUTHENTICATE_TICKET { ticket }`, accepted in `ticket` mode.
    /// The signature, expiry and audience are checked offline.
    pub async fn authenticate_ticket(&mut self, sender_id: u64, ticket: &[u8], version: &str) {
        let Some(verifier) = &self.auth.settings.verifier else {
            self.reject(sender_id, "", "ticket_unsupported", "This relay does not accept tickets").await;
            return;
        };

        let ticket = match verifier.verify(ticket) {
            Ok(ticket) => ticket,
            Err(e) => {
                info!("rejecting ticket from {}: {}", sender_id, e);
                self.reject(sender_id, "", "ticket_invalid", &format!("Invalid ticket: {e}")).await;
                return;
            }
        };

        // The issuer vouches for the app, so rejections from here on count for it.
        self.apps.get_or_create(&ticket.app);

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
        if !self.auth.replay.first_use(&ticket.id, ticket.expires_at) {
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
        self.udp.remove_client(&target);
        // No disconnect event fires for a removed session, so clean up here.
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
