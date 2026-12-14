extends Node
## The game's connection: logs in to the lobby (if there is one), connects to
## the relay, hosts or joins a room, and keeps the list of player names.
## Scenes talk to this autoload, never to NodeTunnelPeer directly.
##
## Without a lobby it connects straight to [member relay_address] with
## [constant APP_ID]. That needs a relay with AUTH_MODES containing "open" or
## "app_id". It is encrypted when [member relay_key] is set: the public key
## the relay logs when it has ENCRYPTION_KEY_FILE.

## Something to show the player while connecting, or what went wrong.
signal status_changed(text: String)
## Now in a room.
signal room_joined
## Out of the room. [param reason] is empty when the player chose to leave.
signal room_left(reason: String)
## The answer to [method list_rooms]: each entry has code, name and players.
signal rooms_listed(rooms: Array)
## The host decided who is in the room; see [member players].
signal players_changed
signal chat_received(from: String, text: String)
## Player [param id] started or stopped talking. This player too.
signal talking_changed(id: int, talking: bool)
## The host changed someone's voice effect; see [member voice_effects].
signal voice_effects_changed
signal _login_finished(ok: bool)

const APP_ID := "starter"
const SETTINGS_PATH := "user://settings.cfg"
const CONNECT_TIMEOUT_SEC := 10.0
const MAX_NAME_LEN := 24
const MAX_CHAT_LEN := 200
const JOIN_TRIES := 3

enum VoiceMode { PUSH_TO_TALK, VOICE_ACTIVITY, OFF }

## Empty: no lobby, connect straight to [member relay_address].
var lobby_url := "http://127.0.0.1:8090"
var relay_address := "127.0.0.1:8080"
## The relay's public key, to encrypt without a lobby. Empty: not encrypted.
var relay_key := ""
var player_name := ""
## Code of the current room, to share with friends.
var room_code := ""
## Names by peer ID, for everyone in the room. The host decides them.
var players := {}
## Why the last room ended, for the menu to show.
var last_reason := ""

## Voice settings, saved with the others. Change them with the set_ functions.
var voice_mode := VoiceMode.VOICE_ACTIVITY
## Voice activity: the quietest microphone level that counts as speech.
var voice_sensitivity := 0.01
## The effect this player picked for their own voice (a preset of
## NodeTunnelVoiceEffects), empty for none.
var voice_effect := &""
## Everyone's voice effect by peer ID. The host decides them.
var voice_effects := {}
## Peer IDs of the players talking now, this player included.
var talking := {}

var peer: NodeTunnelPeer
var _lobby: NodeTunnelLobby
var _lobby_key := ""
var _logging_in := false
var _starting := false
var _hosting := false
var _public := false
var _join_code := ""
var _error := ""
var _in_room := false
var _attempt := 0


func _ready() -> void:
	var settings := ConfigFile.new()
	if settings.load(SETTINGS_PATH) == OK:
		lobby_url = settings.get_value("net", "lobby_url", lobby_url)
		relay_address = settings.get_value("net", "relay_address", relay_address)
		relay_key = settings.get_value("net", "relay_key", relay_key)
		player_name = settings.get_value("net", "player_name", player_name)
		voice_mode = settings.get_value("voice", "mode", voice_mode)
		voice_sensitivity = settings.get_value("voice", "sensitivity", voice_sensitivity)
		voice_effect = settings.get_value("voice", "effect", voice_effect)
		var mic: String = settings.get_value("voice", "mic", "")
		if mic in AudioServer.get_input_device_list():
			AudioServer.input_device = mic
	if player_name.is_empty():
		player_name = "Player%d" % randi_range(100, 999)
		save_settings()
	multiplayer.peer_disconnected.connect(_on_peer_disconnected)

	# Automated test players, see tests/bot.gd. Delete with the tests folder.
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--bot=") and ResourceLoader.exists("res://tests/bot.gd"):
			var bot: Node = load("res://tests/bot.gd").new()
			bot.set("role", arg.trim_prefix("--bot="))
			add_child(bot)


