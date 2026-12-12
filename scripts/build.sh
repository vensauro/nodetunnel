#!/usr/bin/env bash
# Build the Godot plugin and install it into addons/ and the dev project.
# Usage: scripts/build.sh [--release]
set -euo pipefail
cd "$(dirname "$0")/.."

profile=debug
cargo_flags=()
if [[ "${1:-}" == "--release" ]]; then
  profile=release
  cargo_flags+=(--release)
fi

cargo build -p nodetunnel "${cargo_flags[@]}"

case "$(uname -s)" in
  Darwin) lib=libnodetunnel.dylib ;;
  *)      lib=libnodetunnel.so ;;
esac

mkdir -p addons/nodetunnel/bin
cp -f "target/$profile/$lib" addons/nodetunnel/bin/
echo "copied $lib ($profile) -> addons/nodetunnel/bin/"

# The example projects get a copy of the addon (their addons/ are gitignored).
for project in examples/dev examples/starter; do
  mkdir -p "$project/addons"
  rm -rf "$project/addons/nodetunnel"
  cp -r addons/nodetunnel "$project/addons/"
  echo "synced addons/nodetunnel -> $project/addons/"
done
