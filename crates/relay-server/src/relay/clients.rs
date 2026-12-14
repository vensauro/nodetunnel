use std::collections::HashMap;
use nodetunnel_ticket::{Limits, RoomGrant, Ticket, Trust};
use crate::relay::handlers::voice::VoiceRate;

/// An enum to store different states that a client can be in.
/// Defaults to `Connected`
#[derive(Clone, Default)]
pub enum ClientState {
    #[default]
    Connected,
    Authenticated { app_id: u64 },
    InRoom { app_id: u64, room_id: u64 }
}

impl ClientState {
    /// The app the client authenticated for.
    pub fn app_id(&self) -> Option<u64> {
        match self {
            ClientState::Connected => None,
            ClientState::Authenticated { app_id } | ClientState::InRoom { app_id, .. } => Some(*app_id),
        }
    }
}

/// Stores data about a client.
/// See: `ClientState`
#[derive(Default)]
pub struct Client {
    pub state: ClientState,
    /// Waiting for a remote app check. Further auth packets are ignored.
    pub auth_pending: bool,
    /// The ticket that opened this encrypted connection, already checked and
    /// marked as used. `None` on unencrypted ones.
    pub hello_ticket: Option<Ticket>,
    /// Who the player is, from their ticket. `None` in `open`/`app_id` modes.
    pub player: Option<Player>,
    /// Rooms this client may create or join. `Any` without a ticket.
    pub room_grant: RoomGrant,
    /// Limits from the ticket. Empty without a ticket.
    pub limits: Limits,
    /// Voice packets sent this second.
    pub voice_rate: VoiceRate,
}

#[derive(Clone, Debug)]
pub struct Player {
    pub issuer: String,
    /// `provider:subject`.
    pub id: String,
    pub trust: Trust,
}

impl Client {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Stores all clients that are connected to the relay server.
/// Provides methods to create, remove, and fetch clients.
#[derive(Default)]
pub struct Clients {
    by_id: HashMap<u64, Client>,
}

impl Clients {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new client with the given ID.
    pub fn create(&mut self, id: u64) {
        self.by_id.insert(id, Client::new());
    }

    /// Removes a client with the given ID.
    /// Returns the removed client (if it existed).
    pub fn remove(&mut self, id: u64) -> Option<Client> {
        self.by_id.remove(&id)
    }

    /// Gets a reference to a client by ID.
    pub fn get(&self, id: u64) -> Option<&Client> {
        self.by_id.get(&id)
    }

    /// Gets a mutable reference to a client by ID.
    pub fn get_mut(&mut self, id: u64) -> Option<&mut Client> {
        self.by_id.get_mut(&id)
    }

    /// The IDs of all connected clients.
    pub fn ids(&self) -> Vec<u64> {
        self.by_id.keys().copied().collect()
    }

    /// Clients that have authenticated.
    pub fn player_count(&self) -> usize {
        self.by_id.values()
            .filter(|client| !matches!(client.state, ClientState::Connected))
            .count()
    }
}
