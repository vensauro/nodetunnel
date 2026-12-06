# Godot Relay (NodeTunnel fork)

Monorepo for a self-hosted fork of [NodeTunnel](https://github.com/NodeTunnel):
relay server, Godot plugin and a control plane.

| Path | What | Origin |
|---|---|---|
| `relay-server/` | Rust UDP relay server (rooms, join codes, limits) | subtree of `NodeTunnel/relay-server` |
| `godot-plugin/` | Rust GDExtension `NodeTunnelPeer` + Godot addon | subtree of `NodeTunnel/godot-plugin` |
| `apps/control-plane/` | Dashboard: accounts, app IDs, relay app validation | this fork |

Upstream names (`NodeTunnel`, `NodeTunnelPeer`) are kept on purpose for now,
so upstream fixes can still be pulled in with few conflicts. The rename to
Godot Relay / gdrelay happens once the fork diverges (voice, encryption).

## Pulling upstream changes

```bash
git subtree pull --prefix=relay-server https://github.com/NodeTunnel/relay-server main
git subtree pull --prefix=godot-plugin https://github.com/NodeTunnel/godot-plugin main
```

## Fork changes on top of upstream

- `relay-server`: `RUST_LOG` env filter, 15s session idle timeout (tolerates lost keepalives).
- Root CI: `.github/workflows/relay-server.yml` (check, test, Docker image to GHCR)
  and `.github/workflows/plugin-build.yml` (plugin binaries). The workflows inside
  the subtrees are upstream's and are not run by GitHub.
- `apps/control-plane`: see its README. Point the relay's
  `REMOTE_WHITELIST_ENDPOINT` / `REMOTE_WHITELIST_TOKEN` at it.

## Running the relay

```bash
cd relay-server
cp .env.example .env
cargo run --release
```

Or with Docker: `relay-server/docker-compose.yml`.
