use std::net::{SocketAddr, ToSocketAddrs};
use std::str::FromStr;
use std::time::{Duration, Instant};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use godot::builtin::{Array, Callable, GString, PackedByteArray, VarDictionary, Variant};
use godot::prelude::{godot_api, GodotClass};
use godot::classes::{IMultiplayerPeerExtension, MultiplayerPeerExtension};
use godot::classes::multiplayer_peer::{ConnectionStatus, TransferMode};
use godot::global::{godot_error, godot_warn, Error};
use godot::meta::ToGodot;
use godot::obj::{Base, WithUserSignals};
use nodetunnel_protocol::secure::{DirectPublicKey, SessionKey};
use nodetunnel_protocol::serialize::{MAX_STRING_LEN, MAX_TICKET_LEN};
use crate::peer_voice::{PeerVoice, VoiceSettings};
use nodetunnel_voice::{GateConfig, TransmitMode};
use crate::relay_client::client::RelayClient;
use crate::relay_client::events::RelayEvent;
use crate::transport::client::{ClientTransport, Encryption};
use crate::transport::common::Channel;

struct GamePacket {
    from_peer: i32,
    data: Vec<u8>,
    transfer_mode: TransferMode,
}

/// A MultiplayerPeer implementation from NodeTunnel that allows connecting to the relay,
/// hosting and joining rooms by code. No port forwarding.
///
/// Connect, then host or join, then set the peer. The host is peer 1.
/// Text you pass in (codes, metadata) must be 256 bytes or less.
///
/// ```gdscript
/// var peer := NodeTunnelPeer.new()
/// peer.authenticated.connect(func(): peer.host_room(true, "My Game"))
/// peer.room_connected.connect(func(): multiplayer.multiplayer_peer = peer)
/// peer.connect_to_relay("relay.example.com:8080", "my-app-id")
/// ```
/// What the client proves to the relay when it connects.
enum Credential {
    AppId { app_id: String, relay_key: Option<DirectPublicKey> },
    Ticket { ticket: Vec<u8>, session_key: Option<SessionKey> },
}

#[derive(GodotClass)]
#[class(tool, base=MultiplayerPeerExtension)]
pub(crate) struct NodeTunnelPeer {
    /// Code of the client's current room, or empty if in no room. Share it so others can join.
    #[var]
    room_id: GString,
    /// A callable called when a player attempts joining the room.
    /// The player will be refused to join if it returns false. Only the host uses it.
    ///
    /// ```gdscript
    /// peer.join_validation = func(metadata: String) -> bool:
    ///     return metadata == "correct-password"
    /// ```
    #[var]
    join_validation: Callable,
    /// Sends this player's microphone to everyone in the room while in one.
    /// Play other players with [NodeTunnelVoiceSpeaker] or
    /// [NodeTunnelVoiceSpeaker3D]. Needs [code]audio/driver/enable_input[/code].
    #[var]
    voice_enabled: bool,
    /// Sends a 440 Hz tone instead of the microphone, for testing.
    #[var]
    voice_test_tone: bool,
    /// Opus bitrate for voice, in bits per second.
    #[var]
    voice_bitrate: i32,
    /// When the microphone is sent: [constant VOICE_ALWAYS],
    /// [constant VOICE_ACTIVITY] (while the player speaks, the default) or
    /// [constant VOICE_MANUAL] (while [member voice_transmit] is on, for push
    /// to talk).
    #[var]
    voice_mode: i32,
    /// In [constant VOICE_MANUAL] mode, sends while true. Set it from your
    /// push-to-talk key:
    /// [codeblock]
    /// peer.voice_transmit = Input.is_action_pressed("talk")
    /// [/codeblock]
    /// Sending goes on for 200 ms after it turns off, so the last word isn't cut.
    #[var]
    voice_transmit: bool,
    /// In [constant VOICE_ACTIVITY] mode, the quietest microphone level that
    /// counts as speech (RMS, 0 to 1; [code]input_level[/code] in
    /// [method get_voice_stats] is on the same scale). Speech must also stand
    /// out from the background noise, which is measured all the time.
    #[var]
    voice_activity_threshold: f32,

