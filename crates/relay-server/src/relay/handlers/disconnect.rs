use tracing::{info, warn};
use nodetunnel_protocol::packet::Packet;
use crate::relay::apps::Apps;
use crate::relay::clients::{ClientState, Clients};
use crate::relay::handlers::room::RoomHandler;
use crate::udp::common::{TrafficClass, TransferChannel};
use crate::udp::paper_interface::PaperInterface;

struct DisconnectInfo {
    is_host: bool,
    godot_id: i32,
    other_peers: Vec<u64>,
}

pub struct DisconnectHandler<'a> {
    udp: &'a mut PaperInterface,
    clients: &'a mut Clients,
    apps: &'a mut Apps,
}

impl<'a> DisconnectHandler<'a> {
    pub fn new(
        udp: &'a mut PaperInterface,
        clients: &'a mut Clients,
        apps: &'a mut Apps,
    ) -> Self {
        Self {
            udp,
            clients,
            apps,
        }
    }

    /// Cleans up after a client. `cause` is the label it is counted under.
    pub async fn handle_disconnect(&mut self, client_id: u64, cause: &'static str) {
        let Some(client) = self.clients.remove(client_id) else {
            warn!("unregistered client disconnected");
            return;
        };

        self.count(&client.state, cause);
        if let ClientState::InRoom { app_id, room_id } = client.state {
            self.handle_room_disconnect(client_id, app_id, room_id).await;
        }
    }

    /// Clients that never authenticated are not counted.
    fn count(&mut self, state: &ClientState, cause: &'static str) {
        if let Some(app) = state.app_id().and_then(|id| self.apps.get_mut(id)) {
            app.usage.disconnect(cause);
        }
    }

    pub async fn handle_leave(&mut self, client_id: u64) {
        self.udp.remove_client(&client_id);
        self.handle_disconnect(client_id, "left").await;
    }

    pub async fn kick_peer(&mut self, sender_id: u64, app_id: u64, room_id: u64, peer_id: i32) {
        let Some(room) = self.apps.get_mut(app_id).and_then(|app| app.rooms.get(room_id)) else {
            warn!("{} had invalid room on kick", sender_id);
            return;
        };

        if room.get_host() != sender_id {
            warn!("{} tried to kick a peer without being the host", sender_id);
            return;
        }

        let Some(target) = room.gd_to_client(peer_id) else {
            return;
        };

        if target == sender_id {
            return;
        }

        self.drop_client(target, "Kicked by host", "kicked").await;
    }

    /// Kicks a peer and bans it from the room until the room closes.
    pub async fn ban_peer(&mut self, sender_id: u64, app_id: u64, room_id: u64, peer_id: i32) {
        let target = {
            let Some(room) = self.apps.get_mut(app_id).and_then(|app| app.rooms.get(room_id)) else {
                warn!("{} had invalid room on ban", sender_id);
                return;
            };
            if room.get_host() != sender_id {
                warn!("{} tried to ban a peer without being the host", sender_id);
                return;
            }
            match room.gd_to_client(peer_id) {
                Some(target) if target != sender_id => target,
                _ => return,
            }
        };

        if let Some(key) = super::ban_key(self.clients, self.udp, target) {
            if let Some(room) = self.apps.get_mut(app_id).and_then(|app| app.rooms.get_mut(room_id)) {
                info!("room {} bans {:?}", room.join_code, key);
                room.ban(key);
            }
        }
        self.drop_client(target, "Banned by host", "room_ban").await;
    }

    pub async fn drop_client(&mut self, client_id: u64, reason: &str, cause: &'static str) {
        self.handle_disconnect(client_id, cause).await;
        self.notify_and_disconnect(client_id, reason).await;
    }

    pub async fn notify_and_disconnect(&mut self, client_id: u64, reason: &str) {
        self.send_err(client_id, reason).await;
        self.force_disconnect(client_id).await;
    }

