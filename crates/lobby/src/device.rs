//! The `device` identity provider: an anonymous Ed25519 key made by the game
//! on first run. Login is challenge-response, so knowing a device ID is not
//! enough to log in as it.
//!
//! 1. `challenge`: the lobby returns a nonce bound to the app and the time,
//!    authenticated with an HMAC so the lobby keeps no state for it.
//! 2. `login`: the client signs `login_message(app, challenge)` with its key.
//!    The lobby checks the HMAC, the age, that the challenge is unused, and
//!    the signature.

use std::collections::HashMap;
use std::sync::Mutex;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub const PROVIDER: &str = "device";
/// How long a challenge can be answered.
pub const CHALLENGE_TTL_SECS: i64 = 60;

const TS_LEN: usize = 8;
const NONCE_LEN: usize = 16;
const MAC_LEN: usize = 16;
const CHALLENGE_LEN: usize = TS_LEN + NONCE_LEN + MAC_LEN;

#[derive(Debug, PartialEq, Eq)]
pub enum DeviceError {
    BadChallenge,
    ExpiredChallenge,
    ReusedChallenge,
    BadKey,
    BadSignature,
}

impl DeviceError {
    pub fn message(&self) -> &'static str {
        match self {
            DeviceError::BadChallenge => "Invalid challenge",
            DeviceError::ExpiredChallenge => "Challenge expired, request a new one",
            DeviceError::ReusedChallenge => "Challenge was already used",
            DeviceError::BadKey => "Invalid public key",
            DeviceError::BadSignature => "Invalid signature",
        }
    }
}

/// What the client signs. The prefix keeps the signature from meaning
/// anything anywhere else.
pub fn login_message(app: &str, challenge: &str) -> String {
    format!("gdrelay-device-login-v1\n{app}\n{challenge}")
}

