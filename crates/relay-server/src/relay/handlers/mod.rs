pub mod auth;
pub mod room;
pub mod game_data;
pub mod disconnect;
pub mod voice;

use crate::relay::clients::Clients;
use crate::relay::rooms::BanKey;
use crate::udp::paper_interface::PaperInterface;

/// What a host's room ban records for `client_id`: the player ID when it
/// connected with a ticket, otherwise its IP address.
pub(crate) fn ban_key(clients: &Clients, udp: &mut PaperInterface, client_id: u64) -> Option<BanKey> {
    if let Some(player) = clients.get(client_id).and_then(|c| c.player.as_ref()) {
        return Some(BanKey::Player(player.id.clone()));
    }
    udp.connection_manager.get_by_id(&client_id).map(|s| BanKey::Ip(s.addr.ip()))
}

/// Every key a joining client could be banned under.
pub(crate) fn joiner_keys(clients: &Clients, udp: &mut PaperInterface, client_id: u64) -> Vec<BanKey> {
    let mut keys = Vec::with_capacity(2);
    if let Some(player) = clients.get(client_id).and_then(|c| c.player.as_ref()) {
        keys.push(BanKey::Player(player.id.clone()));
    }
    if let Some(session) = udp.connection_manager.get_by_id(&client_id) {
        keys.push(BanKey::Ip(session.addr.ip()));
    }
    keys
}
