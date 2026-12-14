pub const AUTHENTICATE: u8 = 0;
pub const CLIENT_AUTHENTICATED: u8 = 1;
pub const CREATE_ROOM: u8 = 2;
pub const JOIN_ROOM: u8 = 3;
pub const CONNECTED_TO_ROOM: u8 = 4;
pub const PEER_JOINED: u8 = 5;
pub const PEER_LEFT: u8 = 6;
pub const GAME_DATA: u8 = 7;
pub const FORCE_DISCONNECT: u8 = 8;
pub const ERROR_PACKET: u8 = 9;
pub const REQ_ROOMS: u8 = 10;
pub const GET_ROOMS: u8 = 11;
pub const UPDATE_ROOM: u8 = 12;
pub const JOIN_RES: u8 = 13;
pub const PEER_JOIN_ATTEMPT: u8 = 14;
pub const LEAVE: u8 = 15;
pub const KICK_PEER: u8 = 16;
pub const AUTHENTICATE_TICKET: u8 = 17;
pub const BAN_PEER: u8 = 18;
/// Client → relay, unreliable: one Opus frame from this player.
pub const VOICE_FRAME: u8 = 19;
/// Relay → client, unreliable: a frame from `speaker`, sent to everyone else in the room.
pub const VOICE_FORWARD: u8 = 20;