/// `hex(sha256(public_key))`, first 32 characters.
pub fn device_id(public_key: &[u8]) -> String {
    let hash = Sha256::digest(public_key);
    hash.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

pub struct Challenges {
    secret: Vec<u8>,
    /// Answered challenges, until they expire.
    used: Mutex<HashMap<String, i64>>,
}

impl Challenges {
    pub fn new(secret: Vec<u8>) -> Self {
        Self { secret, used: Mutex::new(HashMap::new()) }
    }

    fn keyed_mac(&self, app: &str, ts_nonce: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC takes any key length");
        mac.update(b"gdrelay-challenge-v1\0");
        mac.update(app.as_bytes());
        mac.update(b"\0");
        mac.update(ts_nonce);
        mac
    }

    pub fn issue(&self, app: &str, now: i64) -> String {
        let mut bytes = Vec::with_capacity(CHALLENGE_LEN);
        bytes.extend_from_slice(&now.to_be_bytes());
        bytes.extend_from_slice(&rand::random::<[u8; NONCE_LEN]>());
        let mac = self.keyed_mac(app, &bytes).finalize().into_bytes();
        bytes.extend_from_slice(&mac[..MAC_LEN]);
        B64.encode(bytes)
    }

    /// Checks a login. Returns the device ID on success.
    pub fn verify_login(
        &self,
        app: &str,
        challenge: &str,
        public_key_b64: &str,
        signature_b64: &str,
        now: i64,
    ) -> Result<(String, Vec<u8>), DeviceError> {
        let bytes = B64.decode(challenge).map_err(|_| DeviceError::BadChallenge)?;
        if bytes.len() != CHALLENGE_LEN {
            return Err(DeviceError::BadChallenge);
        }
        let (ts_nonce, mac) = bytes.split_at(TS_LEN + NONCE_LEN);
        // Constant-time compare.
        self.keyed_mac(app, ts_nonce)
            .verify_truncated_left(mac).map_err(|_| DeviceError::BadChallenge)?;

        let issued = i64::from_be_bytes(ts_nonce[..TS_LEN].try_into().expect("8 bytes"));
        if now - issued > CHALLENGE_TTL_SECS || issued - now > 5 {
            return Err(DeviceError::ExpiredChallenge);
        }

        let public_key = B64.decode(public_key_b64).map_err(|_| DeviceError::BadKey)?;
        let key = ed25519_compact::PublicKey::from_slice(&public_key).map_err(|_| DeviceError::BadKey)?;
        let signature = B64.decode(signature_b64).map_err(|_| DeviceError::BadSignature)?;
        let signature = ed25519_compact::Signature::from_slice(&signature).map_err(|_| DeviceError::BadSignature)?;
        key.verify(login_message(app, challenge), &signature).map_err(|_| DeviceError::BadSignature)?;

        // Only a correctly signed answer uses up the challenge.
        let mut used = self.used.lock().expect("challenge lock");
        if used.contains_key(challenge) {
            return Err(DeviceError::ReusedChallenge);
        }
        used.insert(challenge.to_string(), issued + CHALLENGE_TTL_SECS);

        Ok((device_id(&public_key), public_key))
    }

    pub fn prune(&self, now: i64) {
        self.used.lock().expect("challenge lock").retain(|_, exp| *exp >= now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_compact::{KeyPair, Seed};

    fn answer(kp: &KeyPair, app: &str, challenge: &str) -> (String, String) {
        let sig = kp.sk.sign(login_message(app, challenge), None);
        (B64.encode(*kp.pk), B64.encode(*sig))
    }

    fn setup() -> (Challenges, KeyPair) {
        (Challenges::new(b"test-secret".to_vec()), KeyPair::from_seed(Seed::generate()))
    }

    #[test]
    fn valid_login_returns_a_stable_device_id() {
        let (c, kp) = setup();
        let ch = c.issue("game", 1000);
        let (pk, sig) = answer(&kp, "game", &ch);
        let (id, _) = c.verify_login("game", &ch, &pk, &sig, 1010).unwrap();
        assert_eq!(id, device_id(&*kp.pk));
        assert_eq!(id.len(), 32);
    }

    #[test]
    fn challenge_works_once() {
        let (c, kp) = setup();
        let ch = c.issue("game", 1000);
        let (pk, sig) = answer(&kp, "game", &ch);
        assert!(c.verify_login("game", &ch, &pk, &sig, 1000).is_ok());
        assert_eq!(c.verify_login("game", &ch, &pk, &sig, 1000), Err(DeviceError::ReusedChallenge));
    }

    #[test]
    fn old_challenges_expire() {
        let (c, kp) = setup();
        let ch = c.issue("game", 1000);
        let (pk, sig) = answer(&kp, "game", &ch);
        assert_eq!(
            c.verify_login("game", &ch, &pk, &sig, 1000 + CHALLENGE_TTL_SECS + 1),
            Err(DeviceError::ExpiredChallenge)
        );
    }

    #[test]
    fn challenge_is_bound_to_the_app_and_the_lobby() {
        let (c, kp) = setup();
        let ch = c.issue("game", 1000);
        let (pk, sig) = answer(&kp, "other", &ch);
        assert_eq!(c.verify_login("other", &ch, &pk, &sig, 1000), Err(DeviceError::BadChallenge));

        let other_lobby = Challenges::new(b"another-secret".to_vec());
        let (pk, sig) = answer(&kp, "game", &ch);
        assert_eq!(other_lobby.verify_login("game", &ch, &pk, &sig, 1000), Err(DeviceError::BadChallenge));
    }

    #[test]
    fn a_different_key_cannot_answer_for_a_device() {
        let (c, kp) = setup();
        let thief = KeyPair::from_seed(Seed::generate());
        let ch = c.issue("game", 1000);
        let (victim_pk, _) = answer(&kp, "game", &ch);
        let (_, thief_sig) = answer(&thief, "game", &ch);
        assert_eq!(c.verify_login("game", &ch, &victim_pk, &thief_sig, 1000), Err(DeviceError::BadSignature));
        // The failed attempt did not burn the challenge.
        let (pk, sig) = answer(&kp, "game", &ch);
        assert!(c.verify_login("game", &ch, &pk, &sig, 1000).is_ok());
    }

    #[test]
    fn garbage_is_rejected() {
        let (c, _) = setup();
        assert_eq!(c.verify_login("game", "!!", "a", "b", 0), Err(DeviceError::BadChallenge));
        let ch = c.issue("game", 0);
        assert_eq!(c.verify_login("game", &ch, "AAAA", "b", 0), Err(DeviceError::BadKey));
    }
}