func save_settings() -> void:
	var settings := ConfigFile.new()
	settings.set_value("net", "lobby_url", lobby_url)
	settings.set_value("net", "relay_address", relay_address)
	settings.set_value("net", "relay_key", relay_key)
	settings.set_value("net", "player_name", player_name)
	settings.set_value("voice", "mode", voice_mode)
	settings.set_value("voice", "sensitivity", voice_sensitivity)
	settings.set_value("voice", "effect", voice_effect)
	settings.set_value("voice", "mic", AudioServer.input_device)
	settings.save(SETTINGS_PATH)


func _process(_delta: float) -> void:
	# Push to talk. The library only sends while voice_transmit is on; the
	# key, and not talking while typing in the chat, are the game's choice.
	if peer and voice_mode == VoiceMode.PUSH_TO_TALK:
		var typing := get_viewport().gui_get_focus_owner() is LineEdit
		peer.voice_transmit = not typing and Input.is_action_pressed("talk")


func set_voice_mode(mode: VoiceMode) -> void:
	voice_mode = mode
	save_settings()
	_apply_voice()


func set_voice_sensitivity(value: float) -> void:
	voice_sensitivity = value
	save_settings()
	_apply_voice()


func set_microphone(device: String) -> void:
	AudioServer.input_device = device
	save_settings()


## Picks the effect for this player's voice. Others hear it once the host
## has passed it on.
func set_voice_effect(preset: StringName) -> void:
	voice_effect = preset
	save_settings()
	if not _in_room:
		return
	if multiplayer.is_server():
		_set_voice_effect_of(1, preset)
	else:
		_ask_voice_effect.rpc_id(1, preset)


## Microphone level and noise, 0 to 1, for a meter. Zero when not sending.
func voice_levels() -> Vector2:
	if not peer:
		return Vector2.ZERO
	var stats := peer.get_voice_stats()
	return Vector2(stats.get("input_level", 0.0), stats.get("noise_floor", 0.0))


func _apply_voice() -> void:
	if not peer:
		return
	peer.voice_enabled = voice_mode != VoiceMode.OFF
	peer.voice_mode = NodeTunnelPeer.VOICE_MANUAL if voice_mode == VoiceMode.PUSH_TO_TALK else NodeTunnelPeer.VOICE_ACTIVITY
	peer.voice_activity_threshold = voice_sensitivity
	peer.voice_transmit = false


func is_busy() -> bool:
	return _starting or peer != null


## Hosts a new room. Listed in the room browser when [param public].
func host(public: bool) -> void:
	_hosting = true
	_public = public
	_start("")


func join(code: String) -> void:
	_hosting = false
	_start(code.strip_edges().to_upper())


## Leaves the room, or stops connecting.
func leave() -> void:
	_close("")


## Kicks a player out of the room. Host only.
func kick(id: int) -> void:
	if multiplayer.is_server() and id != 1:
		peer.disconnect_peer(id)


## Kicks a player and keeps them out until the room closes. Host only.
func ban(id: int) -> void:
	if multiplayer.is_server() and id != 1:
		peer.ban_peer(id)


func say(text: String) -> void:
	text = text.strip_edges().left(MAX_CHAT_LEN)
	if not _in_room or text.is_empty():
		return
	if multiplayer.is_server():
		_chat_to_host(text)
	else:
		_chat_to_host.rpc_id(1, text)


## Asks for the public rooms; the answer comes as [signal rooms_listed].
func list_rooms() -> void:
	if not lobby_url.is_empty():
		if not await _login():
			return
		var rooms := []
		for room in await _lobby.list_rooms():
			rooms.append({code = room.code, name = _room_name(room.metadata), players = room.get("players", 0)})
		rooms_listed.emit(rooms)
		return

	# Without a lobby, the relay has the list; it takes a short connection.
	var lister := NodeTunnelPeer.new()
	if lister.connect_to_relay(relay_address, APP_ID, relay_key) != OK:
		status_changed.emit("Bad relay address")
		return
	lister.authenticated.connect(func(): lister.get_rooms())
	lister.error.connect(func(msg): status_changed.emit(msg))
	lister.rooms_received.connect(func(list: Array):
		var rooms := []
		for room in list:
			rooms.append({code = room.id, name = _room_name(room.metadata), players = -1})
		rooms_listed.emit(rooms))
	# Nobody else polls this peer.
	var until := Time.get_ticks_msec() + int(CONNECT_TIMEOUT_SEC * 1000)
	var done := [false]
	rooms_listed.connect(func(_r): done[0] = true, CONNECT_ONE_SHOT)
	while not done[0] and Time.get_ticks_msec() < until:
		lister.poll()
		await get_tree().process_frame
	if not done[0]:
		status_changed.emit("The relay did not answer")
	lister.close()


