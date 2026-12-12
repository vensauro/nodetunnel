//! Session keys inside tickets, encrypted to the relay with HPKE (RFC 9180,
//! X25519 + HKDF-SHA256 + ChaCha20-Poly1305).
//!
//! A relay makes a new key each time it starts and never stores it, so
//! traffic recorded earlier can't be decrypted once the relay has restarted.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use orion::hazardous::hpke::{ModeBase, DHKEM_X25519_SHA256_CHACHA20};
use orion::hazardous::kem::x25519_hkdf_sha256::{KeyPair, PublicKey};
use orion::KP;

use crate::{Ticket, TicketError};

pub type SessionKey = [u8; 32];

type Hpke = ModeBase<DHKEM_X25519_SHA256_CHACHA20>;

const INFO: &[u8] = b"nodetunnel-session-key-v1";
const PUBLIC_LEN: usize = 32;
const SEALED_LEN: usize = 32 + 16;

/// A relay's private key.
pub struct RelayKey(KeyPair);

/// What a relay publishes so lobbies can send it session keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayPublicKey([u8; PUBLIC_LEN]);

impl RelayKey {
    pub fn generate() -> Result<Self, TicketError> {
        KeyPair::generate().map(Self).map_err(|e| TicketError::BadKey(e.to_string()))
    }

    /// Base64url, for `RelayPublicKey::parse`.
    pub fn public_key(&self) -> String {
        B64.encode(self.0.public().as_ref())
    }

    /// Opens the session key of a verified ticket.
    pub fn session_key(&self, ticket: &Ticket) -> Result<SessionKey, TicketError> {
        let no_key = || TicketError::NoSessionKey;
        let bytes = B64.decode(ticket.sealed_key.as_ref().ok_or_else(no_key)?).map_err(|_| no_key())?;
        if bytes.len() != PUBLIC_LEN + SEALED_LEN {
            return Err(no_key());
        }
        let (encapsulated, sealed) = bytes.split_at(PUBLIC_LEN);
        let encapsulated = PublicKey::try_from(encapsulated).map_err(|_| no_key())?;
        let mut key = SessionKey::default();
        Hpke::base_open(&encapsulated, self.0.private(), INFO, sealed, ticket.id.as_bytes(), &mut key)
            .map_err(|_| no_key())?;
        Ok(key)
    }
}

impl RelayPublicKey {
    pub fn parse(s: &str) -> Result<Self, TicketError> {
        let bad = || TicketError::BadKey("not a relay public key".into());
        let bytes = B64.decode(s.trim()).map_err(|_| bad())?;
        Ok(Self(bytes.try_into().map_err(|_| bad())?))
    }

    /// `ticket_id` ties the result to one ticket.
    pub(crate) fn seal(&self, key: &SessionKey, ticket_id: &str) -> Result<String, TicketError> {
        let err = |e: orion::errors::UnknownCryptoError| TicketError::Signing(e.to_string());
        let public = PublicKey::try_from(self.0.as_slice()).map_err(err)?;
        let mut sealed = [0; SEALED_LEN];
        let encapsulated = Hpke::base_seal(&public, INFO, key, ticket_id.as_bytes(), &mut sealed).map_err(err)?;
        let mut out = encapsulated.as_ref().to_vec();
        out.extend(sealed);
        Ok(B64.encode(out))
    }
}
