mod device_key;
mod node_tunnel_peer;
mod peer_voice;
mod relay_client;
mod transport;
mod voice_io;
mod voice_loopback;
mod voice_speaker;

use godot::prelude::*;

struct NodeTunnel;

#[gdextension]
unsafe impl ExtensionLibrary for NodeTunnel {}
