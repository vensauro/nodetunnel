<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://github.com/user-attachments/assets/d5091de1-874a-4ea6-afec-cf359401b1f0" />
    <source media="(prefers-color-scheme: light)" srcset="https://github.com/user-attachments/assets/943bdb6f-4837-4054-8668-ad4023d2a567" />
    <img
      src="https://github.com/user-attachments/assets/943bdb6f-4837-4054-8668-ad4023d2a567"
      alt="Logo"
      width="500"
      height="250"
    />
  </picture>
</p>

<h2 align="center">
  A simple Godot addon that streamlines multiplayer
</h2>

### Features
- Peer-to-peer multiplayer without dedicated servers or port-forwarding
- Works with Godot's high-level multiplayer API
- Uses relay servers to route game data between peers
- Perfect for indie games that don't want to manage dedicated servers

### Prerequisites
- Godot 4.3 or newer.
- NodeTunnel is still in beta, you may encounter some issues.
- Relay servers are a bulletproof way to connect behind NAT, but latency will always be higher than direct connection, and likely higher than a dedicated server.
- NodeTunnel is built for session-based games (games like Lethal Company, Phasmophobia, etc.)

### Quick start
1. Start a relay and a lobby on your computer (needs Docker), from a clone of this repository:
   ```
   docker compose -f compose.dev.yml up --build
   ```
