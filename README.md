# Godot Relay (NodeTunnel fork)

Self-hosted relay for Godot's high-level multiplayer API: a Rust UDP relay
server, a Rust GDExtension plugin, and a control plane. Hard fork of
[NodeTunnel](https://github.com/NodeTunnel).

## Layout

```
Cargo.toml                 Cargo workspace (one lockfile, one target/)
crates/
  protocol/                nodetunnel-protocol: packets + serialization, shared by server and plugin
  relay-server/            relay-server binary, Dockerfile, docker-compose, .env.example
  godot-plugin/            nodetunnel cdylib: NodeTunnelPeer GDExtension
addons/nodetunnel/         the Godot addon shipped to games (.gdextension, plugin.cfg, bin/)
examples/dev/              Godot project for developing the addon
apps/control-plane/        dashboard: accounts, app IDs, relay app validation (Node)
scripts/                   build.sh / build.bat: build the plugin and install it
docs/                      plugin usage docs
.github/workflows/         relay-server.yml, plugin-build.yml
```

Upstream names (`NodeTunnel`, `NodeTunnelPeer`, `addons/nodetunnel`) are still
in the code until the rename to Godot Relay / gdrelay.

## Development

```bash
cargo test -p relay-server -p nodetunnel-protocol
```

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

Plugin API: [docs/godot-plugin.md](docs/godot-plugin.md).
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