    credential: Credential,
    unique_id: i32,
    connection_status: ConnectionStatus,
    target_peer: i32,
    transfer_mode: TransferMode,
    incoming_packets: Vec<GamePacket>,
    departed_peers: Vec<i32>,
    relay_client: RelayClient,
    outgoing_queue: Vec<(i32, Vec<u8>, Channel)>,
    last_poll_time: Option<Instant>,
    voice: PeerVoice,
    base: Base<MultiplayerPeerExtension>
}

#[godot_api]
impl NodeTunnelPeer {
    /// Emitted when the peer successfully connects to relay. Now host or join a room.
    #[signal]
    fn authenticated();

    /// Emitted when something goes wrong, with [param error_message] describing the error.
    #[signal]
    fn error(error_message: String);

    /// Emitted when the client successfully connects to a room.
    /// Set [code]multiplayer.multiplayer_peer[/code] now.
    #[signal]
    fn room_connected();

    /// Emitted when the client is forcibly disconnected from relay.
    #[signal]
    fn forced_disconnect();

    /// Emitted when [param peer_id] starts talking. Also emitted for this
    /// player, with its own ID, when its microphone starts being sent.
    #[signal]
    fn peer_started_talking(peer_id: i64);

    /// Emitted when [param peer_id] stops talking.
    #[signal]
    fn peer_stopped_talking(peer_id: i64);

    /// Sends the microphone all the time (Opus still skips plain silence).
    #[constant]
    const VOICE_ALWAYS: i32 = 0;
    /// Sends while the player speaks.
    #[constant]
    const VOICE_ACTIVITY: i32 = 1;
    /// Sends while [member voice_transmit] is true.
    #[constant]
    const VOICE_MANUAL: i32 = 2;

    /// Emitted after the rooms requested are received.
    /// Each entry in [param rooms] has an [code]id[/code] and [code]metadata[/code].
    #[signal]
    fn rooms_received(rooms: Array<Variant>);

    /// Attempts to connect the client to relay using the [param relay_address]
    /// ([code]"host:port"[/code]) and [param app_id] provided.
    /// Call this first. See [signal NodeTunnelPeer.authenticated].
    ///
    /// Pass the relay's public [param relay_key] (logged by a relay that has
    /// [code]ENCRYPTION_KEY_FILE[/code]) to encrypt the connection, so nobody on
    /// the network can read or change the game's traffic or voice. Get it from
    /// whoever runs the relay, with its address. Empty: not encrypted.
    #[func]
    fn connect_to_relay(&mut self, relay_address: String, app_id: String, #[opt(default="")] relay_key: GString) -> Error {
        if !Self::fits("app_id", &app_id) {
            return Error::from(Error::ERR_INVALID_PARAMETER);
        }
        let relay_key = match relay_key.to_string().trim() {
            "" => None,
            text => match DirectPublicKey::parse(text) {
                Some(key) => Some(key),
                None => {
                    godot_error!("[NodeTunnel] relay_key is not valid; pass it exactly as the relay logged it");
                    return Error::from(Error::ERR_INVALID_PARAMETER);
                }
            },
        };

        self.connect(&relay_address, Credential::AppId { app_id, relay_key })
    }

    /// Connects to a relay that requires tickets, using a [param ticket] from
    /// your lobby (a [code]v4.public.…[/code] string). A ticket names the relay
    /// it is for and works once, so get a fresh one for each connection.
    /// Pass the [param session_key] that came with the ticket to encrypt the
    /// connection. Relays refuse such a ticket without it. Leave it empty if the
    /// lobby gave none.
    /// See [signal NodeTunnelPeer.authenticated].
    #[func]
    fn connect_with_ticket(
        &mut self,
        relay_address: String,
        ticket: String,
        #[opt(default="")] session_key: GString,
    ) -> Error {
        let ticket = ticket.trim().as_bytes().to_vec();
        if ticket.is_empty() || ticket.len() > MAX_TICKET_LEN {
            godot_error!("[NodeTunnel] ticket is {} bytes; it must be 1 to {}", ticket.len(), MAX_TICKET_LEN);
            return Error::from(Error::ERR_INVALID_PARAMETER);
        }

        let session_key = session_key.to_string();
        let session_key = match session_key.trim() {
            "" => None,
            key => match URL_SAFE_NO_PAD.decode(key).ok().and_then(|k| SessionKey::try_from(k).ok()) {
                Some(key) => Some(key),
                // Never fall back to an unencrypted connection.
                None => {
                    godot_error!("[NodeTunnel] session_key is not valid; pass it exactly as the lobby returned it");
                    return Error::from(Error::ERR_INVALID_PARAMETER);
                }
            },
        };

        self.connect(&relay_address, Credential::Ticket { ticket, session_key })
    }

