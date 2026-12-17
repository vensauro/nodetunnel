# NodeTunnel starter

A small 3D game to copy when starting a multiplayer game: a menu with room
codes and a room list, players that walk and jump, names over their heads,
text chat, voice chat, and kick and ban for the host. Everything goes through a NodeTunnel
relay, so it works between players behind home routers.

## Run it

1. Start a lobby and a relay. From the root of the nodetunnel repository:
   ```
   docker compose -f compose.dev.yml up --build
   ```
2. Put the addon in `addons/nodetunnel`. The starter zip from the releases
   already has it; in the repository, `scripts/build.sh` (or
   `scripts\build.bat` on Windows) builds it and copies it here.
3. Open this folder in Godot 4.5 or newer.
4. Debug > Customize Run Instances: enable multiple instances, set 2, and
   give each its own arguments, for example `-- --name=Ana` and
   `-- --name=Bia`. Different names make them different players.
5. Press Play. Host a room in one window, then join it from the other with the
   code or by double-clicking it in the room list.

Arrows or WASD move, Space jumps, Enter chats. Voice is on by default and
sends while you speak; the voice settings (in the menu and in the room panel)
switch it to push to talk on V, set the sensitivity and microphone, and pick
an effect for your voice. Voices fade with distance, and players in the
echo zone (the blue box) sound like they're in a cave. Use headphones. On macOS and Android the game asks
for microphone permission.

Godot on Windows with Docker inside WSL2: use the WSL address (`hostname -I`
in WSL) instead of `127.0.0.1` in the menu, and start the servers with
`PUBLIC_HOST=<that address>` so the lobby sends players to it.

## How it fits together

| File | What it does |
|---|---|
| `net/net.gd` | Autoload `Net`. Logs in to the lobby, connects to the relay, hosts or joins, keeps everyone's name, carries chat. The rest of the game only talks to `Net`. |
| `game/main.tscn`, `main.gd` | The only scene. The level is always loaded, the menu sits on top, the HUD shows while in a room. The host spawns a player for each peer. |
| `game/player.tscn`, `player.gd` | A player, named after its peer ID. That peer moves it; its `MultiplayerSynchronizer` sends the position and facing to the others. |
| `menu/menu.tscn`, `menu.gd` | Name, host, join, room list, and the lobby and relay addresses. |
| `game/echo_zone.gd` | An area that adds a cave effect to the voices of players inside it, decided on every machine from the synced positions. |
| `menu/voice_settings.gd` | Voice mode, sensitivity with a level meter, microphone and effect. Shown in the menu and in the room panel. |
| `tests/bot.gd` | Lets two copies play by themselves, for automated tests. Delete the folder if you don't want it. |

Three things to keep when changing it:

- **The host decides.** Players are spawned by the host, through the
  `MultiplayerSpawner`. Names and chat go through the host too, so nobody can
  pretend to be someone else. Do the same for game rules: clients ask with an
  RPC, the host checks and applies.
- **Each player moves itself.** `set_multiplayer_authority` in `player.gd`
  gives each player its own node. That feels instant but trusts the client's
  position, which is normal for friend games. For a competitive game, move
  players on the host instead.
- **Voice settings belong to the game.** NodeTunnel sends the microphone and
  plays others (`Voice` in `player.tscn`, a `NodeTunnelVoiceSpeaker3D` on the
  head, so voices fade with distance). The push-to-talk key, the settings, and
  who gets which effect are in `net.gd`; effects travel through the host like
  names.
- **The level never unloads while in a room.** Nodes the spawner manages must
  exist on every machine at the same path. If you add more levels, change them
  on the host and let the spawner (or an RPC) bring everyone along.

## Going online

The menu has the lobby and relay addresses; change their defaults at the top
of `net/net.gd`. For a public server, run the lobby and relay from
`crates/lobby/docker-compose.yml` with your own keys and app ID, put the lobby
behind HTTPS, and change `APP_ID` in `net/net.gd`.

Leave the lobby empty to connect straight to a relay. That needs a relay in
`open` or `app_id` mode. It is how LAN play and community relays work. Those
connections are encrypted when the relay has `ENCRYPTION_KEY_FILE` and players
paste the key it logs ("relay key …") into the menu's relay key field.

## Testing without a screen

With the servers running:
```
godot --headless --path . -- --bot=host --name=Host --code-file=/tmp/code --host
godot --headless --path . -- --bot=guest --name=Guest --code-file=/tmp/code
```
Both exit with 0 when the host saw the guest join, chat, walk and talk (a
test tone with push to talk and the monster effect), and the guest saw both
players, the host's chat, and then the kick.
