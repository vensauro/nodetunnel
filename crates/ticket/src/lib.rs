//! Signed join tickets.
//!
//! A ticket is a PASETO `v4.public` token (Ed25519) that says "this player may
//! use this relay, for this app and room, until this time". A lobby signs it
//! with its private key. Relays check it offline with the lobby's public key,
//! so the client never holds a key and cannot forge or alter a ticket.
//! See `docs/design/player-auth.md`.

mod relay_key;

use std::collections::HashMap;
use std::time::Duration;

use pasetors::claims::{Claims, ClaimsValidationRules};
use pasetors::keys::{AsymmetricKeyPair, AsymmetricPublicKey, AsymmetricSecretKey, Generate};
use pasetors::paserk::FormatAsPaserk;
use pasetors::token::UntrustedToken;
use pasetors::version4::V4;
use pasetors::{public, Public};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub use relay_key::{RelayKey, RelayPublicKey, SessionKey};

/// Largest ticket the protocol carries. A typical ticket is ~350 bytes, or
/// ~600 with a session key.
pub const MAX_TICKET_LEN: usize = 1024;

/// Binds signatures to this use, so a PASETO token signed with the same key
/// for something else is never accepted as a ticket.
const IMPLICIT_ASSERTION: &[u8] = b"nodetunnel-ticket-v1";

/// Issuer and app names: short, URL- and log-safe.
const MAX_NAME_LEN: usize = 64;

#[derive(Debug, Error)]
pub enum TicketError {
    #[error("ticket is too large")]
    TooLarge,
    #[error("ticket is not a v4.public token")]
    Malformed,
    #[error("ticket signature is not from a trusted issuer")]
    UntrustedSignature,
    #[error("ticket expired, is not yet valid, or is for another relay")]
    InvalidClaims,
    #[error("ticket claim `{0}` is missing or invalid")]
    BadClaim(&'static str),
    #[error("invalid key: {0}")]
    BadKey(String),
    #[error("ticket has no session key for this relay")]
    NoSessionKey,
    #[error("signing failed: {0}")]
    Signing(String),
}

/// How much the issuer trusts the player's identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    Anonymous,
    Account,
    Attested,
    PlatformOwner,
}

impl Trust {
    pub fn as_str(self) -> &'static str {
        match self {
            Trust::Anonymous => "anonymous",
            Trust::Account => "account",
            Trust::Attested => "attested",
            Trust::PlatformOwner => "platform_owner",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "anonymous" => Trust::Anonymous,
            "account" => Trust::Account,
            "attested" => Trust::Attested,
            "platform_owner" => Trust::PlatformOwner,
            _ => return None,
        })
    }
}

/// What the ticket lets the player do with rooms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RoomGrant {
    /// No `room` claim: host or join any room of the app.
    #[default]
    Any,
    /// `room = "create"`: may only host a new room.
    Create,
    /// `room = "<code>"`: may only join that room.
    Join(String),
}

impl RoomGrant {
    fn claim(&self) -> Option<&str> {
        match self {
            RoomGrant::Any => None,
            RoomGrant::Create => Some("create"),
            RoomGrant::Join(code) => Some(code),
        }
    }

    fn from_claim(claim: Option<&str>) -> Self {
        match claim {
            None => RoomGrant::Any,
            Some("create") => RoomGrant::Create,
            Some(code) => RoomGrant::Join(code.to_string()),
        }
    }

    pub fn allows_create(&self) -> bool {
        matches!(self, RoomGrant::Any | RoomGrant::Create)
    }

    pub fn allows_join(&self, code: &str) -> bool {
        match self {
            RoomGrant::Any => true,
            RoomGrant::Create => false,
            RoomGrant::Join(c) => c == code,
        }
    }
}

