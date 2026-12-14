//! Encryption of the UDP connection between a client and a relay.
//!
//! Both sides know a 32-byte session key: the lobby gives it to the client
//! over HTTPS and to the relay inside the ticket (see the ticket crate). Keys
//! for each direction are derived from it and a random value the client picks
//! per connection, so a key is never used with the same counter twice.
//!
//! ```text
//! HELLO    0x10 | random (16) | ticket length (2) | ticket | counter (2) | ciphertext + tag (16)
//! DIRECT   0x13 | random (16) | length (2) | sealed key | counter (2) | ciphertext + tag (16)
//! SEALED   0x14 + t | counter (2) | packet without its first byte, encrypted | tag (16)
//! WHOLE    0x11 | counter (2) | ciphertext + tag (16)
//! REFUSED  0x12 | random (16) | reason (1)
//! ```
//! DIRECT is HELLO for relays without a lobby: instead of a ticket, the
//! client picks the session key itself and seals it to the relay's long-term
//! public key (see [`DirectKey`]), which the player got with the relay's
//! address. The client sends HELLO or DIRECT until the relay answers, then
//! SEALED. The relay
//! sends only SEALED. What is encrypted is a paperudp packet, and everything
//! before the counter is authenticated too. Unencrypted paperudp packets start
//! with 0 to 3.
//!
//! Two tricks keep SEALED at 18 bytes more than the packet inside:
//!
//! - The first byte of a paperudp packet is its type, 0 to 3. SEALED carries
//!   it in its own first byte as `t`, so it isn't sent twice. A packet starting
//!   with anything else goes as WHOLE, which costs one byte more.
//! - Only the low 16 bits of the counter are sent. The receiver picks the full
//!   counter closest to the highest it has seen, as QUIC does. The nonce uses
//!   the full counter, so a wrong guess fails to decrypt and is dropped; that
//!   takes a gap of 32768 lost datagrams, long after the connection timed out.
//!
//! REFUSED can't be authenticated, since without a valid ticket there is no
//! shared key. It repeats the client's random value, so only someone who sees
//! the traffic could fake one, and clients ignore it once the relay answered.

use orion::hazardous::aead::chacha20poly1305 as aead;
use orion::hazardous::hpke::{ModeBase, DHKEM_X25519_SHA256_CHACHA20};
use orion::hazardous::kdf::hkdf;
use orion::hazardous::kem::x25519_hkdf_sha256::{KeyPair, PublicKey};
use orion::KP;

pub const HELLO: u8 = 0x10;
pub const WHOLE: u8 = 0x11;
pub const REFUSED: u8 = 0x12;
pub const DIRECT: u8 = 0x13;
/// Plus the paperudp type, 0 to 3.
pub const SEALED: u8 = 0x14;
const PAPERUDP_TYPES: u8 = 4;

/// Whether a datagram starting with `byte` is encrypted, apart from HELLO.
pub fn is_sealed(byte: u8) -> bool {
    byte == WHOLE || (SEALED..SEALED + PAPERUDP_TYPES).contains(&byte)
}

/// The ticket is malformed, expired, or from before the relay restarted.
pub const REFUSED_INVALID: u8 = 1;
pub const REFUSED_USED: u8 = 2;
pub const REFUSED_NO_TICKETS: u8 = 3;
pub const REFUSED_FULL: u8 = 4;
/// DIRECT, but the relay has no long-term key: it can't encrypt without a lobby.
pub const REFUSED_NO_KEY: u8 = 5;
/// DIRECT sealed to another key, or with a clock too far off, or a copy of
/// one already used.
pub const REFUSED_DIRECT_INVALID: u8 = 6;

pub const KEY_LEN: usize = 32;
pub const RANDOM_LEN: usize = 16;
const COUNTER_LEN: usize = 2;
const TAG_LEN: usize = 16;
/// Bytes a SEALED datagram adds to the paperudp packet inside it. The type
/// byte replaces the packet's own first byte.
pub const SEALED_OVERHEAD: usize = COUNTER_LEN + TAG_LEN;

