#!/usr/bin/env bash

cd ..
cargo build -p godot_relay_client
mkdir -p addons/godot_relay/bin
if [ -f target/debug/libgodot_relay_client.so ]; then
  cp -f target/debug/libgodot_relay_client.so addons/godot_relay/bin/
fi
