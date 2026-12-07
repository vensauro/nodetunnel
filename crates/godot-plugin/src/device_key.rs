use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ed25519_compact::{KeyPair, Seed};
use godot::prelude::*;

/// An anonymous device identity for logging in to a lobby: an Ed25519 key.
/// [NodeTunnelLobby] makes one on first run and stores its seed; you rarely
/// need this class directly.
///
/// The seed is the identity. Anyone with it can log in as this device, so
/// keep it in [code]user://[/code] and don't send it anywhere.
#[derive(GodotClass)]
#[class(no_init, base=RefCounted)]
pub struct NodeTunnelDeviceKey {
    key: KeyPair,
}

#[godot_api]
impl NodeTunnelDeviceKey {
    /// Makes a new random key.
    #[func]
    fn generate() -> Gd<Self> {
        Gd::from_object(Self { key: KeyPair::from_seed(Seed::generate()) })
    }

    /// Restores a key from the 32-byte [param seed] of [method get_seed].
    /// Returns [code]null[/code] if the seed is not 32 bytes.
    #[func]
    fn from_seed(seed: PackedByteArray) -> Option<Gd<Self>> {
        let seed: [u8; Seed::BYTES] = seed.as_slice().try_into().ok()?;
        Some(Gd::from_object(Self { key: KeyPair::from_seed(Seed::new(seed)) }))
    }

    /// The 32 secret bytes to store, to restore this key later.
    #[func]
    fn get_seed(&self) -> PackedByteArray {
        PackedByteArray::from(&self.key.sk.seed()[..])
    }

    /// The public key, base64url without padding.
    #[func]
    fn get_public_key(&self) -> GString {
        B64.encode(*self.key.pk).to_godot()
    }

    /// Signs the UTF-8 bytes of [param message]. Base64url without padding.
    #[func]
    fn sign(&self, message: GString) -> GString {
        let signature = self.key.sk.sign(message.to_string().as_bytes(), None);
        B64.encode(*signature).to_godot()
    }
}