pub type SessionKey = [u8; KEY_LEN];
pub type Random = [u8; RANDOM_LEN];

/// The readable part of a HELLO or DIRECT. Nothing in it is verified yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hello<'a> {
    pub random: Random,
    /// A ticket, or for DIRECT the sealed session key.
    pub ticket: &'a [u8],
    /// DIRECT rather than HELLO.
    pub direct: bool,
    header_len: usize,
}

impl<'a> Hello<'a> {
    const FIXED_LEN: usize = 1 + RANDOM_LEN + 2;

    pub fn parse(datagram: &'a [u8]) -> Option<Self> {
        let direct = match datagram.first() {
            Some(&HELLO) => false,
            Some(&DIRECT) => true,
            _ => return None,
        };
        let random = datagram.get(1..1 + RANDOM_LEN)?.try_into().ok()?;
        let len = datagram.get(1 + RANDOM_LEN..Self::FIXED_LEN)?;
        let header_len = Self::FIXED_LEN + usize::from(u16::from_be_bytes(len.try_into().ok()?));
        Some(Self { random, ticket: datagram.get(Self::FIXED_LEN..header_len)?, direct, header_len })
    }
}

pub fn refused(random: &Random, reason: u8) -> Vec<u8> {
    let mut out = vec![REFUSED];
    out.extend(random);
    out.push(reason);
    out
}

/// The reason in a REFUSED answer to the HELLO with `random`.
pub fn parse_refused(datagram: &[u8], random: &Random) -> Option<u8> {
    let (reason, start) = datagram.split_last()?;
    (start.split_first()? == (&REFUSED, random.as_slice())).then_some(*reason)
}

/// One side of an encrypted connection.
pub struct SecureSession {
    random: Random,
    send_key: aead::SecretKey,
    recv_key: aead::SecretKey,
    next_counter: u64,
    received: ReplayWindow,
}

fn derive(key: &SessionKey, random: &Random, direction: &[u8]) -> aead::SecretKey {
    let mut out = [0; KEY_LEN];
    hkdf::Hkdf::<hkdf::SHA256>::derive_key(random, key, Some(direction), &mut out).expect("32 bytes is a valid HKDF length");
    aead::SecretKey::from(out)
}

fn nonce(counter: u64) -> aead::Nonce {
    let mut bytes = [0; 12];
    bytes[4..].copy_from_slice(&counter.to_le_bytes());
    aead::Nonce::from(bytes)
}

impl SecureSession {
    const TO_RELAY: &'static [u8] = b"nodetunnel-udp-v1 client to relay";
    const TO_CLIENT: &'static [u8] = b"nodetunnel-udp-v1 relay to client";

    /// The client side of a new connection, with a fresh random value.
    pub fn client(key: &SessionKey) -> Self {
        let mut random = Random::default();
        orion::util::secure_rand_bytes(&mut random).expect("the system has a random source");
        Self {
            random,
            send_key: derive(key, &random, Self::TO_RELAY),
            recv_key: derive(key, &random, Self::TO_CLIENT),
            next_counter: 0,
            received: ReplayWindow::default(),
        }
    }

    /// The relay side, from a client's first HELLO. Returns the packet inside
    /// it, or `None` if the client doesn't know `key`. The caller must allow
    /// each ticket only once: a second session with the same key and random
    /// value would repeat counters.
    pub fn accept(key: &SessionKey, hello: &Hello<'_>, datagram: &[u8]) -> Option<(Self, Vec<u8>)> {
        let mut session = Self {
            random: hello.random,
            send_key: derive(key, &hello.random, Self::TO_CLIENT),
            recv_key: derive(key, &hello.random, Self::TO_RELAY),
            next_counter: 0,
            received: ReplayWindow::default(),
        };
        let packet = session.open_after(hello.header_len, datagram, None)?;
        Some((session, packet))
    }

    pub fn random(&self) -> &Random {
        &self.random
    }

