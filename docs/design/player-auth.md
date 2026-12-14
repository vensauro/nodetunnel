# Player auth, tickets, limits and bans: design

Status: milestones 1 to 5 and 7 are implemented (Dec 2026); the rest is a plan.

## Problem

Today a client proves nothing about itself. It sends an app ID, and the app
ID is a string inside every copy of the game. Anyone who extracts it can use
the relay as a free proxy. Players can't be told apart, so per-player limits
and bans are impossible.

## Rule zero: the relay never depends on the lobby

Everything below is optional. A game built on this suite must keep working
on a LAN, on a self-hosted relay, and after the official lobby is gone,
whether shut down, unpaid or unreachable.

1. **The relay decides how it trusts clients.** Auth is a relay setting, not
   a build-time property of the game:

   | `AUTH_MODES` | Who can connect | Meant for |
   |---|---|---|
   | `open` | Anyone with a well-formed app ID. Hosts vet joiners with `join_validation`. | LAN, the embedded "host on my PC" relay, friends' self-hosted relays |
   | `app_id` | Clients sending a whitelisted app ID (today's behavior) | Simple self-hosting, older clients |
   | `ticket` | Clients with a ticket signed by a trusted issuer | Public relays |

   Modes combine: `AUTH_MODES=ticket,app_id` accepts either. The embedded
   relay defaults to `open`. A public relay running `open` logs a warning at
   startup, and the traffic limits still apply.

2. **Tickets are checked offline.** A relay trusts a list of issuer public
   keys (`TICKET_ISSUERS=<name>:<ed25519 pubkey>,...`). It never calls the
   lobby to check a ticket, so a lobby outage doesn't kick anyone out of a
   running game.

3. **Anyone can be an issuer.** The lobby is open source, and an issuer is
   just a keypair (`nodetunnel-ticket keygen`). A community can run its own
   lobby and its own relays that trust it, without asking us.

4. **No phone-home.** Neither the relay nor the plugin contacts anything the
   operator didn't configure. Heartbeats and analytics are off unless an
   endpoint is set. There is no license check and no remote kill switch.

5. **Games should expose the server choice.** Recommended game UI:
   "Official servers / Custom relay address / LAN". The plugin API makes all
   three the same few calls, so offering them costs the game developer
   almost nothing. The docs will say so prominently.

## Overview

```
 Game ──(1) login with proof──────────────► Lobby  ──► Identity provider
      ◄─(2) session + player ID ───────────        (steam, device, account, …)
      ──(3) create/join room ──────────────►
      ◄─(4) ticket + relay address ────────  signs with issuer private key
      ──(5) UDP connect with ticket ───────► Relay  verifies with issuer public key
                                             Relay ──(6) heartbeat, counters──► Lobby
                                             Relay ◄─    bans, policy updates ─
```

## Identity providers (lobby)

All login methods sit behind one interface, so adding a platform later
doesn't touch tickets, relays or the game API.

```rust
trait IdentityProvider {
    /// "steam", "device", "account", "epic", "play_integrity", ...
    fn id(&self) -> &'static str;

    /// Checks the proof the client sent and returns who it is.
    async fn verify(&self, app: &AppConfig, proof: &Proof) -> Result<VerifiedIdentity, AuthError>;
}

struct VerifiedIdentity {
    provider: String,        // "steam"
    subject: String,         // stable ID within the provider: steamid, device key hash, account id
    display_name: Option<String>,
    trust: TrustLevel,
    attributes: Map,         // e.g. owns_app = true, platform = "windows"
}

enum TrustLevel {
    Anonymous,       // device ID only
    Account,         // an account we or an OAuth provider manage
    Attested,        // the platform vouches the app is genuine (Play Integrity, App Attest)
    PlatformOwner,   // the platform vouches the user owns the game (Steam, Epic, console)
}
```

The player ID used everywhere else is `provider:subject`, for example
`steam:76561198000000000` or `device:3f9a…`.

| Provider | Proof from the client | Lobby checks | Trust | When |
|---|---|---|---|---|
| `device` | Signature of a lobby nonce with the device key | Signature matches the registered public key | Anonymous | **first** |
| `account` | Email/password session or OAuth (Discord, Google, GitHub) | Session or OAuth token | Account | after device |
| `steam` | `GetAuthTicketForWebApi` ticket (GodotSteam) | Steam Web API `AuthenticateUserTicket`, then app ownership | PlatformOwner | first platform |
| `epic` | EOS Connect ID token (JWT) | JWT signature against Epic's keys, app/deployment IDs | PlatformOwner | later |
| `play_integrity` | Integrity token | Google Play Integrity API verdict | Attested | later (Android) |
| `app_attest` | App Attest assertion | Apple App Attest / DeviceCheck | Attested | later (iOS) |
| console | Platform token (PSN, Xbox, Nintendo) | Platform service (SDK access is under NDA) | PlatformOwner | only if a game ships there |

Each app picks, in the dashboard, which providers it accepts and the minimum
trust needed for each action (for example "anyone can join, only
`Account`+ can host public rooms").

### Anonymous device ID (the first provider)

- On first run the plugin creates an Ed25519 keypair and stores it in
  `user://` (the game can pick another location). Device ID = hash of the
  public key.
- Login is challenge-response: the lobby sends a nonce, and the client signs
  it. Knowing someone's device ID isn't enough to log in as them.
- New device registrations are rate-limited per IP. An optional small
  proof-of-work makes mass-creating identities cost CPU.
- Deleting the key file creates a new player, which is acceptable for
  anonymous play. Bans on anonymous IDs are therefore weak, and the docs say
  so.

### Steam

- The plugin asks GodotSteam for a Web API ticket (`login_steam()`), the
  lobby checks it with `AuthenticateUserTicket` and then
  `CheckAppOwnership`. Family Sharing, free weekends and PC cafés count as
  owning the game.
- **Tickets are bound to one lobby.** Steam tickets carry an identity, and
  ours is a hash of the lobby's host as the game sees it. With a fixed name,
  any community lobby could pass a player's ticket on to the official lobby
  and log in as them. The lobby needs `PUBLIC_URL` for this.
- Each app has its own Steam app ID and publisher key, set through the admin
  API. Keys are encrypted in the database with `SECRETS_KEY` and never
  returned.
- A ban also applies to accounts borrowing the game from the banned player,
  from their next login. Players the publisher banned on Steam are refused.
  VAC bans are ignored.
- Ownership is checked at login, so a refund takes effect when the session
  ends (`SESSION_TTL_SECS`).

## Tickets

A ticket is a short, signed statement from an issuer: "this player may join
this room on this relay, for the next minute".

- Format: PASETO `v4.public` (Ed25519), via the `pasetors` crate. The
  standard format is easier to check from other languages than a custom one.
- Claims:

  | Claim | Meaning |
  |---|---|
  | `iss` | Issuer name, which picks the public key |
  | `aud` | Target relay ID (`RELAY_ID`). A ticket is useless on any other relay. |
  | `sub` | Player ID, `provider:subject` |
  | `app` | App ID |
  | `room` | Room code, or `create` for a host |
  | `trust` | Trust level |
  | `lim` | Optional per-player limits (see Limits) |
  | `exp` | Expiry, about 60 s after issue |
  | `jti` | Unique ID. The relay rejects reuse until `exp`. |
  | `key` | UDP session key, encrypted to the relay's X25519 key (see Encryption) |

- **The client never holds a signing key.** Knowing the format doesn't let
  anyone forge a ticket; that needs the issuer's private key.
- Relays need only the issuer's public key, so community relays can be
  trusted without sharing anything secret.
- Key rotation: `TICKET_ISSUERS` can list several keys per issuer, and the
  lobby signs with the newest.

### Encryption

Connections made with a lobby's ticket are encrypted between the player and
the relay. The relay reads the traffic, so this is not end-to-end.

1. Each relay in `ticket` mode makes an X25519 key when it starts and sends
   the public half in its heartbeats. It is never stored, so recorded traffic
   can't be decrypted once the relay has restarted, even by someone who then
   takes over the machine.
2. With each ticket the lobby makes a random 32-byte session key. The player
   gets it over HTTPS as `session_key`; the relay gets it in the ticket's `key`
   claim, sealed with HPKE (RFC 9180) and bound to the `jti`.
3. The client's first datagrams (`HELLO`) carry the ticket, a random value and
   an encrypted packet. The relay checks the ticket, opens the key, decrypts
   the packet, and only then creates a session.
4. From then on every datagram, including acks and resends, is sealed with
   ChaCha20-Poly1305: 18 bytes more each. Keys per direction come from the
   session key and the client's random value (HKDF-SHA256), the nonce is a
   counter, and repeated datagrams are dropped.

```mermaid
sequenceDiagram
    participant R as Relay
    participant L as Lobby
    participant C as Client
    R->>L: heartbeat with X25519 public key
    C->>L: ask for a room (HTTPS)
    L->>L: new session key, sealed to the relay's key with HPKE
    L->>C: ticket (sealed key inside) + session_key
    C->>R: HELLO: ticket, random, encrypted packet
    R->>R: verify ticket, open key, decrypt
    R-->>C: SEALED datagrams both ways
```

The wire format is in `crates/protocol/src/secure.rs`:

```text
paperudp packet          | type | header and payload ............ |
                           0-3
SEALED                   | 0x14+type | counter | encrypted header and payload | tag |
                             1 byte    2 bytes                                  16 bytes
```

- The type byte of the paperudp packet is folded into SEALED's own, so it
  isn't sent twice. Packets that don't start with 0 to 3 go as `WHOLE` (0x11),
  one byte more.
- Only the low 16 bits of the 64-bit counter are sent; the receiver takes the
  full value closest to the highest it has seen, as QUIC does. The nonce uses
  all 64 bits, so a wrong guess just fails to decrypt. It takes 32768 lost
  datagrams in a row, long past the idle timeout.
- The 16-byte tag stays whole: it is what makes forged or changed datagrams
  fail.

For comparison: WebRTC's SRTP adds about 10 to 20 bytes, DTLS 1.3 and QUIC
about 20 to 30, WireGuard 32. On a 120-byte voice frame plus 28 bytes of IP
and UDP headers, 18 bytes is 12%; on 400 bytes, 4%. Packing voice and state
for the same tick into one datagram saves more than that, since each datagram
saved is 46 bytes.

Measured on a Ryzen 5 5600X, one core: sealing and opening take 0.4 to 1.3 µs
for 40 to 400 bytes, a new connection about 100 µs (the HPKE open), and each
encrypted session about 224 bytes of memory.

- A ticket with a `key` is refused on an unencrypted connection. Otherwise
  someone reading the network could copy it and use it first. A copied
  `HELLO` gives no access without the session key.
- Packets from faked addresses can't disturb an encrypted session: what doesn't
  decrypt is ignored.
- `REQUIRE_ENCRYPTION=true` makes a relay ignore everything unencrypted, so
  faked addresses can't fill its session table either.

**Without a lobby (DIRECT, Dec 2026).** A relay with `ENCRYPTION_KEY_FILE`
keeps a long-term X25519 key and logs its public half; players get it with
the address and pass it to `connect_to_relay`. The client makes the session
key itself and seals it to that key with HPKE, together with its clock, in a
`DIRECT` datagram (0x13), laid out like `HELLO` with the sealed key in place
of the ticket. The HPKE associated data is the hello's random value, so a
sealed key can't be moved to another hello. The relay refuses a clock more
than 5 minutes off and remembers each DIRECT's random value until then, so a
copy can't start a second session with the same keys; that cache is separate
from the tickets', so a flood of DIRECTs can't lock out lobby players. From
there it is the same session as with a ticket. Differences: the key file is
long-lived, so someone who later steals it can decrypt recorded traffic
(tickets' relay keys change on every start), and anyone with the public key
can make valid DIRECTs, so `REQUIRE_ENCRYPTION` with a key file doesn't stop
session floods from faked addresses (500 new connections per second at
most). A stateless cookie answer under load would, and is the next step if
it matters. Refusal codes: 5 (relay has no key), 6 (wrong key, clock, or a
copy).
- The relay looks at 500 `HELLO`s per second at most, because each costs a
  signature check. A flood above that slows new connections down; existing
  ones are unaffected.
- Refusals (`REFUSED`) can't be authenticated, since there is no shared key
  yet. Someone who can read the traffic could fake one, or send a copied `HELLO`
  first, and stop a connection from starting. They can't join or listen in.

Not covered: `open` and `app_id` connections, which have no lobby to hand out
keys (a Noise handshake is the option in the voice design), and sessions that
survive a change of the player's address.

### Relay changes

- New packet `AUTHENTICATE_TICKET { ticket }` next to the existing
  `AUTHENTICATE { app_id, version }`. Which ones are accepted depends on
  `AUTH_MODES`.
- On success the relay records `sub` and `trust` on the client.
  `ClientState::Authenticated` gains a `player: Option<PlayerId>` field
  (`None` in `open`/`app_id` modes).
- Used `jti`s are kept in a map until they expire, which is small because
  tickets live for a minute.

## Limits

Policy is defined in the lobby, per app and per trust level. Relays enforce
it without a database:

- **In the ticket** (`lim` claim): per-player bandwidth, max room size,
  whether this player may host.
- **In relay config** (no lobby needed): today's global, per-client, daily
  and session limits, plus defaults for players whose ticket has no `lim`.
- **In the lobby**: rate of logins, ticket requests and room creation per
  player, device and IP; concurrent sessions per player; daily bytes per
  player and per app (from relay counters).

Example app policy (stored per app in the lobby, set through its admin API;
the dashboard will edit it later):

```json
{
  "providers": ["device", "steam"],
  "default": { "max_room_size": 16 },
  "trust": {
    "anonymous":      { "can_host_public": false, "bandwidth_bytes_per_sec": 32768, "rooms_per_hour": 5 },
    "platform_owner": { "bandwidth_bytes_per_sec": 65536, "rooms_per_hour": 60 }
  }
}
```

## Bans

| Scope | Who sets it | Effect |
|---|---|---|
| Room | Host (kick + "ban from this room") | Relay refuses that player in that room until it closes |
| App | Game developer (dashboard) | Lobby stops issuing tickets for that player in that app |
| Global | Relay/lobby operator | Lobby stops issuing tickets in all apps; relays drop live sessions |

- A ban targets a player ID, a device, or (short-lived, for abuse waves) an
  IP or range. It has a reason, an author, an expiry and an audit-log entry.
- Bans are enforced at the lobby first (no ticket is issued). For players
  already connected, the lobby's reply to each relay heartbeat includes a
  revocation list, and the relay kicks matching sessions. Without a lobby
  (`open`/`app_id` modes), only room bans and a local `BANNED_IPS` list
  apply.

## Analytics

Off by default on both sides: a relay reports only to the
`HEARTBEAT_ENDPOINT` its operator sets, and a lobby stores statistics only
with `ANALYTICS=true`, in its own database.

- Relays send counters per app with the heartbeat: current players, rooms
  created, bytes of game data, disconnects and rejected connections by
  reason, limit hits (with player IDs for ticket clients). Counters go in
  numbered batches that are resent until delivered, and the lobby ignores
  repeats, so an outage neither loses nor doubles them. They count for the
  day they arrive.
- The lobby counts logins per provider, tickets, bans and its own limit hits.
- The dashboard has a page per app with per-day charts: daily players by
  provider, peak concurrent players, bandwidth, and totals for disconnects,
  rejections and limits, plus the players who hit limits most. It reads them
  from the lobby's admin API (`LOBBY_URL`, `LOBBY_ADMIN_TOKEN`).
- Privacy: no IP addresses, and no event log. The only personal data is
  "player X was active in app Y on day Z, and hit N limits", deleted after
  30 days. The counters per app and day name nobody and are kept 400 days.
  Per-player export and delete comes with account players (milestone 6).
- Daily players are those who logged in or got a ticket from the lobby.
  Relays in `open` or `app_id` mode only add to the other numbers. The peak
  is sampled at each heartbeat.

## Plugin API (Godot)

```gdscript
# Official servers, with a lobby
var lobby := NodeTunnelLobby.new("https://lobby.example.com", APP_ID)
await lobby.login_device()                       # anonymous, first provider
# await lobby.login_steam()                      # with GodotSteam
var room := await lobby.create_room()
peer.connect_with_ticket(room.relay_address, room.ticket, room.session_key)

# Self-hosted relay or LAN: no lobby at all
peer.connect_to_relay("192.168.0.10:8080", APP_ID)   # app_id or open mode
```

(Classes keep the `NodeTunnel` prefix until the gdrelay rename.)

The lobby is a separate class. `NodeTunnelPeer` keeps working without it.

## Milestones

1. **Relay auth modes + ticket checking** (done). `AUTH_MODES`,
   `TICKET_ISSUERS`, `AUTHENTICATE_TICKET`, `jti` replay cache, room grants
   (`room` claim), and the `nodetunnel-ticket` crate with a `keygen`/`sign`
   CLI. Plugin: `connect_with_ticket`. Tested end to end with tickets signed
   by the CLI.
2. **Lobby service with the `device` provider** (done). `crates/lobby`:
   device challenge/login, sessions, create/join/list rooms → tickets,
   relays and rooms learned from relay heartbeats (sent within a second of
   a room change). Plugin: `NodeTunnelLobby` (GDScript) and
   `NodeTunnelDeviceKey`. See `crates/lobby/README.md`.
3. **Limits and bans** (done). Per-app policy in the lobby (admin API,
   audit log), the `lim` claim (bandwidth, room size, hosting) enforced by
   relays, room bans (`ban_peer`), app/global player and IP bans in the
   lobby, revocations in heartbeat replies, `BANNED_IPS` on relays.
4. **Analytics** (done). Usage counters in relay heartbeats, daily
   statistics in the lobby, a statistics page per app in the dashboard.
5. **Steam provider** (done). `login_steam()` in the plugin, per-app Steam
   settings in the lobby's admin API.
6. **`account` provider** (email + OAuth).
7. **Ticket-carried session keys** (done). Connections with a lobby's ticket
   are encrypted; `REQUIRE_ENCRYPTION` on relays.
8. Epic, Play Integrity, App Attest, consoles as games need them.

## Decisions (Dec 2026)

- **The relay keeps its UDP room list** (`REQ_ROOMS`) for lobby-less
  `open`/`app_id` relays. With a lobby, the room browser is served over
  HTTP by the lobby.
- **The lobby is its own service, written in Rust** (`crates/lobby`), not
  part of `apps/control-plane`. Player traffic scales separately from the
  developer dashboard, a busy lobby can't slow the dashboard down, and it
  shares the `ticket` crate with the relay. The control plane stays the
  place where developers manage apps, policies and bans, and the lobby reads
  that data. Self-hosters run one more container; the compose file ships
  both.
- **Tickets travel as a bytes field capped at 1024 bytes**, not a protocol
  string (strings are capped at 256 bytes). A typical ticket is ~350 bytes
  (~600 with a session key), and the whole `AUTHENTICATE_TICKET` packet or
  `HELLO` stays under 1200 bytes, so it is never fragmented.
- **Rooms are learned from relays, not reported by hosts.** Relay
  heartbeats carry the room list (code, app, public, metadata, player
  count, host player), and are sent within a second of a change. The relay
  is the source of truth, so a client can't advertise a room that doesn't
  exist. The lobby keeps relays and rooms in memory and rebuilds them from
  heartbeats after a restart; devices and sessions are in SQLite. Running
  several lobby instances needs a shared store for both (later).
- **Policy is JSON, edited through the lobby's admin API** (`X-Admin-Token`)
  until the dashboard grows a policy page. The control plane will call the
  same API.
- **Ban reasons stay private.** Players see "You are banned" and, for a
  temporary ban, its end; the reason and author are for moderators and the
  audit log.
- **Room bans key on the player ID** when the client has a ticket, and on
  the IP address otherwise.
- **Revocations are bans from the last `REVOCATION_WINDOW_SECS`** (6 h),
  sent in every heartbeat reply. Older bans need no revocation: the player
  got no ticket since, and relay sessions end after `MAX_SESSION_SECS`.
- Device bans are player bans for now: with only the `device` provider a
  player is a device. Linking devices to accounts comes with that provider.
- Room passwords (milestone 1 in the first draft) are left out of milestone
  1. Hosts can already reject joins with `join_validation`, checking
  whatever the joiner sent as metadata. A relay-enforced password comes
  later if needed.