/// Per-player limits from the issuer's policy (the `lim` claim). A relay
/// enforces them on top of its own config; they can only make things
/// stricter. Absent fields mean "no extra limit".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Egress to this player, bytes per second. Capped by the relay's own limit.
    #[serde(rename = "bw", default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_bytes_per_sec: Option<u64>,
    /// Players allowed in a room this player hosts, host included.
    #[serde(rename = "room_size", default, skip_serializing_if = "Option::is_none")]
    pub max_room_size: Option<u32>,
    /// `false` forbids hosting.
    #[serde(rename = "host", default, skip_serializing_if = "Option::is_none")]
    pub can_host: Option<bool>,
    /// `false` forbids hosting public (listed) rooms.
    #[serde(rename = "host_public", default, skip_serializing_if = "Option::is_none")]
    pub can_host_public: Option<bool>,
}

impl Limits {
    pub fn is_empty(&self) -> bool {
        *self == Limits::default()
    }

    pub fn allows_hosting(&self, public: bool) -> bool {
        self.can_host != Some(false) && !(public && self.can_host_public == Some(false))
    }
}

/// What an issuer puts in a ticket.
#[derive(Debug, Clone)]
pub struct TicketRequest {
    /// The relay this ticket is for (its `RELAY_ID`).
    pub audience: String,
    /// `provider:subject`, e.g. `device:3f9a…` or `steam:7656…`.
    pub player: String,
    pub app: String,
    pub room: RoomGrant,
    pub trust: Trust,
    pub limits: Limits,
    pub ttl: Duration,
}

/// A ticket whose signature and claims have been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    pub issuer: String,
    pub player: String,
    pub app: String,
    pub room: RoomGrant,
    pub trust: Trust,
    pub limits: Limits,
    /// Unique ticket ID. Relays reject a second use until `expires_at`.
    pub id: String,
    /// Unix seconds.
    pub expires_at: i64,
    /// The session key, readable only with the relay's key. A ticket that has
    /// one must not be accepted on an unencrypted connection: anyone could
    /// have copied it from the network.
    pub sealed_key: Option<String>,
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_NAME_LEN
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn paserk<K: FormatAsPaserk>(key: &K) -> String {
    let mut s = String::new();
    key.fmt(&mut s).expect("writing to a String cannot fail");
    s
}

/// Creates a new issuer keypair as PASERK strings: (`k4.secret.…`, `k4.public.…`).
pub fn generate_keypair() -> Result<(String, String), TicketError> {
    let kp = AsymmetricKeyPair::<V4>::generate().map_err(|e| TicketError::BadKey(e.to_string()))?;
    Ok((paserk(&kp.secret), paserk(&kp.public)))
}

/// An issuer's private key. Lives only in the lobby.
pub struct SigningKey {
    issuer: String,
    secret: AsymmetricSecretKey<V4>,
}

impl SigningKey {
    /// `issuer` is the name relays know this key by; `secret` is a `k4.secret.…` PASERK.
    pub fn new(issuer: &str, secret: &str) -> Result<Self, TicketError> {
        if !valid_name(issuer) {
            return Err(TicketError::BadKey(format!("invalid issuer name `{issuer}`")));
        }
        let secret = AsymmetricSecretKey::<V4>::try_from(secret.trim())
            .map_err(|e| TicketError::BadKey(e.to_string()))?;
        Ok(Self { issuer: issuer.to_string(), secret })
    }

    pub fn public_key(&self) -> Result<String, TicketError> {
        let public = AsymmetricPublicKey::<V4>::try_from(&self.secret)
            .map_err(|e| TicketError::BadKey(e.to_string()))?;
        Ok(paserk(&public))
    }

    pub fn sign(&self, req: &TicketRequest) -> Result<String, TicketError> {
        self.sign_token(req, &random_id(), None)
    }

    /// Signs a ticket for an encrypted connection. Give the session key to the
    /// player together with the ticket, over HTTPS.
    pub fn sign_encrypted(&self, req: &TicketRequest, relay: &RelayPublicKey) -> Result<(String, SessionKey), TicketError> {
        let id = random_id();
        let key: SessionKey = rand::random();
        let sealed = relay.seal(&key, &id)?;
        Ok((self.sign_token(req, &id, Some(&sealed))?, key))
    }

