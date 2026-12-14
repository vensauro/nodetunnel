use std::time::{Duration, Instant};
use tracing::{debug, warn};
use nodetunnel_protocol::packet::Packet;
use crate::relay::apps::Apps;
use crate::relay::clients::Clients;
use crate::udp::common::{TrafficClass, TransferChannel};
use crate::udp::paper_interface::PaperInterface;

/// Voice frames a client may send per second. 50 is normal (20 ms frames);
/// the rest absorbs bursts after a stall.
pub const MAX_VOICE_PACKETS_PER_SEC: u32 = 60;

/// Counts a client's voice packets in one-second windows.
#[derive(Debug, Clone, Default)]
pub struct VoiceRate {
    window_start: Option<Instant>,
    count: u32,
}

impl VoiceRate {
    /// Counts one packet; false if it is over the limit.
    pub fn allow(&mut self, now: Instant) -> bool {
        match self.window_start {
            Some(start) if now.duration_since(start) < Duration::from_secs(1) => {}
            _ => {
                self.window_start = Some(now);
                self.count = 0;
            }
        }
        self.count += 1;
        self.count <= MAX_VOICE_PACKETS_PER_SEC
    }
}

pub struct VoiceHandler<'a> {
    udp: &'a mut PaperInterface,
    apps: &'a mut Apps,
    clients: &'a mut Clients,
}

impl<'a> VoiceHandler<'a> {
    pub fn new(udp: &'a mut PaperInterface, apps: &'a mut Apps, clients: &'a mut Clients) -> Self {
        Self { udp, apps, clients }
    }

    /// Sends a client's voice frame to everyone else in its room, stamped
    /// with its peer ID. The relay never decodes it.
    pub async fn route_voice(&mut self, sender_id: u64, app_id: u64, room_id: u64, seq: u16, flags: u8, opus: &[u8]) {
        let Some(client) = self.clients.get_mut(sender_id) else { return };
        if !client.voice_rate.allow(Instant::now()) {
            debug!("dropping voice from {}: over {} packets/s", sender_id, MAX_VOICE_PACKETS_PER_SEC);
            return;
        }

        let Some(room) = self.apps.get(app_id).and_then(|a| a.rooms.get(room_id)) else {
            warn!("{} sent voice from a room that doesn't exist", sender_id);
            return;
        };
        let Some(speaker) = room.client_to_gd(sender_id) else {
            warn!("{} not found in their own room", sender_id);
            return;
        };
        let listeners: Vec<u64> = room.get_clients().into_iter().filter(|&c| c != sender_id).collect();
        if listeners.is_empty() {
            return;
        }

        let bytes = Packet::VoiceForward { speaker, seq, flags, opus: opus.to_vec() }.to_bytes();
        let mut sent = 0u64;
        for listener in listeners {
            match self.udp.send(listener, bytes.clone(), TransferChannel::Unreliable, TrafficClass::Gameplay).await {
                Ok(n) => sent += n,
                Err(e) => warn!("failed to forward voice to {}: {}", listener, e),
            }
        }
        if let Some(app) = self.apps.get_mut(app_id) {
            app.usage.bytes = app.usage.bytes.saturating_add(sent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_limit_per_second_then_resets() {
        let mut rate = VoiceRate::default();
        let t = Instant::now();
        assert!((0..MAX_VOICE_PACKETS_PER_SEC).all(|_| rate.allow(t)));
        assert!(!rate.allow(t + Duration::from_millis(500)));
        assert!(rate.allow(t + Duration::from_millis(1001)));
    }
}