    pub fn seal(&mut self, packet: &[u8]) -> Vec<u8> {
        match packet.split_first() {
            Some((&kind, rest)) if kind < PAPERUDP_TYPES => self.seal_with(vec![SEALED + kind], rest),
            _ => self.seal_with(vec![WHOLE], packet),
        }
    }

    /// `ticket` must fit the 16-bit length; tickets have at most 1024 bytes.
    pub fn seal_hello(&mut self, ticket: &[u8], packet: &[u8]) -> Vec<u8> {
        self.seal_first(HELLO, ticket, packet)
    }

    /// DIRECT with a key from [`DirectPublicKey::seal`] for this session.
    pub fn seal_direct(&mut self, sealed_key: &[u8], packet: &[u8]) -> Vec<u8> {
        self.seal_first(DIRECT, sealed_key, packet)
    }

    fn seal_first(&mut self, kind: u8, ticket: &[u8], packet: &[u8]) -> Vec<u8> {
        let mut header = vec![kind];
        header.extend(self.random);
        header.extend(u16::try_from(ticket.len()).expect("tickets are short").to_be_bytes());
        header.extend(ticket);
        self.seal_with(header, packet)
    }

    fn seal_with(&mut self, header: Vec<u8>, packet: &[u8]) -> Vec<u8> {
        let counter = self.next_counter;
        // 2^64 packets never happen, but a repeated counter must be impossible.
        self.next_counter = counter.checked_add(1).expect("packet counter exhausted");

        let header_len = header.len();
        let mut out = header;
        // The low bits; `full_counter` gets the rest back.
        out.extend(u16::try_from(counter & 0xFFFF).expect("masked").to_be_bytes());
        let body = out.len();
        out.resize(body + packet.len() + TAG_LEN, 0);
        let (start, sealed) = out.split_at_mut(body);
        aead::ChaCha20Poly1305::seal(&self.send_key, &nonce(counter), packet, Some(&start[..header_len]), sealed)
            .expect("the buffer fits the packet and tag");
        out
    }

    /// The packet inside a SEALED or HELLO datagram. `None` if it is forged,
    /// damaged, repeated or very old.
    pub fn open(&mut self, datagram: &[u8]) -> Option<Vec<u8>> {
        match *datagram.first()? {
            WHOLE => self.open_after(1, datagram, None),
            kind if is_sealed(kind) => self.open_after(1, datagram, Some(kind - SEALED)),
            HELLO | DIRECT => {
                let hello = Hello::parse(datagram)?;
                (hello.random == self.random).then_some(())?;
                self.open_after(hello.header_len, datagram, None)
            }
            _ => None,
        }
    }

    /// `first_byte` goes back in front of the decrypted packet.
    fn open_after(&mut self, header_len: usize, datagram: &[u8], first_byte: Option<u8>) -> Option<Vec<u8>> {
        let (header, rest) = datagram.split_at_checked(header_len)?;
        let (counter, sealed) = rest.split_at_checked(COUNTER_LEN)?;
        let counter = self.received.full_counter(u16::from_be_bytes(counter.try_into().ok()?));
        if !self.received.is_new(counter) {
            return None;
        }
        let len = sealed.len().checked_sub(TAG_LEN)?;
        let start = usize::from(first_byte.is_some());
        // paperudp packets are never empty.
        if start + len == 0 {
            return None;
        }
        let mut packet = vec![0; start + len];
        aead::ChaCha20Poly1305::open(&self.recv_key, &nonce(counter), sealed, Some(header), &mut packet[start..]).ok()?;
        // Only now: a forged counter must not move the window.
        self.received.mark(counter);
        if let Some(byte) = first_byte {
            packet[0] = byte;
        }
        Some(packet)
    }
}

/// A relay's long-term key for DIRECT connections, kept in a file so
/// players can be given the public half with the address. Separate from the
/// key a relay makes for lobby tickets, which changes on every start.
pub struct DirectKey(KeyPair);

/// The public half, as players get it: 43 characters of base64url.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectPublicKey([u8; 32]);

