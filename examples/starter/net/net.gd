extends Node
## The game's connection: logs in to the lobby (if there is one), connects to
## the relay, hosts or joins a room, and keeps the list of player names.
## Scenes talk to this autoload, never to NodeTunnelPeer directly.
##
## Without a lobby it connects straight to [member relay_address] with
## [constant APP_ID]. That needs a relay with AUTH_MODES containing "open" or
## "app_id", and nothing is encrypted.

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
signal _login_finished(ok: bool)

const APP_ID := "starter"
const SETTINGS_PATH := "user://settings.cfg"
const CONNECT_TIMEOUT_SEC := 10.0
const MAX_NAME_LEN := 24
const MAX_CHAT_LEN := 200
const JOIN_TRIES := 3

## Empty: no lobby, connect straight to [member relay_address].
var lobby_url := "http://127.0.0.1:8090"
var relay_address := "127.0.0.1:8080"
var player_name := ""
## Code of the current room, to share with friends.
var room_code := ""
## Names by peer ID, for everyone in the room. The host decides them.
var players := {}
## Why the last room ended, for the menu to show.
var last_reason := ""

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
		player_name = settings.get_value("net", "player_name", player_name)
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
	settings.set_value("net", "player_name", player_name)
	settings.save(SETTINGS_PATH)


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
	if lister.connect_to_relay(relay_address, APP_ID) != OK:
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
	var err: Error
	if ticket.is_empty():
		err = peer.connect_to_relay(relay_address, APP_ID)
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
	if multiplayer.is_server():
		players[1] = player_name
	else:
		_hello.rpc_id(1, player_name)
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
	last_reason = reason
	if reason:
		status_changed.emit(reason)
	room_left.emit(reason)


func _room_name(metadata: String) -> String:
	var data: Variant = JSON.parse_string(metadata)
	if data is Dictionary and data.get("name") is String:
		return data.name
	return metadata


func _on_peer_disconnected(id: int) -> void:
	if multiplayer.is_server() and players.erase(id):
		_set_players.rpc(players)
		players_changed.emit()


@rpc("any_peer", "reliable")
func _hello(name: String) -> void:
	if not multiplayer.is_server():
		return
	var id := multiplayer.get_remote_sender_id()
	name = name.strip_edges().left(MAX_NAME_LEN)
	players[id] = name if name else "Player %d" % id
	_set_players.rpc(players)
	players_changed.emit()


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