    fn connect(&mut self, relay_address: &str, credential: Credential) -> Error {
        self.credential = credential;

        let socket_addr = match relay_address.to_socket_addrs() {
            Ok(mut addrs) => match addrs.next() {
                Some(a) => a,
                None => {
                    godot_error!("[NodeTunnel] DNS lookup returned no addresses: {}", relay_address);
                    return Error::from(Error::ERR_CANT_CONNECT);
                }
            },
            Err(e) => {
                godot_error!(
                "[NodeTunnel] Failed to resolve relay address {}: {}",
                relay_address,
                e
            );
                return Error::from(Error::ERR_CANT_CONNECT);
            }
        };

        let encryption = match &self.credential {
            Credential::Ticket { ticket, session_key: Some(key) } => Some(Encryption::ticket(ticket.clone(), key)),
            Credential::AppId { relay_key: Some(key), .. } => match Encryption::direct(key) {
                Some(e) => Some(e),
                None => return Error::from(Error::ERR_INVALID_PARAMETER),
            },
            _ => None,
        };
        let transport = match ClientTransport::new(socket_addr, encryption) {
            Ok(t) => t,
            Err(e) => {
                godot_error!("[NodeTunnel] Failed to create transport: {}", e);
                return Error::from(
                    Error::ERR_CANT_CREATE
                )
            }
        };

        self.relay_client.connect(transport);
        self.connection_status = ConnectionStatus::CONNECTING;

        Error::OK
    }

    /// Creates a room, with its [param metadata] and whether it's [param public] specified.
    /// See [signal NodeTunnelPeer.room_connected], then share [member NodeTunnelPeer.room_id].
    #[func]
    fn host_room(&mut self, public: bool, metadata: String) -> Error {
        if !Self::fits("metadata", &metadata) {
            return Error::from(Error::ERR_INVALID_PARAMETER);
        }

        match self.relay_client.req_create_room(public, metadata) {
            Ok(_) => Error::OK,
            Err(e) => {
                godot_error!("[NodeTunnel] Failed to create room: {}", e);
                Error::from(Error::ERR_CANT_CREATE)
            }
        }
    }

    /// Requests a list of all public rooms. See [signal NodeTunnelPeer.rooms_received].
    #[func]
    fn get_rooms(&mut self) -> Error {
        match self.relay_client.req_rooms() {
            Ok(_) => {

                Error::OK
            }
            Err(e) => {
                godot_error!("[NodeTunnel] Failed to get rooms: {}", e);
                Error::from(Error::ERR_CANT_CREATE)
            }
        }
    }

    /// Attempts to join a room using [param host_id] as the room code and [param metadata] as
    /// join metadata, which is passed to the host's [member NodeTunnelPeer.join_validation].
    /// See [signal NodeTunnelPeer.room_connected]. The host can refuse you.
    #[func]
    fn join_room(
        &mut self,
        host_id: String,
        #[opt(default="")] metadata: GString,
    ) -> Error {
        let metadata = metadata.to_string();

        if !Self::fits("host_id", &host_id) || !Self::fits("metadata", &metadata) {
            return Error::from(Error::ERR_INVALID_PARAMETER);
        }

        match self.relay_client.req_join_room(host_id, metadata) {
            Ok(_) => Error::OK,
            Err(e) => {
                godot_error!("[NodeTunnel] Failed to join room: {}", e);
                Error::from(Error::ERR_CANT_CREATE)
            }
        }
    }

    /// Updates the room with [param metadata]. Only the host can call this.
    #[func]
    fn update_room(&mut self, metadata: String) -> Error {
        if !Self::fits("metadata", &metadata) {
            return Error::from(Error::ERR_INVALID_PARAMETER);
        }

        match self.relay_client.req_update_room(&self.room_id.to_string(), &metadata) {
            Ok(_) => Error::OK,
            Err(e) => {
                godot_error!("[NodeTunnel] Failed to update room: {}", e);
                Error::from(Error::ERR_CANT_CREATE)
            }
        }
    }