    async fn handle_room_disconnect(&mut self, sender_id: u64, app_id: u64, room_id: u64) {
        let disconnect_info = {
            let Some(app) = self.apps.get_mut(app_id) else {
                warn!("{} had invalid app_id on disconnect", sender_id);
                return;
            };

            let Some(room) = app.rooms.get(room_id) else {
                warn!("{} had invalid room_id on disconnect", sender_id);
                return;
            };

            let Some(godot_id) = room.client_to_gd(sender_id) else {
                warn!("{} not found in their room on disconnect", sender_id);
                return;
            };

            DisconnectInfo {
                is_host: room.get_host() == sender_id,
                godot_id,
                other_peers: room.get_clients()
                    .into_iter()
                    .filter(|&id| id != sender_id)
                    .collect(),
            }
        };

        if disconnect_info.is_host {
            self.handle_host_disconnect(app_id, room_id, disconnect_info.other_peers).await;
        } else {
            self.handle_peer_disconnect(app_id, room_id, sender_id, disconnect_info.godot_id, disconnect_info.other_peers).await;
        }
    }

    async fn handle_host_disconnect(&mut self, app_id: u64, room_id: u64, peers_to_kick: Vec<u64>) {
        info!("host disconnected");
        RoomHandler::new(
            self.udp,
            self.apps,
            self.clients,
        ).remove_room(app_id, room_id);

        for peer_id in peers_to_kick {
            if let Some(peer) = self.clients.remove(peer_id) {
                self.count(&peer.state, "host_left");
            }
            self.notify_and_disconnect(peer_id, "Host left the room").await;
        }
    }

    async fn handle_peer_disconnect(&mut self, app_id: u64, room_id: u64, client_id: u64, peer_godot_id: i32, other_peers: Vec<u64>) {
        info!("peer disconnected");
        if let Some(app) = self.apps.get_mut(app_id) {
            if let Some(room) = app.rooms.get_mut(room_id) {
                room.remove_peer(client_id);
            }
        }

        for peer_id in other_peers {
            self.send_packet(peer_id, &Packet::PeerLeftRoom { peer_id: peer_godot_id }, TransferChannel::Reliable).await;
        }
    }

    pub async fn force_disconnect(&mut self, target_client: u64) {
        self.send_packet(
            target_client,
            &Packet::ForceDisconnect,
            TransferChannel::Reliable
        ).await;
        // Not removed: the session must be able to resend these if they are lost.
        self.udp.close_client(&target_client);
    }

    async fn send_err(&mut self, target_client: u64, msg: &str) {
        self.send_packet(
            target_client,
            &Packet::Error {
                error_code: 401,
                error_message: msg.to_string(),
            },
            TransferChannel::Reliable,
        ).await;
    }