type Hpke = ModeBase<DHKEM_X25519_SHA256_CHACHA20>;
const DIRECT_INFO: &[u8] = b"nodetunnel-direct-key-v1";
/// Session key and the client's clock, in Unix seconds.
const DIRECT_PLAIN_LEN: usize = KEY_LEN + 8;
/// What DIRECT carries in place of a ticket.
pub const DIRECT_SEALED_LEN: usize = 32 + DIRECT_PLAIN_LEN + TAG_LEN;

impl DirectKey {
    /// From 32 random bytes kept by the relay.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(KeyPair::derive(seed).expect("32 bytes are enough to derive a key"))
    }

    pub fn public_key(&self) -> DirectPublicKey {
        DirectPublicKey(self.0.public().as_ref().try_into().expect("X25519 public keys are 32 bytes"))
    }

    /// The session key and client clock (Unix seconds) sealed into a DIRECT
    /// with `random`. `None` if it wasn't sealed to this key for that hello.
    pub fn open(&self, sealed: &[u8], random: &Random) -> Option<(SessionKey, i64)> {
        if sealed.len() != DIRECT_SEALED_LEN {
            return None;
        }
        let (encapsulated, ciphertext) = sealed.split_at(32);
        let encapsulated = PublicKey::try_from(encapsulated).ok()?;
        let mut plain = [0; DIRECT_PLAIN_LEN];
        Hpke::base_open(&encapsulated, self.0.private(), DIRECT_INFO, ciphertext, random, &mut plain).ok()?;
        let (key, time) = plain.split_at(KEY_LEN);
        Some((key.try_into().ok()?, i64::from_be_bytes(time.try_into().ok()?)))
    }
}

impl DirectPublicKey {
    /// `None` unless it is a usable X25519 public key: some 32-byte values
    /// (all zeros, for one) are points no key agreement can use.
    pub fn parse(text: &str) -> Option<Self> {
        let key = Self(base64url_decode(text.trim())?.try_into().ok()?);
        key.seal(&[0; KEY_LEN], &[0; RANDOM_LEN], 0)?;
        Some(key)
    }

    pub fn to_text(&self) -> String {
        base64url_encode(&self.0)
    }

    /// Seals `key` and the client's clock for the DIRECT with `random`.
    /// `None` only for keys [`Self::parse`] refuses.
    pub fn seal(&self, key: &SessionKey, random: &Random, unix_time: i64) -> Option<Vec<u8>> {
        let public = PublicKey::try_from(self.0.as_slice()).ok()?;
        let mut plain = [0; DIRECT_PLAIN_LEN];
        plain[..KEY_LEN].copy_from_slice(key);
        plain[KEY_LEN..].copy_from_slice(&unix_time.to_be_bytes());
        let mut sealed = [0; DIRECT_PLAIN_LEN + TAG_LEN];
        let encapsulated = Hpke::base_seal(&public, DIRECT_INFO, &plain, random, &mut sealed).ok()?;
        let mut out = encapsulated.as_ref().to_vec();
        out.extend(sealed);
        Some(out)
    }
}

/// A fresh random session key, for DIRECT.
pub fn random_key() -> SessionKey {
    let mut key = SessionKey::default();
    orion::util::secure_rand_bytes(&mut key).expect("the system has a random source");
    key
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url without padding. Kept here so clients need no base64 crate.
pub fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut n) = (0u32, 0u32);
    for c in text.bytes() {
        let v = B64.iter().position(|&b| b == c)? as u32;
        bits = bits << 6 | v;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    // Leftover bits must be zero padding, at most 4 of them.
    (n < 6 && bits & ((1 << n) - 1) == 0).then_some(out)
}

const WORDS: usize = 16;
const WORDS_U64: u64 = WORDS as u64;

/// Remembers which of the last ~1000 counters arrived. UDP reorders packets,
/// so "higher than the last one" would drop good ones.
#[derive(Default)]
struct ReplayWindow {
    highest: u64,
    /// A ring of bits, indexed by counter.
    seen: [u64; WORDS],
}

