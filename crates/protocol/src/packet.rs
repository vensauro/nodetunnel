use crate::ids::*;
use crate::error::ProtocolError;
use crate::serialize::{push_bytes, read_bytes, MAX_TICKET_LEN, MAX_VOICE_BYTES, push_bool, push_i32, push_string, push_u64, push_vec_room_info, read_bool, read_i32, read_string, read_u64, read_vec_room_info};

#[derive(Debug, Clone)]
pub struct RoomInfo {
    pub join_code: String,
    pub metadata: String,
}

#[derive(Debug, Clone)]
pub enum Packet {
    Authenticate { app_id: String, version: String },
    AuthenticateTicket { version: String, ticket: Vec<u8> },
    ClientAuthenticated,
    CreateRoom { is_public: bool, metadata: String },
    ReqRooms,
    GetRooms { rooms: Vec<RoomInfo> },
    UpdateRoom { room_id: String, metadata: String },
    ReqJoin { room_id: String, metadata: String },
    JoinRes { target_id: u64, room_id: String, allowed: bool },
    ConnectedToRoom { room_id: String, peer_id: i32 },
    PeerJoinAttempt { target_id: u64, metadata: String },
    PeerJoinedRoom { peer_id: i32 },
    PeerLeftRoom { peer_id: i32 },
    GameData { from_peer: i32, data: Vec<u8> },
    ForceDisconnect,
    Error { error_code: i32, error_message: String },
    Leave,
    KickPeer { peer_id: i32 },
    /// Kick, and refuse this player in this room until it closes. Host only.
    BanPeer { peer_id: i32 },
    /// One 20 ms Opus frame. `seq` counts frames, including silent ones the
    /// sender skipped, so receivers can tell a gap from a loss.
    /// `flags` is reserved (0).
    VoiceFrame { seq: u16, flags: u8, opus: Vec<u8> },
    /// A `VoiceFrame` from `speaker`, stamped by the relay.
    VoiceForward { speaker: i32, seq: u16, flags: u8, opus: Vec<u8> },
}

/// Reads `seq`, `flags` and the Opus payload that ends a voice packet.
fn read_voice(bytes: &[u8]) -> Result<(u16, u8, Vec<u8>), ProtocolError> {
    if bytes.len() < 3 {
        return Err(ProtocolError::NotEnoughBytes(format!("for a voice header (have {})", bytes.len())));
    }
    let seq = u16::from_be_bytes([bytes[0], bytes[1]]);
    let opus = &bytes[3..];
    if opus.is_empty() {
        return Err(ProtocolError::NotEnoughBytes("for an Opus frame (have 0)".into()));
    }
    if opus.len() > MAX_VOICE_BYTES {
        return Err(ProtocolError::TooLong { len: opus.len(), max: MAX_VOICE_BYTES });
    }
    Ok((seq, bytes[2], opus.to_vec()))
}

fn push_voice(buf: &mut Vec<u8>, seq: u16, flags: u8, opus: &[u8]) {
    buf.extend(seq.to_be_bytes());
    buf.push(flags);
    buf.extend(opus);
}

impl Packet {
    // Used by the server. GAME_DATA goes both ways. Server-only packets are rejected here.
    pub fn from_client_bytes(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let Some(&packet_id) = bytes.first() else {
            return Err(ProtocolError::EmptyPacket);
        };

        match packet_id {
            AUTHENTICATE | AUTHENTICATE_TICKET | CREATE_ROOM | JOIN_ROOM | GAME_DATA | REQ_ROOMS
            | UPDATE_ROOM | JOIN_RES | LEAVE | KICK_PEER | BAN_PEER | VOICE_FRAME => Self::from_bytes(bytes),

            CLIENT_AUTHENTICATED | CONNECTED_TO_ROOM | PEER_JOINED | PEER_LEFT
            | FORCE_DISCONNECT | ERROR_PACKET | GET_ROOMS | PEER_JOIN_ATTEMPT | VOICE_FORWARD => {
                Err(ProtocolError::UnexpectedDirection(packet_id))
            }

            _ => Err(ProtocolError::UnknownPacketType(packet_id)),
        }
    }