    async fn send_packet(&mut self, target_client: u64, packet: &Packet, channel: TransferChannel) {
        match self.udp.send(
            target_client,
            packet.to_bytes(),
            channel,
            TrafficClass::Control,
        ).await {
            Ok(_) => {},
            Err(e) => warn!("failed to send packet: {}", e)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use crate::limits::TrafficLimits;
    use super::*;

    const HOST: u64 = 1;
    const PEER: u64 = 2;
    const OTHER: u64 = 3;
    const HOST_GD: i32 = 1;
    const PEER_GD: i32 = 2;
    const OTHER_GD: i32 = 3;

    struct Fixture {
        udp: PaperInterface,
        clients: Clients,
        apps: Apps,
        app_id: u64,
        room_id: u64,
    }

    impl Fixture {
        async fn new() -> Self {
            let udp = PaperInterface::new("127.0.0.1:0".parse().unwrap(), TrafficLimits {
                client_bytes_per_sec: 65536,
                global_bytes_per_sec: 2_000_000,
                daily_bytes: 5_000_000_000,
                daily_control_bytes: 250_000_000,
                interval: Duration::from_millis(250),
                max_session_bytes: 2_000_000_000,
                max_session_duration: Duration::from_secs(60),
            }).await.unwrap();

            let mut apps = Apps::new();
            let mut clients = Clients::new();
            let app_id = apps.create("app".to_string());
            let room = apps.get_mut(app_id).unwrap().rooms.create(HOST, false, String::new());
            let room_id = room.id;

            for id in [HOST, PEER, OTHER] {
                room.add_peer(id);
                clients.create(id);
                clients.get_mut(id).unwrap().state = ClientState::InRoom { app_id, room_id };
            }

            Self { udp, clients, apps, app_id, room_id }
        }

        fn handler(&mut self) -> DisconnectHandler<'_> {
            DisconnectHandler::new(&mut self.udp, &mut self.clients, &mut self.apps)
        }

        fn room_exists(&mut self) -> bool {
            let room_id = self.room_id;
            self.apps.get_mut(self.app_id).unwrap().rooms.get(room_id).is_some()
        }

        fn gd_in_room(&mut self, godot_id: i32) -> bool {
            let room_id = self.room_id;
            self.apps.get_mut(self.app_id).unwrap().rooms.get(room_id).unwrap()
                .gd_to_client(godot_id).is_some()
        }
    }

    #[tokio::test]
    async fn the_host_can_kick_a_peer() {
        let mut f = Fixture::new().await;
        let (app_id, room_id) = (f.app_id, f.room_id);

        f.handler().kick_peer(HOST, app_id, room_id, PEER_GD).await;

        assert!(!f.gd_in_room(PEER_GD));
        assert!(f.clients.get(PEER).is_none());
        assert!(f.gd_in_room(OTHER_GD));
    }

    #[tokio::test]
    async fn a_banned_peer_is_kicked_and_cannot_rejoin() {
        let mut f = Fixture::new().await;
        let (app_id, room_id) = (f.app_id, f.room_id);
        f.clients.get_mut(PEER).unwrap().player = Some(crate::relay::clients::Player {
            issuer: "lobby".into(),
            id: "device:peer".into(),
            trust: nodetunnel_ticket::Trust::Anonymous,
        });

        f.handler().ban_peer(HOST, app_id, room_id, PEER_GD).await;

        assert!(!f.gd_in_room(PEER_GD));
        let room = f.apps.get(app_id).unwrap().rooms.get(room_id).unwrap();
        assert!(room.is_banned(&[crate::relay::rooms::BanKey::Player("device:peer".into())]));
    }

    #[tokio::test]
    async fn a_non_host_cannot_ban() {
        let mut f = Fixture::new().await;
        let (app_id, room_id) = (f.app_id, f.room_id);

        f.handler().ban_peer(PEER, app_id, room_id, OTHER_GD).await;

        assert!(f.gd_in_room(OTHER_GD));
    }

    #[tokio::test]
    async fn disconnects_are_counted_by_cause() {
        let mut f = Fixture::new().await;
        let (app_id, room_id) = (f.app_id, f.room_id);

        f.handler().kick_peer(HOST, app_id, room_id, PEER_GD).await;
        f.handler().handle_leave(HOST).await;

        let counts = &f.apps.get(app_id).unwrap().usage.disconnects;
        assert_eq!(counts.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>(), [("host_left", 1), ("kicked", 1), ("left", 1)]);
    }

    #[tokio::test]
    async fn a_non_host_cannot_kick() {
        let mut f = Fixture::new().await;
        let (app_id, room_id) = (f.app_id, f.room_id);

        f.handler().kick_peer(PEER, app_id, room_id, OTHER_GD).await;

        assert!(f.gd_in_room(OTHER_GD));
        assert!(f.clients.get(OTHER).is_some());
    }

    mod lost_packets {
        use super::*;
        use paperudp::channel::{Channel, DecodeResult};
        use paperudp::packet::PacketType;
        use tokio::net::UdpSocket;

        /// A client on a real socket, holding the session with its ID.
        struct Peer {
            socket: UdpSocket,
            channel: Channel,
        }

        impl Peer {
            fn datagrams(&self) -> Vec<Vec<u8>> {
                let mut buf = [0; 2048];
                std::iter::from_fn(|| self.socket.try_recv(&mut buf).ok().map(|n| buf[..n].to_vec())).collect()
            }

            /// Takes `datagram` like the client would, acking it.
            async fn receive(&mut self, datagram: &[u8], relay: std::net::SocketAddr) -> Vec<Packet> {
                let DecodeResult::Reliable { payload, ack_packet, .. } = self.channel.decode(datagram) else {
                    panic!("expected a reliable packet");
                };
                if let Some(ack) = ack_packet {
                    self.socket.send_to(&ack, relay).await.unwrap();
                }
                payload.iter().map(|p| Packet::from_server_bytes(p).unwrap()).collect()
            }
        }

        /// The fixture, with real sessions for its three clients.
        async fn fixture() -> (Fixture, Vec<Peer>) {
            let mut f = Fixture::new().await;
            let mut peers = vec![];
            for id in [HOST, PEER, OTHER] {
                let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
                let session = f.udp.connection_manager.create_session(socket.local_addr().unwrap());
                assert_eq!(session.id, id);
                peers.push(Peer { socket, channel: Channel::new() });
            }
            (f, peers)
        }

        /// Lets the relay take what it was sent. Acks raise no events.
        async fn pump(f: &mut Fixture) -> Vec<crate::udp::common::ServerEvent> {
            let mut events = vec![];
            while let Ok(more) = tokio::time::timeout(Duration::from_millis(50), f.udp.recv_events()).await {
                events.extend(more.unwrap());
            }
            events
        }

        async fn resend(f: &mut Fixture) {
            tokio::time::sleep(Duration::from_millis(20)).await;
            f.udp.do_resends(Duration::from_millis(10)).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        #[tokio::test]
        async fn a_lost_force_disconnect_is_resent_until_acked() {
            let (mut f, mut peers) = fixture().await;
            let (app_id, room_id) = (f.app_id, f.room_id);
            let relay = f.udp.socket.local_addr().unwrap();

            f.handler().kick_peer(HOST, app_id, room_id, PEER_GD).await;
            tokio::time::sleep(Duration::from_millis(10)).await;

            // The client and its room seat are gone right away.
            assert!(f.clients.get(PEER).is_none());
            assert!(!f.gd_in_room(PEER_GD));

            // The error arrives, the force disconnect after it is lost.
            let peer = &mut peers[1];
            let sent = peer.datagrams();
            assert_eq!(sent.len(), 2);
            let first = peer.receive(&sent[0], relay).await;
            assert!(matches!(&first[..], [Packet::Error { error_code: 401, .. }]), "{first:?}");
            pump(&mut f).await;

            resend(&mut f).await;
            let resent = peers[1].datagrams();
            assert_eq!(resent.len(), 1, "only what was not acked");
            let packets = peers[1].receive(&resent[0], relay).await;
            assert!(matches!(packets[..], [Packet::ForceDisconnect]), "{packets:?}");
            assert!(f.udp.connection_manager.get_by_id(&PEER).is_some());

            // Acked, so the session goes.
            pump(&mut f).await;
            resend(&mut f).await;
            resend(&mut f).await;
            assert!(peers[1].datagrams().is_empty());
            assert!(f.udp.connection_manager.get_by_id(&PEER).is_none());
        }

        #[tokio::test]
        async fn a_closing_session_takes_nothing_new() {
            let (mut f, mut peers) = fixture().await;
            let (app_id, room_id) = (f.app_id, f.room_id);
            let relay = f.udp.socket.local_addr().unwrap();

            f.handler().kick_peer(HOST, app_id, room_id, PEER_GD).await;
            tokio::time::sleep(Duration::from_millis(10)).await;
            let peer = &mut peers[1];
            peer.datagrams();

            // Trying to come back from the same address is ignored, not answered.
            let auth = Packet::Authenticate { app_id: "app".into(), version: "1".into() };
            let datagram = peer.channel.encode(&auth.to_bytes(), PacketType::ReliableOrdered);
            peer.socket.send_to(&datagram, relay).await.unwrap();
            assert!(pump(&mut f).await.is_empty());
            assert!(f.clients.get(PEER).is_none());
            assert!(peers[1].datagrams().is_empty(), "not even acked");

            // Nothing new goes out on it either.
            let sent = f.udp.send(PEER, Packet::ForceDisconnect.to_bytes(), TransferChannel::Reliable, TrafficClass::Control).await;
            assert_eq!(sent.unwrap(), 0);
        }
    }

    #[tokio::test]
    async fn the_host_cannot_kick_itself() {
        let mut f = Fixture::new().await;
        let (app_id, room_id) = (f.app_id, f.room_id);

        f.handler().kick_peer(HOST, app_id, room_id, HOST_GD).await;

        assert!(f.room_exists());
        assert!(f.clients.get(HOST).is_some());
    }
}
