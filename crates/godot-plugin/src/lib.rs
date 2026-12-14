mod device_key;
mod node_tunnel_peer;
mod relay_client;
mod transport;
mod voice_loopback;

use godot::prelude::*;

struct NodeTunnel;

#[gdextension]
unsafe impl ExtensionLibrary for NodeTunnel {}