impl ReplayWindow {
    /// The counter with these low 16 bits that is closest to the highest one
    /// seen (RFC 9000, appendix A.3).
    fn full_counter(&self, low: u16) -> u64 {
        const SPAN: u64 = 1 << 16;
        let candidate = self.highest & !(SPAN - 1) | u64::from(low);
        if candidate.saturating_add(SPAN / 2) <= self.highest && candidate <= u64::MAX - SPAN {
            candidate + SPAN
        } else if candidate > self.highest.saturating_add(SPAN / 2) && candidate >= SPAN {
            candidate - SPAN
        } else {
            candidate
        }
    }

    fn slot(counter: u64) -> (usize, u64) {
        let word = usize::try_from(counter / 64 % WORDS_U64).expect("below WORDS");
        (word, 1 << (counter % 64))
    }

    fn is_new(&self, counter: u64) -> bool {
        // Whole words are cleared at a time, so the oldest one is not usable.
        if counter / 64 + WORDS_U64 <= self.highest / 64 {
            return false;
        }
        let (word, bit) = Self::slot(counter);
        counter / 64 > self.highest / 64 || self.seen[word] & bit == 0
    }

    fn mark(&mut self, counter: u64) {
        let (from, to) = (self.highest / 64, counter / 64);
        for word in (from + 1..=to).take(WORDS) {
            self.seen[usize::try_from(word % WORDS_U64).expect("below WORDS")] = 0;
        }
        // After a jump of more than the ring, the loop has cleared all of it.
        self.highest = self.highest.max(counter);
        let (word, bit) = Self::slot(counter);
        self.seen[word] |= bit;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: SessionKey = [7; KEY_LEN];
    const TICKET: &[u8] = b"v4.public.ticket";

    fn connect() -> (SecureSession, SecureSession) {
        let mut client = SecureSession::client(&KEY);
        let hello = client.seal_hello(TICKET, b"first");
        let parsed = Hello::parse(&hello).unwrap();
        assert_eq!(parsed.ticket, TICKET);
        let (relay, packet) = SecureSession::accept(&KEY, &parsed, &hello).unwrap();
        assert_eq!(packet, b"first");
        (client, relay)
    }

    #[test]
    fn direct_hello_connects_with_the_relays_public_key_only() {
        let relay_key = DirectKey::from_seed(&[3; 32]);
        let public = DirectPublicKey::parse(&relay_key.public_key().to_text()).unwrap();

        let key = random_key();
        let mut client = SecureSession::client(&key);
        let sealed = public.seal(&key, client.random(), 1_800_000_000).unwrap();
        assert_eq!(sealed.len(), DIRECT_SEALED_LEN);
        let hello = client.seal_direct(&sealed, b"first");
        assert_eq!(hello[0], DIRECT);

        let parsed = Hello::parse(&hello).unwrap();
        assert!(parsed.direct);
        let (opened, time) = relay_key.open(parsed.ticket, &parsed.random).unwrap();
        assert_eq!((opened, time), (key, 1_800_000_000));
        let (mut relay, packet) = SecureSession::accept(&opened, &parsed, &hello).unwrap();
        assert_eq!(packet, b"first");
        // A repeat of the DIRECT, before the client heard back, still opens.
        assert_eq!(relay.open(&client.seal_direct(&sealed, b"again")).unwrap(), b"again");
        let down = relay.seal(b"\x02hi");
        assert_eq!(client.open(&down).unwrap(), b"\x02hi");
    }

    #[test]
    fn direct_hello_fails_for_another_relay_or_another_hello() {
        let relay_key = DirectKey::from_seed(&[3; 32]);
        let other = DirectKey::from_seed(&[4; 32]);
        let key = random_key();
        let client = SecureSession::client(&key);
        let sealed = relay_key.public_key().seal(&key, client.random(), 0).unwrap();
        assert!(other.open(&sealed, client.random()).is_none());
        // Moved to another hello's random value.
        assert!(relay_key.open(&sealed, &[9; RANDOM_LEN]).is_none());
        assert!(relay_key.open(&sealed[1..], client.random()).is_none());
        // The same seed is the same key, so the public half can be handed out.
        assert_eq!(DirectKey::from_seed(&[3; 32]).public_key(), relay_key.public_key());
    }

    #[test]
    fn base64url_round_trips_and_rejects_junk() {
        for len in 0..40 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let text = base64url_encode(&bytes);
            assert!(!text.contains('='));
            assert_eq!(base64url_decode(&text).unwrap(), bytes, "{len} bytes");
        }
        assert_eq!(base64url_encode(b"hello"), "aGVsbG8");
        assert!(base64url_decode("aGVsbG8=").is_none());
        assert!(base64url_decode("a+b/").is_none());
        assert!(base64url_decode("aGVsbG9").is_none(), "non-zero padding bits");
        assert_eq!(DirectPublicKey::parse("too short"), None);
        // 32 bytes, but zero is not a key anyone can agree on.
        assert_eq!(DirectPublicKey::parse(&base64url_encode(&[0; 32])), None);
    }

