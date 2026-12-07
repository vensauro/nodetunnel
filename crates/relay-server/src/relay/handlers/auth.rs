use std::time::Instant;
use tracing::{info, warn};
use crate::config::loader::Config;
use nodetunnel_protocol::packet::Packet;
use crate::relay::apps::Apps;
use crate::relay::clients::{ClientState, Clients};
use crate::relay::whitelist::{Decision, RemoteResult, Whitelist};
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

pub struct AuthHandler<'a> {
    udp: &'a mut PaperInterface,
    whitelist: &'a mut Whitelist,

    clients: &'a mut Clients,
    apps: &'a mut Apps,
    config: &'a Config,
}

impl<'a> AuthHandler<'a> {
    pub fn new(udp: &'a mut PaperInterface,
               whitelist: &'a mut Whitelist,
               clients: &'a mut Clients,
               apps: &'a mut Apps,
               config: &'a Config
    ) -> Self {
        Self {
            udp,
            whitelist,
            clients,
            apps,
            config
        }
    }

    pub async fn authenticate_client(&mut self, sender_id: u64, app_token: &str, version: &str) {
        match self.clients.get(sender_id) {
            Some(client) if client.auth_pending => return,
            Some(_) => {}
            None => {
                warn!("attempted to authenticate a missing client {}", sender_id);
                return;
            }
        }

        if !self.is_version_allowed(version) {
            let msg = format!("Version {version} is not allowed.");
            self.reject(sender_id, &msg).await;
            return;
        }

        if self.clients.player_count() >= MAX_PLAYERS {
            warn!("rejecting {}: already at the {} player cap", sender_id, MAX_PLAYERS);
            self.reject(sender_id, "Server is full").await;
            return;
        }

        match self.whitelist.check(sender_id, app_token, Instant::now()) {
            Decision::Allowed => self.accept(sender_id, app_token).await,
            Decision::Denied => self.reject_app(sender_id, app_token).await,
            Decision::Busy => {
                warn!("rejecting {}: too many app checks in flight", sender_id);
                self.reject(sender_id, "Server busy, try again").await;
            }
            Decision::Pending => {
                if let Some(client) = self.clients.get_mut(sender_id) {
                    client.auth_pending = true;
                }
            }
        }
    }

    /// Finishes the authentications that were waiting on a remote app check.
    pub async fn complete_remote_check(&mut self, result: &RemoteResult) {
        for client_id in self.whitelist.complete(result, Instant::now()) {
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
                self.reject(client_id, "Server is full").await;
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

        let app_id = match self.apps.get_by_token(app_token) {
            Some(app) => app.id,
            None => self.apps.create(app_token.to_string())
        };

        client.state = ClientState::Authenticated { app_id };
        info!("client {} authenticated for app {}", sender_id, app_token);
        self.send_packet(sender_id, &Packet::ClientAuthenticated, TransferChannel::Reliable, ).await;
    }

    async fn reject_app(&mut self, sender_id: u64, app_token: &str) {
        let msg = format!("App token {app_token} is not allowed.");
        self.reject(sender_id, &msg).await;
    }

    async fn reject(&mut self, sender_id: u64, msg: &str) {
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