    /// Kicks peer [param peer_id] and refuses it in this room until the room
    /// closes. The relay recognizes it by player ID when it connected with a
    /// ticket, otherwise by IP address. Only the host can call this.
    #[func]
    fn ban_peer(&mut self, peer_id: i32) -> Error {
        if !self.is_server() {
            godot_error!("[NodeTunnel] Only the host can ban a peer");
            return Error::from(Error::ERR_UNAUTHORIZED);
        }
        if peer_id == 1 {
            return Error::from(Error::ERR_INVALID_PARAMETER);
        }

        match self.relay_client.ban_peer(peer_id) {
            Ok(_) => Error::OK,
            Err(e) => {
                godot_error!("[NodeTunnel] Failed to ban peer {}: {}", peer_id, e);
                Error::from(Error::ERR_CANT_CREATE)
            }
        }
    }

    /// True while [param peer_id] is talking: their voice packets are
    /// arriving. With this player's own ID, true while its microphone is sent.
    /// See [signal peer_started_talking].
    #[func]
    pub(crate) fn is_peer_talking(&self, peer_id: i32) -> bool {
        self.voice.is_talking(peer_id)
    }

    /// Voice counters: what this player sent ([code]sent[/code],
    /// [code]gated[/code], [code]skipped_silent[/code], [code]kbps[/code],
    /// [code]transmitting[/code], [code]input_level[/code],
    /// [code]noise_floor[/code])
    /// and, under [code]speakers[/code], each other player's jitter buffer
    /// ([code]received[/code], [code]played[/code], [code]fec[/code],
    /// [code]concealed[/code], [code]late[/code], [code]buffered_ms[/code]…).
    #[func]
    fn get_voice_stats(&self) -> VarDictionary {
        self.voice.stats()
    }

    // The relay drops any packet holding a string over MAX_STRING_LEN, so reject it here
    // instead of letting the send look like it worked.
    fn fits(field: &str, value: &str) -> bool {
        if value.len() > MAX_STRING_LEN {
            godot_error!(
                "[NodeTunnel] {} is {} bytes, over the {} byte limit",
                field,
                value.len(),
                MAX_STRING_LEN
            );
            return false;
        }
        true
    }

    fn handle_relay_event(&mut self, event: RelayEvent) {
        match event {
            RelayEvent::ConnectedToServer => {
                let sent = match &self.credential {
                    Credential::AppId { app_id, .. } => self.relay_client.req_auth(app_id.clone()),
                    Credential::Ticket { session_key: Some(_), .. } => self.relay_client.req_auth_ticket(vec![]),
                    Credential::Ticket { ticket, .. } => self.relay_client.req_auth_ticket(ticket.clone()),
                };
                match sent {
                    Err(e) => {
                        godot_error!("[NodeTunnel] Failed to authenticate: {}", e);
                        self.signals().error().emit(e.to_string());
                    }
                    _ => {}
                }
            },
            RelayEvent::Authenticated => {
                self.signals().authenticated().emit();
            }
            RelayEvent::RoomsReceived { rooms } => {
                let mut room_array = Array::new();

                for room in rooms {
                    let mut room_dict = VarDictionary::new();
                    room_dict.set("id", room.join_code.clone());
                    room_dict.set("metadata", room.metadata.clone());

                    room_array.push(&room_dict.to_variant());
                }

                self.signals().rooms_received().emit(
                    &room_array
                )
            }
            RelayEvent::RoomJoined { room_id, peer_id } => {
                self.connection_status = ConnectionStatus::CONNECTED;
                self.unique_id = peer_id;
                self.room_id = room_id.to_godot();

                if !self.is_server() {
                    self.signals().peer_connected().emit(1);
                }

                self.signals().room_connected().emit();
            },
            RelayEvent::PeerJoinAttempt { client_id, metadata } => {
                if self.is_server() {
                    let mut allowed = true;

                    if self.join_validation.is_valid() {
                        allowed = self.join_validation.call(&[metadata.to_variant()]).booleanize()
                    }

                    if let Err(e) = self.relay_client.send_join_response(
                        self.room_id.to_string(),
                        client_id,
                        allowed
                    ) {
                        godot_error!("[NodeTunnel] Failed to answer join request: {}", e);
                    }
                }
            }
            RelayEvent::PeerJoinedRoom { peer_id } => {
                if self.is_server() {
                    self.signals().peer_connected().emit(peer_id as i64);
                }
            },
            RelayEvent::PeerLeftRoom { peer_id } => {
                self.voice.peer_left(peer_id);
                self.departed_peers.push(peer_id);
            },
            RelayEvent::GameDataReceived { channel, from_peer, data } => {
                let transfer_mode = match channel {
                    Channel::Reliable => TransferMode::RELIABLE,
                    Channel::Unreliable => TransferMode::UNRELIABLE,
                };

                self.incoming_packets.push(GamePacket {
                    transfer_mode,
                    from_peer,
                    data
                });
            },
            RelayEvent::VoiceReceived { speaker, seq, opus } => {
                if self.connection_status == ConnectionStatus::CONNECTED {
                    self.voice.receive(speaker, seq, &opus);
                }
            }
            RelayEvent::ForceDisconnect => {
                if self.connection_status != ConnectionStatus::DISCONNECTED {
                    godot_warn!("[NodeTunnel] Client was forcibly disconnected from relay");
                    self.close();
                    self.signals().forced_disconnect().emit();
                }
            },
            RelayEvent::Error { error_code, error_message } => {
                godot_error!("[NodeTunnel] Relay error {}: {}", error_code, error_message);
                self.signals().error().emit(error_message);
            }
        }
    }
}