    #[test]
    fn both_directions_work_and_hide_the_content() {
        let (mut client, mut relay) = connect();
        let up = client.seal(b"\x02secret position");
        assert!(!up.windows(6).any(|w| w == b"secret"));
        assert_eq!(up.len(), 16 + SEALED_OVERHEAD);
        assert_eq!(up[0], SEALED + 2);
        assert_eq!(relay.open(&up).unwrap(), b"\x02secret position");
        let down = relay.seal(b"reply");
        assert_eq!(client.open(&down).unwrap(), b"reply");

        // A HELLO repeated because the answer was lost still gets through.
        let again = client.seal_hello(TICKET, b"again");
        assert_eq!(relay.open(&again).unwrap(), b"again");
    }

    #[test]
    fn every_first_byte_survives() {
        let (mut client, mut relay) = connect();
        for first in 0..=u8::MAX {
            let packet = [first, 9, 9];
            let sealed = client.seal(&packet);
            let extra = if first < 4 { SEALED_OVERHEAD } else { SEALED_OVERHEAD + 1 };
            assert_eq!(sealed.len(), packet.len() + extra, "first byte {first}");
            assert!(is_sealed(sealed[0]));
            assert_eq!(relay.open(&sealed).unwrap(), packet);
        }
        // A packet that is only its type byte; and nothing at all.
        let lone = client.seal(&[3]);
        assert_eq!(relay.open(&lone).unwrap(), [3]);
        let empty = client.seal(&[]);
        assert!(relay.open(&empty).is_none(), "paperudp packets are never empty");
    }

    #[test]
    fn counters_survive_wrapping_loss_and_reordering() {
        let (mut client, mut relay) = connect();
        let mut held = Vec::new();
        for i in 0u32..200_000 {
            let sealed = client.seal(&[1, 2, 3]);
            match i % 7 {
                // Lost.
                0 => {}
                // Arrives later, out of order.
                1 => held.push(sealed),
                _ => assert!(relay.open(&sealed).is_some(), "packet {i}"),
            }
            if held.len() == 20 {
                for late in held.drain(..).rev() {
                    assert!(relay.open(&late).is_some(), "late packet near {i}");
                }
            }
        }
        // A long silence: still fine up to half the 16-bit range.
        for _ in 0..30_000 {
            client.seal(&[1]);
        }
        assert!(relay.open(&client.seal(&[1])).is_some());
    }

    #[test]
    fn full_counter_picks_the_closest() {
        let mut w = ReplayWindow::default();
        assert_eq!(w.full_counter(0), 0);
        assert_eq!(w.full_counter(5), 5);
        assert_eq!(w.full_counter(0xFFFF), 0xFFFF, "nothing below zero");
        w.mark(0x1_0005);
        assert_eq!(w.full_counter(0x0006), 0x1_0006);
        assert_eq!(w.full_counter(0xFFF0), 0xFFF0, "just before the wrap");
        w.mark(0x1_FFF0);
        assert_eq!(w.full_counter(0x0002), 0x2_0002, "just after the wrap");
        assert_eq!(w.full_counter(0x8000), 0x1_8000);
        w.mark(u64::MAX - 3);
        assert_eq!(w.full_counter(0xFFFF), u64::MAX);
        assert_eq!(w.full_counter(0x0000), u64::MAX - 0xFFFF);
    }