    fn sign_token(&self, req: &TicketRequest, id: &str, sealed_key: Option<&str>) -> Result<String, TicketError> {
        if !valid_name(&req.app) {
            return Err(TicketError::BadClaim("app"));
        }
        let sign_err = |e: pasetors::errors::Error| TicketError::Signing(e.to_string());

        let mut claims = Claims::new_expires_in(&req.ttl).map_err(sign_err)?;
        claims.issuer(&self.issuer).map_err(sign_err)?;
        claims.audience(&req.audience).map_err(sign_err)?;
        claims.subject(&req.player).map_err(sign_err)?;
        claims.token_identifier(id).map_err(sign_err)?;
        claims.add_additional("app", req.app.as_str()).map_err(sign_err)?;
        claims.add_additional("trust", req.trust.as_str()).map_err(sign_err)?;
        if let Some(room) = req.room.claim() {
            claims.add_additional("room", room).map_err(sign_err)?;
        }
        if let Some(key) = sealed_key {
            claims.add_additional("key", key).map_err(sign_err)?;
        }
        if !req.limits.is_empty() {
            let lim = serde_json::to_value(&req.limits).map_err(|e| TicketError::Signing(e.to_string()))?;
            claims.add_additional("lim", lim).map_err(sign_err)?;
        }

        let token = public::sign(&self.secret, &claims, None, Some(IMPLICIT_ASSERTION)).map_err(sign_err)?;
        if token.len() > MAX_TICKET_LEN {
            return Err(TicketError::TooLarge);
        }
        Ok(token)
    }
}

