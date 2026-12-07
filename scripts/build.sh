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

# The dev project gets a copy of the addon (examples/dev/addons is gitignored).
mkdir -p examples/dev/addons
rm -rf examples/dev/addons/nodetunnel
cp -r addons/nodetunnel examples/dev/addons/
echo "synced addons/nodetunnel -> examples/dev/addons/"