func _start(code: String) -> void:
	if is_busy():
		return
	_attempt += 1
	var attempt := _attempt
	_join_code = code
	_error = ""
	last_reason = ""
	save_settings()

	var ticket := {}
	if not lobby_url.is_empty():
		_starting = true
		var ok := await _login()
		if ok and attempt == _attempt:
			status_changed.emit("Asking the lobby for a relay…")
			if _hosting:
				ticket = await _lobby.create_room()
			else:
				# A room is known to the lobby about a second after it opens.
				for i in JOIN_TRIES:
					ticket = await _lobby.join_room(code)
					if not ticket.is_empty() or attempt != _attempt or i == JOIN_TRIES - 1:
						break
					await get_tree().create_timer(1.0).timeout
		_starting = false
		if attempt != _attempt:
			return  # left while waiting
		if ticket.is_empty():
			_close(_error if _error else "The lobby refused")
			return

	peer = NodeTunnelPeer.new()
	# Bound to this peer: signals from an older connection are ignored.
	peer.authenticated.connect(_on_authenticated.bind(peer))
	peer.room_connected.connect(_on_room_connected.bind(peer))
	peer.error.connect(_on_error.bind(peer))
	peer.forced_disconnect.connect(_on_forced_disconnect.bind(peer))
	peer.peer_started_talking.connect(_on_talking.bind(peer, true))
	peer.peer_stopped_talking.connect(_on_talking.bind(peer, false))
	_apply_voice()
	var err: Error
	if ticket.is_empty():
		err = peer.connect_to_relay(relay_address, APP_ID, relay_key)
	else:
		err = peer.connect_with_ticket(ticket.relay_address, ticket.ticket, ticket.session_key)
	if err != OK:
		_close("Could not connect: %s" % error_string(err))
		return
	# The multiplayer API polls the peer from now on.
	multiplayer.multiplayer_peer = peer
	status_changed.emit("Connecting to the relay…")

	await get_tree().create_timer(CONNECT_TIMEOUT_SEC).timeout
	if attempt == _attempt and peer and not _in_room:
		_close(_error if _error else "The relay did not answer")


func _login() -> bool:
	# One device key per name, so two copies of the game on one computer are
	# two players.
	var key := "user://nodetunnel/device_%s.key" % player_name.md5_text().left(8)
	var same := _lobby and _lobby.base_url == lobby_url.trim_suffix("/") and _lobby_key == key
	if same and not _lobby.session.is_empty():
		return true
	if same and _logging_in:
		return await _login_finished
	status_changed.emit("Logging in…")
	# Kept in a local too: replacing _lobby must not free it mid-request.
	var lobby := NodeTunnelLobby.new(lobby_url, APP_ID, key)
	_lobby = lobby
	_lobby_key = key
	_logging_in = true
	lobby.error.connect(_on_lobby_error)
	var ok := await lobby.login_device()
	if lobby == _lobby:
		_logging_in = false
		_login_finished.emit(ok)
	return ok


func _on_lobby_error(msg: String) -> void:
	_error = msg
	status_changed.emit(msg)


func _on_authenticated(from: NodeTunnelPeer) -> void:
	if from != peer:
		return
	if _hosting:
		status_changed.emit("Creating a room…")
		peer.host_room(_public, JSON.stringify({name = "%s's room" % player_name}))
	else:
		status_changed.emit("Joining %s…" % _join_code)
		peer.join_room(_join_code, player_name)