#[godot_api]
impl IMultiplayerPeerExtension for NodeTunnelPeer {
    fn init(base: Base<Self::Base>) -> Self {
        Self {
            credential: Credential::AppId { app_id: String::new(), relay_key: None },
            room_id: "".to_godot(),
            join_validation: Callable::invalid(),
            unique_id: 0,
            connection_status: ConnectionStatus::DISCONNECTED,
            target_peer: 0,
            transfer_mode: TransferMode::UNRELIABLE,
            incoming_packets: vec![],
            departed_peers: vec![],
            relay_client: RelayClient::new(),
            outgoing_queue: vec![],
            last_poll_time: None,
            voice_enabled: false,
            voice_test_tone: false,
            voice_bitrate: 24_000,
            voice_mode: Self::VOICE_ACTIVITY,
            voice_transmit: false,
            voice_activity_threshold: GateConfig::default().threshold,
            voice: PeerVoice::default(),
            base,
        }
    }

    fn get_available_packet_count(&self) -> i32 {
        let count = self.incoming_packets.len() as i32;
        count
    }

    fn get_max_packet_size(&self) -> i32 {
        1 << 24
    }

    fn get_packet_script(&mut self) -> PackedByteArray {
        if !self.incoming_packets.is_empty() {
            let packet = self.incoming_packets.remove(0);
            PackedByteArray::from(packet.data.as_slice())
        } else {
            PackedByteArray::new()
        }
    }

    fn put_packet_script(&mut self, p_buffer: PackedByteArray) -> Error {
        let data: Vec<u8> = p_buffer.to_vec();

        let channel = match self.transfer_mode {
            TransferMode::RELIABLE => {
                Channel::Reliable
            },
            _ => Channel::Unreliable,
        };

        self.outgoing_queue.push((self.target_peer, data, channel));

        Error::OK
    }

    fn get_packet_channel(&self) -> i32 {
        0
    }

    fn get_packet_mode(&self) -> TransferMode {
        self.incoming_packets.first()
            .map(|p| p.transfer_mode)
            .unwrap_or(TransferMode::UNRELIABLE)
    }

    fn set_transfer_channel(&mut self, p_channel: i32) {
        if p_channel != 0 {
            godot_warn!("[NodeTunnel] Set to invalid channel: {}", p_channel);
        }
    }

    fn get_transfer_channel(&self) -> i32 {
        0
    }

    fn set_transfer_mode(&mut self, p_mode: TransferMode) {
        self.transfer_mode = p_mode;
    }

