# NodeTunnel lobby

Logs players in and hands out signed tickets for relays in `ticket` mode.
Optional: relays in `open` or `app_id` mode never need it. Design:
[docs/design/player-auth.md](../../docs/design/player-auth.md).

## Run

```bash
cargo run -p nodetunnel-ticket -- keygen     # once: the lobby's issuer key
cp crates/lobby/.env.example crates/lobby/.env   # fill in ISSUER_SECRET_KEY, APPS, RELAY_TOKEN
cargo run -p nodetunnel-lobby
```

Point relays at it:

```
AUTH_MODES=ticket
TICKET_ISSUERS=lobby:k4.public.…        # the public key from keygen
RELAY_ID=relay-1
PUBLIC_ADDRESS=relay.example.com:8080
HEARTBEAT_ENDPOINT=https://lobby.example.com/v1/relays/heartbeat
HEARTBEAT_TOKEN=<the lobby's RELAY_TOKEN>
```

[docker-compose.yml](docker-compose.yml) runs a lobby and a relay that trusts it.
Put the lobby behind TLS; sessions are bearer tokens.

## API

Errors are `{"error": "message"}` with a 4xx/5xx status. Authenticated calls
take `Authorization: Bearer <session>`.

| Call | Body | Returns |
|---|---|---|
| `POST /v1/auth/device/challenge` | `{app}` | `{challenge, expires_in}` |
| `POST /v1/auth/device/login` | `{app, challenge, public_key, signature}` | `{session, player_id, trust, expires_in}` |
| `POST /v1/auth/logout` 🔒 | | 204 |
| `GET /v1/rooms` 🔒 | | `{rooms: [{code, metadata, players, relay_id}]}` (public rooms of the session's app) |
| `POST /v1/rooms` 🔒 | | `{relay_id, relay_address, ticket, expires_in}`: host a new room |
| `POST /v1/rooms/{code}/join` 🔒 | | same, to join room `code` |
| `POST /v1/relays/heartbeat` | relay heartbeat, `X-Relay-Token` | 204 |
| `GET /health` | | `ok` |

### Device login

The device key is Ed25519; `public_key` and `signature` are base64url without
padding. The client signs the UTF-8 bytes of

```
gdrelay-device-login-v1\n{app}\n{challenge}
```

Challenges are bound to the app, last 60 s and work once. The player ID is
`device:` + the first 32 hex characters of `sha256(public_key)`. New devices
are rate-limited per IP; logging in again with a known key is not.

## Storage

Devices and sessions live in SQLite (`DATABASE_URL`); session tokens are
stored hashed. Relays and their rooms are kept in memory and rebuilt from
heartbeats, which relays send every 30 s and within a second of a room
change.