fn random_id() -> String {
    let bytes: [u8; 16] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks tickets for one relay against a set of trusted issuers.
pub struct Verifier {
    audience: String,
    issuers: HashMap<String, Vec<AsymmetricPublicKey<V4>>>,
}

impl Verifier {
    /// `audience` is this relay's `RELAY_ID`. Tickets for other relays fail.
    pub fn new(audience: &str) -> Self {
        Self { audience: audience.to_string(), issuers: HashMap::new() }
    }

    /// Adds a trusted key from `name:k4.public.…`. An issuer may have several
    /// keys (rotation): add the same name more than once.
    pub fn add_issuer(&mut self, spec: &str) -> Result<(), TicketError> {
        let (name, key) = spec.trim().split_once(':')
            .ok_or_else(|| TicketError::BadKey(format!("expected name:k4.public.…, got `{spec}`")))?;
        if !valid_name(name) {
            return Err(TicketError::BadKey(format!("invalid issuer name `{name}`")));
        }
        let key = AsymmetricPublicKey::<V4>::try_from(key)
            .map_err(|e| TicketError::BadKey(format!("{name}: {e}")))?;
        self.issuers.entry(name.to_string()).or_default().push(key);
        Ok(())
    }

    pub fn issuer_count(&self) -> usize {
        self.issuers.len()
    }

    pub fn verify(&self, token: &[u8]) -> Result<Ticket, TicketError> {
        if token.len() > MAX_TICKET_LEN {
            return Err(TicketError::TooLarge);
        }
        let token = std::str::from_utf8(token).map_err(|_| TicketError::Malformed)?;
        let untrusted = UntrustedToken::<Public, V4>::try_from(token).map_err(|_| TicketError::Malformed)?;

        for (issuer, keys) in &self.issuers {
            let mut rules = ClaimsValidationRules::new();
            rules.validate_issuer_with(issuer);
            rules.validate_audience_with(&self.audience);

            for key in keys {
                match public::verify(key, &untrusted, &rules, None, Some(IMPLICIT_ASSERTION)) {
                    Ok(trusted) => {
                        let claims = trusted.payload_claims().ok_or(TicketError::Malformed)?;
                        return Self::read_claims(issuer, claims);
                    }
                    // Signature matched this key but the claims did not pass.
                    Err(pasetors::errors::Error::ClaimValidation(_)) => {
                        return Err(TicketError::InvalidClaims);
                    }
                    Err(_) => {}
                }
            }
        }

        Err(TicketError::UntrustedSignature)
    }

    fn read_claims(issuer: &str, claims: &Claims) -> Result<Ticket, TicketError> {
        let str_claim = |name: &'static str| {
            claims.get_claim(name).and_then(|v| v.as_str()).ok_or(TicketError::BadClaim(name))
        };

        let app = str_claim("app")?;
        if !valid_name(app) {
            return Err(TicketError::BadClaim("app"));
        }
        let trust = Trust::parse(str_claim("trust")?).ok_or(TicketError::BadClaim("trust"))?;
        let room = RoomGrant::from_claim(claims.get_claim("room").and_then(|v| v.as_str()));
        let limits = match claims.get_claim("lim") {
            None => Limits::default(),
            Some(v) => serde_json::from_value(v.clone()).map_err(|_| TicketError::BadClaim("lim"))?,
        };
        let expires_at = OffsetDateTime::parse(str_claim("exp")?, &Rfc3339)
            .map_err(|_| TicketError::BadClaim("exp"))?
            .unix_timestamp();
        // A `key` of the wrong type must not turn into "no key".
        let sealed_key = match claims.get_claim("key") {
            None => None,
            Some(v) => Some(v.as_str().ok_or(TicketError::BadClaim("key"))?.to_string()),
        };

        Ok(Ticket {
            issuer: issuer.to_string(),
            player: str_claim("sub")?.to_string(),
            app: app.to_string(),
            room,
            trust,
            limits,
            id: str_claim("jti")?.to_string(),
            expires_at,
            sealed_key,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(room: RoomGrant) -> TicketRequest {
        TicketRequest {
            audience: "relay-1".into(),
            player: "device:abc".into(),
            app: "game".into(),
            room,
            trust: Trust::Anonymous,
            limits: Limits::default(),
            ttl: Duration::from_secs(60),
        }
    }

    fn setup() -> (SigningKey, Verifier) {
        let (secret, public) = generate_keypair().unwrap();
        let key = SigningKey::new("lobby", &secret).unwrap();
        let mut verifier = Verifier::new("relay-1");
        verifier.add_issuer(&format!("lobby:{public}")).unwrap();
        (key, verifier)
    }

    #[test]
    fn signed_ticket_round_trips() {
        let (key, verifier) = setup();
        let token = key.sign(&request(RoomGrant::Join("ABC123".into()))).unwrap();
        assert!(token.len() < 512, "ticket is {} bytes", token.len());

        let ticket = verifier.verify(token.as_bytes()).unwrap();
        assert_eq!(ticket.issuer, "lobby");
        assert_eq!(ticket.player, "device:abc");
        assert_eq!(ticket.app, "game");
        assert_eq!(ticket.trust, Trust::Anonymous);
        assert!(ticket.room.allows_join("ABC123"));
        assert!(!ticket.room.allows_join("OTHER1"));
        assert!(!ticket.room.allows_create());
        assert_eq!(ticket.id.len(), 32);
    }

    #[test]
    fn limits_round_trip_and_stay_small() {
        let (key, verifier) = setup();
        let mut req = request(RoomGrant::Create);
        req.limits = Limits {
            bandwidth_bytes_per_sec: Some(32_768),
            max_room_size: Some(8),
            can_host: None,
            can_host_public: Some(false),
        };
        let token = key.sign(&req).unwrap();
        assert!(token.len() < 600, "ticket is {} bytes", token.len());

        let ticket = verifier.verify(token.as_bytes()).unwrap();
        assert_eq!(ticket.limits, req.limits);
        assert!(ticket.limits.allows_hosting(false));
        assert!(!ticket.limits.allows_hosting(true));

        let plain = verifier.verify(key.sign(&request(RoomGrant::Any)).unwrap().as_bytes()).unwrap();
        assert!(plain.limits.is_empty());
        assert!(plain.limits.allows_hosting(true));
    }

    #[test]
    fn only_the_relay_can_read_the_session_key() {
        let (key, verifier) = setup();
        let relay = RelayKey::generate().unwrap();
        let public = RelayPublicKey::parse(&relay.public_key()).unwrap();
        let mut req = request(RoomGrant::Create);
        req.player = format!("device:{}", "a".repeat(32));
        let (token, session_key) = key.sign_encrypted(&req, &public).unwrap();
        assert!(token.len() < 640, "ticket is {} bytes", token.len());

        let ticket = verifier.verify(token.as_bytes()).unwrap();
        assert_eq!(relay.session_key(&ticket).unwrap(), session_key);
        assert!(RelayKey::generate().unwrap().session_key(&ticket).is_err(), "another relay, or the same one restarted");

        // A sealed key can't be moved into another ticket.
        let mut moved = verifier.verify(key.sign(&req).unwrap().as_bytes()).unwrap();
        assert!(relay.session_key(&moved).is_err());
        moved.sealed_key = ticket.sealed_key;
        assert!(relay.session_key(&moved).is_err());
    }

    #[test]
    fn bad_relay_keys_are_refused() {
        for bad in ["", "abc", "!!", &"A".repeat(200)] {
            assert!(RelayPublicKey::parse(bad).is_err());
        }
    }

    #[test]
    fn another_issuer_cannot_sign() {
        let (_, verifier) = setup();
        let (other_secret, _) = generate_keypair().unwrap();
        let impostor = SigningKey::new("lobby", &other_secret).unwrap();
        let token = impostor.sign(&request(RoomGrant::Any)).unwrap();
        assert!(matches!(verifier.verify(token.as_bytes()), Err(TicketError::UntrustedSignature)));
    }

    #[test]
    fn issuer_name_must_match_its_key() {
        let (secret, public) = generate_keypair().unwrap();
        let mut verifier = Verifier::new("relay-1");
        verifier.add_issuer(&format!("lobby:{public}")).unwrap();
        let wrong_name = SigningKey::new("someone-else", &secret).unwrap();
        let token = wrong_name.sign(&request(RoomGrant::Any)).unwrap();
        assert!(verifier.verify(token.as_bytes()).is_err());
    }

    #[test]
    fn ticket_for_another_relay_is_rejected() {
        let (key, _) = setup();
        let mut req = request(RoomGrant::Any);
        req.audience = "relay-2".into();
        let token = key.sign(&req).unwrap();

        let public = key.public_key().unwrap();
        let mut verifier = Verifier::new("relay-1");
        verifier.add_issuer(&format!("lobby:{public}")).unwrap();
        assert!(matches!(verifier.verify(token.as_bytes()), Err(TicketError::InvalidClaims)));
    }

    #[test]
    fn expired_ticket_is_rejected() {
        let (key, verifier) = setup();
        let mut req = request(RoomGrant::Any);
        req.ttl = Duration::from_secs(1);
        let token = key.sign(&req).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        assert!(matches!(verifier.verify(token.as_bytes()), Err(TicketError::InvalidClaims)));
    }

    #[test]
    fn tampered_ticket_is_rejected() {
        let (key, verifier) = setup();
        let mut token = key.sign(&request(RoomGrant::Any)).unwrap().into_bytes();
        let i = token.len() - 10;
        token[i] = if token[i] == b'A' { b'B' } else { b'A' };
        assert!(verifier.verify(&token).is_err());
    }

    #[test]
    fn garbage_is_rejected() {
        let (_, verifier) = setup();
        assert!(matches!(verifier.verify(b"hello"), Err(TicketError::Malformed)));
        assert!(matches!(verifier.verify(&[0xff; 10]), Err(TicketError::Malformed)));
        assert!(matches!(verifier.verify(&vec![b'a'; MAX_TICKET_LEN + 1]), Err(TicketError::TooLarge)));
    }

    #[test]
    fn key_rotation_accepts_old_and_new_keys() {
        let (old_secret, old_public) = generate_keypair().unwrap();
        let (new_secret, new_public) = generate_keypair().unwrap();
        let mut verifier = Verifier::new("relay-1");
        verifier.add_issuer(&format!("lobby:{old_public}")).unwrap();
        verifier.add_issuer(&format!("lobby:{new_public}")).unwrap();

        for secret in [old_secret, new_secret] {
            let token = SigningKey::new("lobby", &secret).unwrap().sign(&request(RoomGrant::Any)).unwrap();
            assert!(verifier.verify(token.as_bytes()).is_ok());
        }
    }

    #[test]
    fn bad_issuer_specs_are_rejected() {
        let mut v = Verifier::new("relay-1");
        assert!(v.add_issuer("no-colon").is_err());
        assert!(v.add_issuer("lobby:k4.public.notbase64!!").is_err());
        assert!(v.add_issuer("bad name:k4.public.AAAA").is_err());
    }
}