    fn get_transfer_mode(&self) -> TransferMode {
        self.transfer_mode
    }

    fn set_target_peer(&mut self, p_peer: i32) {
        self.target_peer = p_peer;
    }

    fn get_packet_peer(&self) -> i32 {
        self.incoming_packets.first()
            .map(|p| p.from_peer)
            .unwrap_or(0)
    }

    fn is_server(&self) -> bool {
        self.unique_id == 1
    }

    fn poll(&mut self) {
        if !self.relay_client.is_connected() {
            return;
        }

        for peer_id in std::mem::take(&mut self.departed_peers) {
            self.signals().peer_disconnected().emit(peer_id as i64);
        }

        let now = Instant::now();
        let delta = match self.last_poll_time {
            Some(last) => now.duration_since(last),
            None => Duration::ZERO,
        };
        self.last_poll_time = Some(now);

        match self.relay_client.update(delta) {
            Ok(events) => {
                for event in events {
                    self.handle_relay_event(event)
                }
            },
            Err(e) => {
                godot_error!("[NodeTunnel] Relay error: {}", e);
            }
        }

        for (peer, data, channel) in self.outgoing_queue.drain(..) {
            match self.relay_client.send_game_data(peer, data, channel) {
                Ok(_) => {},
                Err(e) => {
                    godot_error!("[NodeTunnel] Failed to send game data: {}", e);
                }
            }
        }

        let settings = VoiceSettings {
            enabled: self.voice_enabled,
            test_tone: self.voice_test_tone,
            bitrate: self.voice_bitrate,
            mode: match self.voice_mode {
                Self::VOICE_ALWAYS => TransmitMode::Always,
                Self::VOICE_MANUAL => TransmitMode::Manual,
                _ => TransmitMode::Activity,
            },
            transmit: self.voice_transmit,
            activity_threshold: self.voice_activity_threshold,
        };
        let in_room = self.connection_status == ConnectionStatus::CONNECTED;
        self.voice.update(&settings, in_room, self.unique_id, &mut self.relay_client);
        self.emit_talking_changes();
    }


    fn close(&mut self) {
        if self.connection_status == ConnectionStatus::DISCONNECTED || !self.relay_client.is_connected() {
            godot_warn!("[NodeTunnel] Attempted to close connection while disconnected");
            return;
        }

        for (peer, data, channel) in self.outgoing_queue.drain(..) {
            if let Err(e) = self.relay_client.send_game_data(peer, data, channel) {
                godot_error!("[NodeTunnel] Failed to send game data: {}", e);
            }
        }

        self.voice.clear();
        self.emit_talking_changes();
        self.relay_client.disconnect();
        self.incoming_packets.clear();
        self.departed_peers.clear();
        self.unique_id = 0;
        self.connection_status = ConnectionStatus::DISCONNECTED;
    }

    fn disconnect_peer(&mut self, p_peer: i32, _p_force: bool) {
        if !self.is_server() {
            godot_error!("[NodeTunnel] Only the host can disconnect a peer");
            return;
        }

        if let Err(e) = self.relay_client.kick_peer(p_peer) {
            godot_error!("[NodeTunnel] Failed to disconnect peer {}: {}", p_peer, e);
        }
    }

    fn get_unique_id(&self) -> i32 {
        self.unique_id
    }

    fn is_server_relay_supported(&self) -> bool {
        true
    }

    fn get_connection_status(&self) -> ConnectionStatus {
        self.connection_status
    }
}

impl NodeTunnelPeer {
    fn emit_talking_changes(&mut self) {
        for (id, talking) in self.voice.take_talking_changes() {
            if talking {
                self.signals().peer_started_talking().emit(id as i64);
            } else {
                self.signals().peer_stopped_talking().emit(id as i64);
            }
        }
    }

    /// Decodes the next 20 ms of [param peer_id]'s voice. False while they're quiet.
    pub(crate) fn pull_voice(&mut self, peer_id: i32, out: &mut Vec<f32>) -> bool {
        self.voice.pull(peer_id, out)
    }

    pub(crate) fn voice_receiver_stats(&self, peer_id: i32) -> VarDictionary {
        self.voice.receiver_stats(peer_id)
    }
}