2. Download `nodetunnel-starter.zip` from the [latest release](https://github.com/vensauro/nodetunnel/releases/latest), unzip it and open it in Godot. It is a small 3D game with a menu, room codes, a room list, moving players, chat, kick and ban. See its [README](../examples/starter/README.md).
3. Run two copies (Debug > Customize Run Instances) with different names, host in one and join with the code in the other.

### Installation in your own project
1. Download `nodetunnel.zip` (or `nodetunnel.tar` on Linux) from the [latest release](https://github.com/vensauro/nodetunnel/releases/latest).
2. Unpack it and put the `nodetunnel` folder in `res://addons` of your project.
3. Enable the NodeTunnel plugin in Project Settings > Plugins.

This is a fork of [NodeTunnel](https://github.com/NodeTunnel). Its plugin and its public relays at nodetunnel.io run the original, which this fork no longer matches: use the plugin and relays from this repository together.

## Using NodeTunnel
NodeTunnel's API is very easy to use. Because NodeTunnel integrates with Godot's high-level multiplayer API, converting your `ENetMultiplayerPeer` setup is super simple. All of your game logic
will work identically with NodeTunnel, and the only thing that needs changed is making connections. Here's a basic run-down of how it works.

### Connecting to Relay Server
Before hosting or joining a room, you must first connect and authenticate with a relay server. You can do this in a `_ready` function in a script where you handle multiplayer setup.
Here's an example:
```python
# multiplayer_example.gd

var peer: NodeTunnelPeer

func _ready() -> void:
	peer = NodeTunnelPeer.new()
	peer.connect_to_relay("127.0.0.1:8080", "my_app_id") # the relay from compose.dev.yml
	multiplayer.multiplayer_peer = peer
	
	print("Authenticating")
	await peer.authenticated
	print("Authenticated!")
```
*Note: which app IDs a relay accepts is up to whoever runs it: any in `open` mode, a list in `app_id` mode, and none in `ticket` mode, which needs a lobby (below). See [crates/relay-server](../crates/relay-server/README.md).*

To encrypt without a lobby, pass the relay's public key as a third argument. A relay started with `ENCRYPTION_KEY_FILE` logs it ("relay key …"); whoever runs the relay hands it out with the address, like a server password that isn't secret:
```python
peer.connect_to_relay("relay.example.com:8080", "my_app_id", "c8DQqwUYPbh_mvOGt3LcSbc41qtcFGm7AvsrHtUhI2M")
```
Then nobody on the network can read or change the game's traffic or voice, and nobody can pretend to be that relay. With a wrong key, or a computer clock more than 5 minutes off, the connection is refused with an `error`.


### Hosting a Room
After authenticating with the relay server, you may then host a room. Doing so is easy:
```python
# multiplayer_example.gd

var peer: NodeTunnelPeer

func host_room() -> void:
	peer.host_room(true, "My Room")
	
	print("Hosting room...")
	var room_id = await peer.room_connected
	print("Connected to room: ", room_id)
```
After creating a room, the `room_connected` signal will eventually emit after the relay server has processed the request. It returns a room ID, which can be shared to allow other players to join.

### Joining a Room
After authenticating with the relay server, you may then join a room after receiving a room ID.
```python
# multiplayer_example.gd

var peer: NodeTunnelPeer
# Get this from a LineEdit or something
var room_id: String

func join_room() -> void:
	peer.join_room(room_id)

  print("Joining room...")
  var connected_room_id = await peer.room_connected
  print("Connected to room: ", connected_room_id)
```
Notice that `NodeTunnelPeer.room_connected` runs on both hosting and joining clients.

### Handling Errors
Whenever the relay server encounters an error with a function the client called, it will emit the `error` signal. **It is highly recommended that you implement some sort of error handling.**
Here's a basic example that prints out any errors:
```python
# multiplayer_example.gd

var peer: NodeTunnelPeer

func _ready() -> void:
	peer = NodeTunnelPeer.new()
	
	peer.error.connect(
		func(error_msg):
			push_error("NodeTunnel Error: ", error_msg)
	)
	
	peer.connect_to_relay("us-east.nodetunnel.io:8080", "test_123213213")
  ...
```
Notice that the error signal is connected before calling any other functions. `connect_to_relay` can result in an error.

### Kicking a Peer
The host can remove a peer from the room. The kicked peer's `forced_disconnect` signal will emit.
```python
# multiplayer_example.gd

func kick_peer(id: int) -> void:
	multiplayer.multiplayer_peer.disconnect_peer(id)
```

To also keep the peer out of this room until it closes, ban it instead. The relay recognizes it by player ID when it connected with a ticket, otherwise by IP address:
```python
func ban_peer(id: int) -> void:
	multiplayer.multiplayer_peer.ban_peer(id)
```

### What Next?
After joining or hosting a room, everything remains the same as `ENetMultiplayerPeer`. Use `multiplayer.peer_connected` signals, `MultiplayerSynchronizers`, Spawners, etc.!


### Using a Lobby (optional)
Public relays can require a ticket from a lobby instead of an app ID, so only your game's players can use them. `NodeTunnelLobby` logs the player in with an anonymous device key (made on first run and saved in `user://`) and gets tickets:
```python
var lobby := NodeTunnelLobby.new("https://lobby.example.com", "my-app-id")
lobby.error.connect(func(msg): print("Lobby: ", msg))
if not await lobby.login_device():
	return

# Host: the lobby picks a relay.
var room := await lobby.create_room()
peer.connect_with_ticket(room.relay_address, room.ticket, room.session_key)
await peer.authenticated
peer.host_room(true, "My Game")

# Join: by code, or pick one from await lobby.list_rooms().
var room := await lobby.join_room("ABC123")
peer.connect_with_ticket(room.relay_address, room.ticket, room.session_key)
await peer.authenticated
peer.join_room("ABC123")
```
On Steam, log in with the player's Steam account instead. This needs [GodotSteam](https://godotsteam.com), initialized and running its callbacks, and [Steam login set up on the lobby](../crates/lobby/README.md#steam-login):
```python
if not await lobby.login_steam():
	return  # or fall back to login_device(), which is a different player
```
With another Steam library, make a Web API ticket for `lobby.steam_identity()` and pass it to `lobby.login_steam_ticket(ticket)`.

The `session_key` encrypts everything between the player and the relay, including voice and chat sent through it. The relay itself still reads the traffic, as it has to route it. `connect_to_relay` is encrypted only with a relay key (above).

Tickets work once and expire after about a minute, so ask the lobby for a new one each time you connect. A lobby is never required: `connect_to_relay` keeps working with relays in `open` or `app_id` mode, for LAN and self-hosted play. Consider offering players "Official servers / Custom relay / LAN".

### Voice Chat (preview)

Players in a room can talk to each other. Turn on **Audio > Driver > Enable
Input** in the project settings, then turn voice on for the peer:

```gdscript
peer.voice_enabled = true   # sends this player's microphone while in a room
```

Play each other player's voice with a speaker node. Use
`NodeTunnelVoiceSpeaker3D` on their character's head for positional voice, or
`NodeTunnelVoiceSpeaker` for voice without position. Set its `peer_id`; it
finds the peer through `multiplayer.multiplayer_peer`:

```gdscript
# In the player scene, for players other than yourself:
$Head/NodeTunnelVoiceSpeaker3D.peer_id = player_peer_id
```

**When the microphone is sent** is set by `peer.voice_mode`:

| Mode | Sends | Game code |
|---|---|---|
| `VOICE_ACTIVITY` (default) | while the player speaks | maybe a sensitivity slider for `voice_activity_threshold` |
| `VOICE_MANUAL` | while `voice_transmit` is true | the push-to-talk key |
| `VOICE_ALWAYS` | all the time (Opus still skips silence) | nothing |

```gdscript
peer.voice_mode = NodeTunnelPeer.VOICE_MANUAL
func _process(_delta):
    peer.voice_transmit = Input.is_action_pressed("talk")
```

Voice activity measures the background noise all the time, so a fan or
traffic doesn't keep it open; speech must be louder than both the threshold
and the noise. It keeps sending 300 ms after the last word, push to talk
200 ms after the key is released, and both send the 40 ms before they opened,
so first and last syllables aren't cut. The last packet fades out.

**Who is talking:** `peer_started_talking(id)` and `peer_stopped_talking(id)`
fire for every player, this one included (with its own ID, while its
microphone is sent). `peer.is_peer_talking(id)` asks the same. Other
players count as talking while their packets arrive.

**Effects:** each speaker plays on a bus, so effects on it change how that
player sounds. `NodeTunnelVoiceEffects` (GDScript, in the addon) has
presets built from Godot's own effects (radio, cave, underwater, monster,
deep, chipmunk, ghost) and gives each speaker its own bus:

```gdscript
NodeTunnelVoiceEffects.apply($Head/Voice, [&"monster"])
NodeTunnelVoiceEffects.apply($Head/Voice, [&"monster", &"cave"])  # stacked
NodeTunnelVoiceEffects.apply($Head/Voice, [])                     # none
```

Which player gets which effect is game state: send it with an RPC like any
other, and apply it on every machine. NodeTunnel doesn't send it.

**Proximity:** a `NodeTunnelVoiceSpeaker3D` on a player's head is an
`AudioStreamPlayer3D`, so voices already get quieter with distance and come
from the right side. Set `unit_size` (how fast it fades) and `max_distance`
(silent beyond), and put an `AudioListener3D` on the local player's head,
or Godot listens from the camera. Effects that depend on where a player
stands (a cave, underwater) can be decided on every machine from the
positions the game already syncs; nothing extra is sent. Everyone still
receives every voice: the relay doesn't cull by distance.

**Microphone:** Godot picks it: `AudioServer.get_input_device_list()` and
`AudioServer.input_device`. To mute someone for yourself, lower or free
their speaker; to deafen, mute the speakers' bus.

`peer.get_voice_stats()` gives what this player sent (`sent`, `gated`,
`kbps`, `input_level`, `noise_floor`, `transmitting`) and, per other player,
frames played, recovered and concealed. The examples' starter kit shows all
of this in a game: push to talk on V, a settings panel, effects per player,
and names that light up while talking.

Voice runs on the game's main thread, in `poll()`. It's cheap (measured
in release builds: 6.6 ms of encoding per second of speech, and 1.6 ms of
decoding per second for each player heard; for 16 players under 1 ms per
frame at 60 fps). While the game freezes, as when loading a level, voice
pauses too.

How it works: the microphone is encoded with Opus (20 ms frames, about
24 kbit/s) and sent unreliably to the relay, which forwards it to everyone
else in the room. It never decodes it. Silence isn't sent. Each receiver
holds a few frames in a jitter buffer. A lost frame is rebuilt from the
next packet's error-correction data when it arrives, or concealed when it
doesn't. Needs a relay that allows protocol `1.3.0_beta`.

Set `peer.voice_test_tone = true` to send a 440 Hz tone instead of the
microphone.

### Voice Loopback

`NodeTunnelVoiceLoopback` records the microphone, encodes it with Opus,
decodes it and plays it back, with no network. Use it to hear how voice will
sound and to try effects:

```gdscript
var loopback := NodeTunnelVoiceLoopback.new()
loopback.output_bus = &"VoiceOut"   # effects on this bus change the decoded voice
add_child(loopback)
print(loopback.get_stats())         # bitrate, CPU, latency estimate
```

On Godot 4.6 and later the microphone is read straight from the audio server.
Older versions route it through a `VoiceIn` bus with a capture effect, which
only works with stereo output: Godot runs bus effects once per speaker pair,
so on 5.1 or 7.1 output the captured voice repeats and sounds robotic. Set
`test_tone = true` to encode a 440 Hz tone instead.

### Hosting Your Own Nodetunnel Relay Server

Hosting can be done on any platform by running the Rust project or using the Docker image. See [crates/relay-server](../crates/relay-server/README.md), and [crates/lobby](../crates/lobby/README.md) for the lobby.

## License
MIT. See [LICENSE](LICENSE).
