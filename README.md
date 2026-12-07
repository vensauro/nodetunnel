# Godot Relay (NodeTunnel fork)

Monorepo for a self-hosted fork of [NodeTunnel](https://github.com/NodeTunnel):
relay server, Godot plugin and a control plane.

| Path | What | Origin |
|---|---|---|
| `relay-server/` | Rust UDP relay server (rooms, join codes, limits) | subtree of `NodeTunnel/relay-server` |
| `godot-plugin/` | Rust GDExtension `NodeTunnelPeer` + Godot addon | subtree of `NodeTunnel/godot-plugin` |
| `apps/control-plane/` | Dashboard: accounts, app IDs, relay app validation | this fork |

This is a hard fork: it no longer tracks upstream. The subtree imports keep
upstream's history (for `git log` / `git blame`), but upstream changes are
ported by hand, one commit at a time. Upstream names (`NodeTunnel`,
`NodeTunnelPeer`) are still in the code until the rename to Godot Relay /
gdrelay.

## Porting an upstream fix

Fetch the upstream repo, then cherry-pick the commit into its subfolder:

```bash
git fetch https://github.com/NodeTunnel/relay-server main
git log --oneline HEAD..FETCH_HEAD          # pick what you want
git cherry-pick -X subtree=relay-server <sha>
```

Use `godot-plugin` as the URL suffix and `-X subtree=godot-plugin` for
plugin commits.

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
