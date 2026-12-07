mod device_key;
mod node_tunnel_peer;
mod relay_client;
mod transport;

use godot::prelude::*;

struct NodeTunnel;

#[gdextension]
unsafe impl ExtensionLibrary for NodeTunnel {}
