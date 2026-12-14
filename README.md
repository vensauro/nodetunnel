# Godot Relay (NodeTunnel fork)

Self-hosted relay for Godot's high-level multiplayer API: a Rust UDP relay
server, a Rust GDExtension plugin, and a control plane. Hard fork of
[NodeTunnel](https://github.com/NodeTunnel).

## Making a game

1. `docker compose -f compose.dev.yml up --build` starts a lobby and a relay
   on this machine.
2. Open [examples/starter](examples/starter/README.md) in Godot (run
   `scripts/build.sh` or `scripts\build.bat` first to put the addon in it), or
   download `nodetunnel-starter.zip` from the releases, which has it already.
3. Run two copies, host in one and join with the room code in the other.

## Layout

```
Cargo.toml                 Cargo workspace (one lockfile, one target/)
crates/
  protocol/                nodetunnel-protocol: packets + serialization, shared by server and plugin
  relay-server/            relay-server binary, Dockerfile, docker-compose, .env.example
  godot-plugin/            nodetunnel cdylib: NodeTunnelPeer GDExtension
  voice/                   nodetunnel-voice: Opus encode/decode and resampling (no Godot types)
addons/nodetunnel/         the Godot addon shipped to games (.gdextension, plugin.cfg, bin/)
examples/dev/              Godot project for developing the addon (headless tests)
examples/starter/          starter game: menu, rooms, players, chat; copy it to begin a game
compose.dev.yml            lobby + relay for local development
apps/control-plane/        dashboard: accounts, app IDs, relay app validation (Node)
scripts/                   build.sh / build.bat: build the plugin and install it
docs/                      plugin usage docs
.github/workflows/         relay-server.yml, plugin-build.yml
```

Upstream names (`NodeTunnel`, `NodeTunnelPeer`, `addons/nodetunnel`) are still
in the code until the rename to Godot Relay / gdrelay.

## Development

```bash
cargo test -p relay-server -p nodetunnel-protocol -p nodetunnel-voice
```

The voice crate builds libopus from source, so it needs `cmake` and a C
compiler.

Build the plugin and copy it into `addons/` and `examples/dev/`:

```bash
scripts/build.sh
```

Then open `examples/dev/project.godot` in Godot. On Windows use
`scripts\build.bat`.

Run a relay locally:

```bash
cp crates/relay-server/.env.example crates/relay-server/.env
cd crates/relay-server && cargo run
```

End-to-end smoke test: two headless Godot processes (host and client) talk
through a real relay. The relay must allow app ID `smoke_test` and the
plugin's protocol version:

```bash
UDP_BIND_ADDRESS=0.0.0.0:18080 WHITELIST=smoke_test ALLOWED_VERSIONS=1.3.0_beta cargo run -p relay-server
```

```bash
godot --headless --path examples/dev --import
godot --headless --path examples/dev --script res://smoke_test/smoke_test.gd -- host 127.0.0.1:18080 /tmp/code.txt &
godot --headless --path examples/dev --script res://smoke_test/smoke_test.gd -- client 127.0.0.1:18080 /tmp/code.txt
```

Both exit 0 on success. The test covers auth, hosting, the room list, joining,
an RPC round trip and a kick. From Windows against a relay running in WSL2,
use the WSL IP (`hostname -I`) instead of `127.0.0.1`.

Voice loopback (no relay needed): a test tone goes through Opus and back at
the project's mix rate. Exits 0 on success.

```bash
godot --headless --path examples/dev --script res://voice/loopback_test.gd
```

Voice through a relay: host and client each send a test tone and check they
hear the other's. The relay must allow app ID `voice_test`:

```bash
UDP_BIND_ADDRESS=0.0.0.0:18080 WHITELIST=voice_test ALLOWED_VERSIONS=1.3.0_beta cargo run -p relay-server
```

```bash
godot --headless --path examples/dev --script res://voice/relay_voice_test.gd -- host 127.0.0.1:18080 /tmp/voice &
godot --headless --path examples/dev --script res://voice/relay_voice_test.gd -- client 127.0.0.1:18080 /tmp/voice
```

To hear it, run `examples/dev` with headphones on. Its main scene offers the
loopback demo (microphone level, bitrate, latency, effects) and a voice chat
demo: run it in two windows, host in one and join with the code in the other.

Plugin API: [docs/godot-plugin.md](docs/godot-plugin.md).
Planned player auth, tickets, limits and bans: [docs/design/player-auth.md](docs/design/player-auth.md).
Self-hosting the relay: [crates/relay-server/README.md](crates/relay-server/README.md).

## Porting an upstream fix

The fork no longer tracks upstream. Upstream history is kept (imported with
`git subtree`), so `git log` and `git blame` reach back to the original
commits. Upstream fixes are ported one commit at a time. Upstream's files
live at different paths here, so apply each change by hand at the
matching path:

| Upstream repo and path | Here |
|---|---|
| `relay-server`: `src/protocol/*`, `godot-plugin`: `src/src/protocol/*` | `crates/protocol/src/*` |
| `relay-server`: `src/*` | `crates/relay-server/src/*` |
| `godot-plugin`: `src/src/*` | `crates/godot-plugin/src/*` |
| `godot-plugin`: `addons/*` | `addons/*` |

```bash
git fetch https://github.com/NodeTunnel/relay-server main
git log --oneline HEAD..FETCH_HEAD
git show <sha>          # then apply the change by hand at the paths above
```

## License

MIT, see [LICENSE](LICENSE). Original work © 2026 NodeTunnel.