    #[test]
    fn repeated_and_reflected_packets_are_dropped() {
        let (mut client, mut relay) = connect();
        let up = client.seal(b"fire");
        assert!(relay.open(&up).is_some());
        assert!(relay.open(&up).is_none(), "repeated");
        let next = client.seal(b"fire");
        assert!(client.open(&next).is_none(), "sent back to its sender");
    }

    #[test]
    fn any_changed_byte_is_noticed() {
        let mut client = SecureSession::client(&KEY);
        let hello = client.seal_hello(TICKET, b"first");
        for i in 0..hello.len() {
            let mut bad = hello.clone();
            bad[i] ^= 1;
            let accepted = Hello::parse(&bad).and_then(|h| SecureSession::accept(&KEY, &h, &bad));
            assert!(accepted.is_none(), "byte {i}");
        }
        for len in 0..hello.len() {
            let cut = &hello[..len];
            assert!(Hello::parse(cut).and_then(|h| SecureSession::accept(&KEY, &h, cut)).is_none());
        }

        let (mut client, mut relay) = connect();
        let sealed = client.seal(b"data");
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(relay.open(&bad).is_none(), "byte {i}");
        }
        assert!(relay.open(&sealed).is_some(), "failed attempts don't use up the counter");
    }

    #[test]
    fn a_stolen_ticket_is_useless_without_the_key() {
        let mut thief = SecureSession::client(&[8; KEY_LEN]);
        let hello = thief.seal_hello(TICKET, b"first");
        assert!(SecureSession::accept(&KEY, &Hello::parse(&hello).unwrap(), &hello).is_none());
    }

    #[test]
    fn connections_with_the_same_key_use_different_ones() {
        let (mut a, mut b) = (SecureSession::client(&KEY), SecureSession::client(&KEY));
        assert_ne!(a.seal(b"same"), b.seal(b"same"));
    }

    #[test]
    fn window_accepts_reordering_but_nothing_twice() {
        let mut w = ReplayWindow::default();
        let mut take = |c: u64| {
            let new = w.is_new(c);
            if new {
                w.mark(c);
            }
            new
        };
        assert!(take(0) && !take(0));
        assert!(take(5) && take(3) && !take(3) && !take(5));
        assert!(take(900) && take(4), "still in the window");
        assert!(take(2000) && !take(900) && !take(6), "too old");
        assert!(take(1999) && !take(1999));
        assert!(take(1_000_000) && take(999_500) && !take(999_500));
        assert!(take(u64::MAX) && !take(u64::MAX) && take(u64::MAX - 1));
    }

    #[test]
    fn window_matches_a_plain_set() {
        // Pseudo-random walk with jumps, against a slow but obvious model.
        let (mut w, mut seen) = (ReplayWindow::default(), std::collections::HashSet::new());
        let (mut x, mut base) = (12345u64, 0u64);
        for _ in 0..200_000 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            base += (x >> 60) * u64::from(x >> 33 & 7 == 0) * 20;
            let c = base + (x >> 40) % 900;
            if w.is_new(c) {
                w.mark(c);
                assert!(seen.insert(c), "{c} accepted twice");
            } else {
                assert!(seen.contains(&c) || c + 960 <= w.highest, "{c} refused, highest {}", w.highest);
            }
        }
    }

    #[test]
    fn refusals_need_the_right_random_value() {
        let msg = refused(&[1; RANDOM_LEN], REFUSED_USED);
        assert_eq!(parse_refused(&msg, &[1; RANDOM_LEN]), Some(REFUSED_USED));
        assert_eq!(parse_refused(&msg, &[2; RANDOM_LEN]), None);
        assert_eq!(parse_refused(&[], &[1; RANDOM_LEN]), None);
        assert_eq!(parse_refused(&msg[..5], &[1; RANDOM_LEN]), None);
    }
}
