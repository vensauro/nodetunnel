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
Put the lobby behind TLS: sessions are bearer tokens, and the keys that encrypt
game traffic pass through it.

### Encryption

Relays in `ticket` mode send a public key with their heartbeats. The lobby then
returns a `session_key` with each ticket, and the connection to the relay is
encrypted with it. There is nothing to set up. `session_key` is empty for relays
whose heartbeats the lobby doesn't get (only listed in `RELAYS`) and for older
relays; those connections are not encrypted.

## API

Errors are `{"error": "message"}` with a 4xx/5xx status. Authenticated calls
take `Authorization: Bearer <session>`.

| Call | Body | Returns |
|---|---|---|
| `POST /v1/auth/device/challenge` | `{app}` | `{challenge, expires_in}` |
| `POST /v1/auth/device/login` | `{app, challenge, public_key, signature}` | `{session, player_id, trust, expires_in}` |
| `POST /v1/auth/steam/login` | `{app, ticket}` | same, see Steam login |
| `POST /v1/auth/logout` 🔒 | | 204 |
| `GET /v1/rooms` 🔒 | | `{rooms: [{code, metadata, players, relay_id}]}` (public rooms of the session's app) |
| `POST /v1/rooms` 🔒 | | `{relay_id, relay_address, ticket, session_key, expires_in}`: host a new room |
| `POST /v1/rooms/{code}/join` 🔒 | | same, to join room `code` |
| `POST /v1/relays/heartbeat` | relay heartbeat, `X-Relay-Token` | `{revoked: [{player, app, reason}]}`: player bans for the relay to apply |
| `GET /health` | | `ok` |

### Admin API

Enabled by `ADMIN_TOKEN`; send it as `X-Admin-Token`. Meant for operators and
the control plane. Every change is written to the audit log with its actor.

| Call | Body / query | Returns |
|---|---|---|
| `GET /v1/admin/apps/{app}/policy` | | `{app, custom, policy}` (the default policy if none is set) |
| `PUT /v1/admin/apps/{app}/policy` | `{actor, policy}` | the stored policy |
| `DELETE /v1/admin/apps/{app}/policy?actor=` | | 204, back to `DEFAULT_POLICY` |
| `GET /v1/admin/apps/{app}/stats?days=` | 1 to 400, default 30 | `{enabled, players_now, days, limited_players}`, see Statistics |
| `GET /v1/admin/apps/{app}/steam` | | `{app, steam_app_id, updated_at, updated_by}`, never the key |
| `PUT /v1/admin/apps/{app}/steam` | `{actor, steam_app_id, web_api_key}` | 204 |
| `DELETE /v1/admin/apps/{app}/steam?actor=` | | 204, turns Steam login off |
| `GET /v1/admin/bans?app=&target=&all=&limit=` | | active bans (`all=true` adds lifted/expired) |
| `POST /v1/admin/bans` | `{scope, app?, target_kind, target, reason, author, expires_in_secs?}` | 201 + the ban |
| `DELETE /v1/admin/bans/{id}?actor=` | | 204, lifts it |
| `GET /v1/admin/audit?app=&limit=` | | newest first |

### Policy

Per app, JSON. A trust entry overrides `default` field by field; anything
missing is allowed / unlimited.

```json
{
  "providers": ["device"],
  "default": { "max_room_size": 16, "bandwidth_bytes_per_sec": 65536 },
  "trust": {
    "anonymous": { "can_host_public": false, "bandwidth_bytes_per_sec": 32768, "rooms_per_hour": 5 }
  }
}
```

| Field | Enforced by |
|---|---|
| `providers` | lobby: login providers the app accepts |
| `can_join`, `can_host`, `rooms_per_hour` | lobby: refuses the ticket |
| `can_host_public`, `max_room_size`, `bandwidth_bytes_per_sec` | relay, from the ticket's `lim` claim |

### Bans

- `scope`: `app` (needs `app`) or `global`.
- `target_kind`: `player` (`device:…`) or `ip` (an address or CIDR range).
- A player ban ends the player's sessions at once and refuses new logins and
  tickets. Relays learn about it from the next heartbeat reply and kick the
  player (`HEARTBEAT_INTERVAL_SECS` on the relay, 30 s by default).
- An IP ban refuses challenges and logins from that range.
- Players see "You are banned" (with the end date for temporary bans); the
  reason is only for moderators.
- Room bans are the host's (`NodeTunnelPeer.ban_peer`) and live on the relay.

### Statistics

Off unless `ANALYTICS=true`. Numbers per app and UTC day, oldest first:
`players`, `logins` (by provider), `tickets` (`host`, `join`),
`peak_players`, `bytes`, `rooms`, `bans`, and `disconnects`, `rejected`,
`limit_hits` (by reason). `limited_players` lists who hit limits most.

No IP addresses are stored with them. Rows naming a player are deleted after
30 days, the anonymous counters after 400.

### Device login

The device key is Ed25519; `public_key` and `signature` are base64url without
padding. The client signs the UTF-8 bytes of

```
gdrelay-device-login-v1\n{app}\n{challenge}
```

Challenges are bound to the app, last 60 s and work once. The player ID is
`device:` + the first 32 hex characters of `sha256(public_key)`. New devices
are rate-limited per IP; logging in again with a known key is not.

### Steam login

1. Set `PUBLIC_URL` to the address your game uses for the lobby, and
   `SECRETS_KEY` to a random string (`openssl rand -hex 32`).
2. Create a publisher Web API key in Steamworks and store it for your app:

   ```bash
   curl -X PUT https://lobby.example.com/v1/admin/apps/my-app/steam \
     -H "X-Admin-Token: $ADMIN_TOKEN" -H "Content-Type: application/json" \
     -d '{"actor": "me", "steam_app_id": 480, "web_api_key": "…"}'
   ```
3. Call `lobby.login_steam()` in the game.

`ticket` is the hex of a `GetAuthTicketForWebApi` ticket. Its identity must be
the first 24 hex characters of `sha256("nodetunnel-steam-v1\n" + host)`, where
`host` is the lowercase host of the lobby URL, with the port if the URL has
one. If every login fails with "Steam did not accept the login", check that
`PUBLIC_URL` has the same host as the URL in the game.

Players are `steam:<SteamID64>` with trust `platform_owner`. To require
Steam, set the app's policy to `"providers": ["steam"]`.

## Storage

Devices and sessions live in SQLite (`DATABASE_URL`); session tokens are
stored hashed, Steam keys encrypted. Relays and their rooms are kept in memory and rebuilt from
heartbeats, which relays send every 30 s and within a second of a room
change.