    // Used by the client. GAME_DATA goes both ways. Client-only packets are rejected here.
    pub fn from_server_bytes(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let Some(&packet_id) = bytes.first() else {
            return Err(ProtocolError::EmptyPacket);
        };

        match packet_id {
            CLIENT_AUTHENTICATED | CONNECTED_TO_ROOM | PEER_JOINED | PEER_LEFT
            | FORCE_DISCONNECT | ERROR_PACKET | GET_ROOMS | PEER_JOIN_ATTEMPT
            | GAME_DATA | VOICE_FORWARD => Self::from_bytes(bytes),

            AUTHENTICATE | AUTHENTICATE_TICKET | CREATE_ROOM | JOIN_ROOM | REQ_ROOMS | UPDATE_ROOM
            | JOIN_RES | LEAVE | KICK_PEER | BAN_PEER | VOICE_FRAME => Err(ProtocolError::UnexpectedDirection(packet_id)),

            _ => Err(ProtocolError::UnknownPacketType(packet_id)),
        }
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.is_empty() {
            return Err(ProtocolError::EmptyPacket);
        }

        let packet_id = bytes[0];
        let rest = &bytes[1..];

        Ok(match packet_id {
            AUTHENTICATE => {
                let (app_id, r) = read_string(rest)?;
                let (version, _) = read_string(r)?;
                Packet::Authenticate { app_id, version }
            }

            AUTHENTICATE_TICKET => {
                let (version, r) = read_string(rest)?;
                let (ticket, _) = read_bytes(r, MAX_TICKET_LEN)?;
                Packet::AuthenticateTicket { version, ticket }
            }

            CLIENT_AUTHENTICATED => Packet::ClientAuthenticated,

            CREATE_ROOM => {
                let (is_public, r) = read_bool(rest)?;
                let metadata = match read_string(r) {
                    Ok((name, _)) => {
                        name
                    }
                    Err(_) => {
                        String::new()
                    }
                };

                Packet::CreateRoom { is_public, metadata }
            },

            JOIN_ROOM => {
                let (room_id, r) = read_string(rest)?;
                let (metadata, _) = read_string(r)?;
                Packet::ReqJoin { room_id, metadata }
            }

            CONNECTED_TO_ROOM => {
                let (room_id, r) = read_string(rest)?;
                let (peer_id, _) = read_i32(r)?;
                Packet::ConnectedToRoom { room_id, peer_id }
            }

            PEER_JOIN_ATTEMPT => {
                let (target_id, r) = read_u64(rest)?;
                let (metadata, _) = read_string(r)?;
                Packet::PeerJoinAttempt { target_id, metadata }
            }

            PEER_JOINED => {
                let (peer_id, _) = read_i32(rest)?;
                Packet::PeerJoinedRoom { peer_id }
            }

            PEER_LEFT => {
                let (peer_id, _) = read_i32(rest)?;
                Packet::PeerLeftRoom { peer_id }
            }

            GAME_DATA => {
                let (peer_id, r) = read_i32(rest)?;
                Packet::GameData { from_peer: peer_id, data: r.to_vec() }
            }

            FORCE_DISCONNECT => Packet::ForceDisconnect,

            ERROR_PACKET => {
                let (error_code, r) = read_i32(rest)?;
                let (error_message, _) = read_string(r)?;
                Packet::Error { error_code, error_message }
            }

            REQ_ROOMS => Packet::ReqRooms,

            GET_ROOMS => {
                let (rooms, _) = read_vec_room_info(rest)?;
                Packet::GetRooms { rooms }
            }

            UPDATE_ROOM => {
                let (room_id, r) = read_string(rest)?;
                let (metadata, _) = read_string(r)?;
                Packet::UpdateRoom { room_id, metadata }
            }

            JOIN_RES => {
                let (target_id, r) = read_u64(rest)?;
                let (room_id, r) = read_string(r)?;
                let (allowed, _) = read_bool(r)?;
                Packet::JoinRes { target_id, room_id, allowed }
            }

            LEAVE => Packet::Leave,

            KICK_PEER => {
                let (peer_id, _) = read_i32(rest)?;
                Packet::KickPeer { peer_id }
            }

            BAN_PEER => {
                let (peer_id, _) = read_i32(rest)?;
                Packet::BanPeer { peer_id }
            }

            VOICE_FRAME => {
                let (seq, flags, opus) = read_voice(rest)?;
                Packet::VoiceFrame { seq, flags, opus }
            }

            VOICE_FORWARD => {
                let (speaker, r) = read_i32(rest)?;
                let (seq, flags, opus) = read_voice(r)?;
                Packet::VoiceForward { speaker, seq, flags, opus }
            }

            _ => return Err(ProtocolError::UnknownPacketType(packet_id))
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();

        match self {
            Packet::Authenticate { app_id, version } => {
                buf.push(AUTHENTICATE);
                push_string(&mut buf, app_id);
                push_string(&mut buf, version);
            }

            Packet::AuthenticateTicket { version, ticket } => {
                buf.push(AUTHENTICATE_TICKET);
                push_string(&mut buf, version);
                push_bytes(&mut buf, ticket);
            }

            Packet::ClientAuthenticated => {
                buf.push(CLIENT_AUTHENTICATED);
            }

            Packet::CreateRoom { is_public, metadata } => {
                buf.push(CREATE_ROOM);
                push_bool(&mut buf, *is_public);
                push_string(&mut buf, metadata);
            }

            Packet::ReqRooms => {
                buf.push(REQ_ROOMS);
            }

            Packet::GetRooms { rooms } => {
                buf.push(GET_ROOMS);
                push_vec_room_info(&mut buf, rooms);
            }

            Packet::UpdateRoom { room_id, metadata } => {
                buf.push(UPDATE_ROOM);
                push_string(&mut buf, room_id);
                push_string(&mut buf, metadata);
            }

            Packet::ReqJoin { room_id, metadata } => {
                buf.push(JOIN_ROOM);
                push_string(&mut buf, room_id);
                push_string(&mut buf, metadata);
            }

            Packet::JoinRes { target_id, room_id, allowed } => {
                buf.push(JOIN_RES);
                push_u64(&mut buf, *target_id);
                push_string(&mut buf, room_id);
                push_bool(&mut buf, *allowed);
            }

            Packet::ConnectedToRoom { room_id, peer_id } => {
                buf.push(CONNECTED_TO_ROOM);
                push_string(&mut buf, room_id);
                push_i32(&mut buf, *peer_id);
            }

            Packet::PeerJoinAttempt { target_id, metadata } => {
                buf.push(PEER_JOIN_ATTEMPT);
                push_u64(&mut buf, *target_id);
                push_string(&mut buf, metadata);
            }

            Packet::PeerJoinedRoom { peer_id } => {
                buf.push(PEER_JOINED);
                push_i32(&mut buf, *peer_id);
            }

            Packet::PeerLeftRoom { peer_id } => {
                buf.push(PEER_LEFT);
                push_i32(&mut buf, *peer_id);
            }

            Packet::GameData { from_peer: peer_id, data } => {
                buf.push(GAME_DATA);
                push_i32(&mut buf, *peer_id);
                buf.extend(data);
            }

            Packet::ForceDisconnect => {
                buf.push(FORCE_DISCONNECT);
            }

            Packet::Error { error_code, error_message } => {
                buf.push(ERROR_PACKET);
                push_i32(&mut buf, *error_code);
                push_string(&mut buf, error_message);
            }

            Packet::Leave => {
                buf.push(LEAVE);
            }

            Packet::KickPeer { peer_id } => {
                buf.push(KICK_PEER);
                push_i32(&mut buf, *peer_id);
            }

            Packet::BanPeer { peer_id } => {
                buf.push(BAN_PEER);
                push_i32(&mut buf, *peer_id);
            }

            Packet::VoiceFrame { seq, flags, opus } => {
                buf.push(VOICE_FRAME);
                push_voice(&mut buf, *seq, *flags, opus);
            }

            Packet::VoiceForward { speaker, seq, flags, opus } => {
                buf.push(VOICE_FORWARD);
                push_i32(&mut buf, *speaker);
                push_voice(&mut buf, *seq, *flags, opus);
            }
        }

        buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_join_request() {
        let packet = Packet::ReqJoin { room_id: "ABCDE".into(), metadata: "{}".into() };
        let Packet::ReqJoin { room_id, metadata } = Packet::from_bytes(&packet.to_bytes()).unwrap() else {
            panic!("wrong packet type");
        };
        assert_eq!(room_id, "ABCDE");
        assert_eq!(metadata, "{}");
    }

    #[test]
    fn round_trip_ticket() {
        let ticket = vec![b'v'; 400];
        let bytes = Packet::AuthenticateTicket { version: "1.0".into(), ticket: ticket.clone() }.to_bytes();
        let Packet::AuthenticateTicket { version, ticket: got } = Packet::from_client_bytes(&bytes).unwrap() else {
            panic!("wrong packet type");
        };
        assert_eq!(version, "1.0");
        assert_eq!(got, ticket);
    }

    #[test]
    fn ban_peer_is_client_to_server() {
        let bytes = Packet::BanPeer { peer_id: 3 }.to_bytes();
        assert!(matches!(Packet::from_client_bytes(&bytes), Ok(Packet::BanPeer { peer_id: 3 })));
        assert!(matches!(Packet::from_server_bytes(&bytes), Err(ProtocolError::UnexpectedDirection(_))));
    }

    #[test]
    fn oversized_ticket_is_rejected() {
        let bytes = Packet::AuthenticateTicket { version: "1.0".into(), ticket: vec![0; MAX_TICKET_LEN + 1] }.to_bytes();
        assert!(matches!(Packet::from_client_bytes(&bytes), Err(ProtocolError::TooLong { .. })));
    }

    #[test]
    fn game_data_is_accepted_in_both_directions() {
        let bytes = Packet::GameData { from_peer: 2, data: vec![1, 2, 3] }.to_bytes();
        assert!(Packet::from_client_bytes(&bytes).is_ok());
        assert!(Packet::from_server_bytes(&bytes).is_ok());
    }

    #[test]
    fn voice_frame_round_trips_client_to_server() {
        let bytes = Packet::VoiceFrame { seq: 65535, flags: 0, opus: vec![7; 60] }.to_bytes();
        assert_eq!(bytes.len(), 1 + 2 + 1 + 60);
        let Ok(Packet::VoiceFrame { seq, flags, opus }) = Packet::from_client_bytes(&bytes) else {
            panic!("wrong packet type");
        };
        assert_eq!((seq, flags, opus), (65535, 0, vec![7; 60]));
        assert!(matches!(Packet::from_server_bytes(&bytes), Err(ProtocolError::UnexpectedDirection(_))));
    }

    #[test]
    fn voice_forward_carries_the_speaker() {
        let bytes = Packet::VoiceForward { speaker: 3, seq: 9, flags: 0, opus: vec![1, 2] }.to_bytes();
        let Ok(Packet::VoiceForward { speaker, seq, opus, .. }) = Packet::from_server_bytes(&bytes) else {
            panic!("wrong packet type");
        };
        assert_eq!((speaker, seq, opus), (3, 9, vec![1, 2]));
        assert!(matches!(Packet::from_client_bytes(&bytes), Err(ProtocolError::UnexpectedDirection(_))));
    }

    #[test]
    fn bad_voice_frames_are_rejected() {
        let oversized = Packet::VoiceFrame { seq: 0, flags: 0, opus: vec![0; MAX_VOICE_BYTES + 1] }.to_bytes();
        assert!(matches!(Packet::from_client_bytes(&oversized), Err(ProtocolError::TooLong { .. })));
        let empty = Packet::VoiceFrame { seq: 0, flags: 0, opus: vec![] }.to_bytes();
        assert!(Packet::from_client_bytes(&empty).is_err());
        assert!(Packet::from_client_bytes(&[crate::ids::VOICE_FRAME, 0]).is_err());
    }

    #[test]
    fn direction_is_enforced() {
        let from_server = Packet::ClientAuthenticated.to_bytes();
        let from_client = Packet::Leave.to_bytes();
        assert!(matches!(Packet::from_client_bytes(&from_server), Err(ProtocolError::UnexpectedDirection(_))));
        assert!(matches!(Packet::from_server_bytes(&from_client), Err(ProtocolError::UnexpectedDirection(_))));
    }
}
