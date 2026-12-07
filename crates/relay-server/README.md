# NodeTunnel Relay Server

A lightweight, Rust-based relay server designed for Godot multiplayer games.

## Setup:
```bash
# from the repository root
cargo build --release -p relay-server

#Linux
RELAY_ID=LOCAL ALLOWED_VERSIONS=1.1.0_beta,1.2.0_beta UDP_BIND_ADDRESS=0.0.0.0:8080 ./target/release/relay-server

#Windows
set RELAY_ID=LOCAL
set ALLOWED_VERSIONS=1.1.0_beta,1.2.0_beta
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

---

Dont forget to portforward the used port (default:8080/udp) on the device hosting this server (which may require using an external panel for hosting services such as AWS, Oracle etc.)

## License
MIT. See [LICENSE](LICENSE).
