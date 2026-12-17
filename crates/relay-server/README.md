# NodeTunnel Relay Server

A lightweight, Rust-based relay server designed for Godot multiplayer games.

## Setup:
```bash
# from the repository root
cargo build --release -p relay-server

#Linux
RELAY_ID=LOCAL ALLOWED_VERSIONS=1.1.0_beta,1.3.0_beta UDP_BIND_ADDRESS=0.0.0.0:8080 ./target/release/relay-server

#Windows
set RELAY_ID=LOCAL
set ALLOWED_VERSIONS=1.1.0_beta,1.3.0_beta
set UDP_BIND_ADDRESS=0.0.0.0:8080
target\release\relay-server.exe
```

The server reads `.env` and `config.toml` from the directory it is started in.

## Alternatively you can run it through docker
```bash
cd crates/relay-server
docker compose up -d --build
```

## Configuration:
```bash
cp .env.example .env
```
Then edit the `.env` as required. Once you have an app ID you should add it to the `WHITELIST` (this is also where you change the port). An empty `WHITELIST` rejects every app; `WHITELIST=*` allows any app ID.

`AUTH_MODES` picks how clients get in, and modes combine:

- `open`: any app ID, no whitelist. For LAN and private relays.
- `app_id` (default): app IDs on the whitelist.
- `ticket`: tickets signed by an issuer listed in `TICKET_ISSUERS`, for public relays. Needs `RELAY_ID`, because a ticket only works on the relay it names. Make an issuer key and test tickets with:

```bash
cargo run -p nodetunnel-ticket -- keygen
cargo run -p nodetunnel-ticket -- sign --key env:SECRET --issuer lobby --relay <RELAY_ID> --app <app_id>
```

With a [lobby](../lobby/README.md), connections made with tickets are encrypted.

Without a lobby, set `ENCRYPTION_KEY_FILE=/data/relay.key`. The relay makes a key there on first start (keep the file, and back it up: a new key means every player needs the new public key) and logs its public half: `players without a lobby can encrypt with relay key c8DQ…`. Players pass that to `connect_to_relay(address, app_id, relay_key)`, and their `open`/`app_id` connection is encrypted. Without the key file, or without the key on the player's side, those connections are not encrypted.

`REQUIRE_ENCRYPTION=true` ignores all unencrypted traffic, which also keeps unencrypted packets from faked addresses from using up sessions. It needs `ENCRYPTION_KEY_FILE`, or `AUTH_MODES=ticket` and `HEARTBEAT_ENDPOINT`. Tickets made with `sign` carry no key, so they stop working with it. Anyone with the public key can still open sessions from faked addresses, up to 500 new connections per second, so the key doesn't stop that kind of flood; it stops reading and tampering.

See [docs/design/player-auth.md](../../docs/design/player-auth.md).

---

Dont forget to portforward the used port (default:8080/udp) on the device hosting this server (which may require using an external panel for hosting services such as AWS, Oracle etc.)

## License
MIT. See [LICENSE](LICENSE).
