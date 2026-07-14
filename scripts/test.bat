@echo off
cd ..
cargo build -p godot_relay_client
if not exist "addons\godot_relay\bin" mkdir "addons\godot_relay\bin"
if exist target\debug\godot_relay_client.dll (
    copy /Y target\debug\godot_relay_client.dll addons\godot_relay\bin\
)
godot --path "./gdtest" --mode=host
godot --path "./gdtest" --mode=join