func _on_room_connected(from: NodeTunnelPeer) -> void:
	if from != peer:
		return
	_in_room = true
	room_code = peer.room_id
	players = {}
	voice_effects = {}
	if multiplayer.is_server():
		players[1] = player_name
		if voice_effect:
			voice_effects[1] = voice_effect
	else:
		_hello.rpc_id(1, player_name, voice_effect)
	status_changed.emit("In room %s" % room_code)
	room_joined.emit()


func _on_error(msg: String, from: NodeTunnelPeer) -> void:
	if from != peer:
		return
	# A kick or ban comes as an error, then forced_disconnect.
	_error = msg
	status_changed.emit(msg)
	if not _in_room and peer:
		_close(msg)


func _on_forced_disconnect(from: NodeTunnelPeer) -> void:
	if from == peer:
		_close(_error if _error else "Disconnected by the relay")


func _close(reason: String) -> void:
	_attempt += 1
	_starting = false
	_in_room = false
	if peer:
		var old := peer
		peer = null
		multiplayer.multiplayer_peer = null
		if old.get_connection_status() != MultiplayerPeer.CONNECTION_DISCONNECTED:
			old.close()
	room_code = ""
	players = {}
	voice_effects = {}
	for id in talking.keys():
		talking.erase(id)
		talking_changed.emit(id, false)
	last_reason = reason
	if reason:
		status_changed.emit(reason)
	room_left.emit(reason)


func _room_name(metadata: String) -> String:
	var data: Variant = JSON.parse_string(metadata)
	if data is Dictionary and data.get("name") is String:
		return data.name
	return metadata


func _on_talking(id: int, from: NodeTunnelPeer, on: bool) -> void:
	if from != peer:
		return
	if on:
		talking[id] = true
	else:
		talking.erase(id)
	talking_changed.emit(id, on)


func _on_peer_disconnected(id: int) -> void:
	if multiplayer.is_server() and players.erase(id):
		voice_effects.erase(id)
		_set_players.rpc(players)
		_set_voice_effects.rpc(voice_effects)
		players_changed.emit()
		voice_effects_changed.emit()


@rpc("any_peer", "reliable")
func _hello(name: String, effect: StringName) -> void:
	if not multiplayer.is_server():
		return
	var id := multiplayer.get_remote_sender_id()
	name = name.strip_edges().left(MAX_NAME_LEN)
	players[id] = name if name else "Player %d" % id
	_set_players.rpc(players)
	players_changed.emit()
	_set_voice_effect_of(id, effect)


# Voice effects are player state like names: the player asks, the host checks
# and tells everyone, late joiners included. A game could also set them from
# its rules here (the monster's voice), with no change to NodeTunnel.
@rpc("any_peer", "reliable")
func _ask_voice_effect(effect: StringName) -> void:
	if multiplayer.is_server():
		_set_voice_effect_of(multiplayer.get_remote_sender_id(), effect)


func _set_voice_effect_of(id: int, effect: StringName) -> void:
	if effect and effect not in NodeTunnelVoiceEffects.PRESETS:
		return
	if effect:
		voice_effects[id] = effect
	else:
		voice_effects.erase(id)
	_set_voice_effects.rpc(voice_effects)
	voice_effects_changed.emit()


@rpc("authority", "reliable")
func _set_voice_effects(effects: Dictionary) -> void:
	voice_effects = effects
	voice_effects_changed.emit()


@rpc("authority", "reliable")
func _set_players(list: Dictionary) -> void:
	players = list
	players_changed.emit()


@rpc("any_peer", "reliable")
func _chat_to_host(text: String) -> void:
	if not multiplayer.is_server():
		return
	var id := multiplayer.get_remote_sender_id()
	if id == 0:
		id = 1
	# The host adds the name, so nobody can speak as someone else.
	_chat.rpc(players.get(id, "?"), text.strip_edges().left(MAX_CHAT_LEN))


@rpc("authority", "call_local", "reliable")
func _chat(from: String, text: String) -> void:
	chat_received.emit(from, text)
