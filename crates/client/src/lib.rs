mod godot_relay_peer;
mod relay_client;
mod transport;

use godot::prelude::*;

struct GodotRelay;

#[gdextension]
unsafe impl ExtensionLibrary for GodotRelay {}
