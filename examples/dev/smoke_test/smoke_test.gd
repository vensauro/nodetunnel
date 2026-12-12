extends SceneTree
## Headless end-to-end test through a real relay. Run two processes:
##   godot --headless --path examples/dev --script res://smoke_test/smoke_test.gd -- host <relay> <code_file>
##   godot --headless --path examples/dev --script res://smoke_test/smoke_test.gd -- client <relay> <code_file>
## An optional 4th argument sets the app ID (default "smoke_test"), or is
## ticket=<v4.public…> to authenticate with a signed ticket instead, or
## lobby=<url> to log in to a lobby (app ID "smoke_test") and get tickets from it;
## the relay argument is then ignored (pass "-"), the lobby picks the relay.
## Host: auth, host room, wait for client, RPC ping, wait for pong, kick client.
## Client: auth, list rooms (must contain the host's code), join, answer ping, expect kick.
## Exit code 0 = pass.

const DEFAULT_APP_ID := "smoke_test"
const TIMEOUT_SEC := 30.0

var role: String
var relay: String
var code_file: String
var app_id := DEFAULT_APP_ID
var ticket := ""
var session_key := ""
var lobby_url := ""
var code := ""
var peer: NodeTunnelPeer
var probe: Node


func _initialize() -> void:
	var args := OS.get_cmdline_user_args()
	if args.size() < 3:
		_fail("usage: -- host|client <relay host:port> <code file>")
		return
	role = args[0]
	relay = args[1]
	code_file = args[2]
	if args.size() > 3:
		if args[3].begins_with("ticket="):
			ticket = args[3].trim_prefix("ticket=")
		elif args[3].begins_with("lobby="):
			lobby_url = args[3].trim_prefix("lobby=")
		else:
			app_id = args[3]

	probe = preload("res://smoke_test/probe.gd").new()
	probe.name = "Probe"
	probe.test = self
	root.add_child(probe)

	create_timer(TIMEOUT_SEC).timeout.connect(func(): _fail("timed out"))
	_run.call_deferred()


func _run() -> void:
	if role == "client":
		await _wait_for_code()
	if lobby_url and not await _get_ticket_from_lobby():
		return

	peer = NodeTunnelPeer.new()
	peer.error.connect(_on_relay_error)
	var err: Error = peer.connect_with_ticket(relay, ticket, session_key) if ticket else peer.connect_to_relay(relay, app_id)
	if err != OK:
		_fail("connect failed: %s" % error_string(err))
		return
	root.multiplayer.multiplayer_peer = peer
	await peer.authenticated
	_log("authenticated")

	if role == "host":
		await _run_host()
	else:
		await _run_client()


func _run_host() -> void:
	peer.host_room(true, "smoke room")
	await peer.room_connected
	_log("hosting room %s (unique id %d)" % [peer.room_id, root.multiplayer.get_unique_id()])
	var f := FileAccess.open(code_file, FileAccess.WRITE)
	f.store_string(peer.room_id)
	f.close()

	var client_id: int = await root.multiplayer.peer_connected
	_log("peer %d connected, sending ping" % client_id)
	probe.ping.rpc_id(client_id, "hello from host")

	await probe.pong_received
	_log("pong received, kicking peer %d" % client_id)
	peer.disconnect_peer(client_id)
	await create_timer(1.0).timeout
	_pass()


func _wait_for_code() -> void:
	while code.is_empty():
		if FileAccess.file_exists(code_file):
			code = FileAccess.get_file_as_string(code_file).strip_edges()
		if code.is_empty():
			await create_timer(0.2).timeout
	_log("room code from host: %s" % code)


# Logs in to the lobby and sets `relay` and `ticket` for hosting or joining.
func _get_ticket_from_lobby() -> bool:
	var lobby := NodeTunnelLobby.new(lobby_url, app_id, "user://nodetunnel/smoke_%s.key" % role)
	lobby.error.connect(func(msg): _fail("lobby error: %s" % msg))
	if not await lobby.login_device():
		return false
	_log("logged in to lobby as %s" % lobby.player_id)

	var room: Dictionary
	if role == "host":
		room = await lobby.create_room()
	else:
		# The relay tells the lobby about new rooms within about a second.
		var listed := false
		for i in 20:
			var codes := (await lobby.list_rooms()).map(func(r): return r["code"])
			if codes.has(code):
				listed = true
				break
			await create_timer(0.5).timeout
		if not listed:
			_fail("lobby room list does not contain %s" % code)
			return false
		_log("lobby lists room %s" % code)
		room = await lobby.join_room(code)
	if room.is_empty():
		return false
	relay = room["relay_address"]
	ticket = room["ticket"]
	session_key = room["session_key"]
	_log("lobby sent us to relay %s at %s" % [room["relay_id"], relay])
	return true


func _run_client() -> void:
	peer.get_rooms()
	var rooms: Array = await peer.rooms_received
	var ids := rooms.map(func(r): return r["id"])
	_log("public rooms: %s" % [ids])
	if not ids.has(code):
		_fail("room list does not contain %s" % code)
		return

	peer.forced_disconnect.connect(func():
		if probe.got_ping:
			_log("kicked by host as expected")
			_pass()
		else:
			_fail("kicked before ping"))

	peer.join_room(code, "smoke client")
	await peer.room_connected
	_log("joined room as %d" % root.multiplayer.get_unique_id())


func _on_relay_error(msg: String) -> void:
	# A kick arrives as error("Kicked by host") followed by forced_disconnect.
	if role == "client" and probe.got_ping and msg.contains("Kicked"):
		_log("relay says: %s" % msg)
		return
	_fail("relay error: %s" % msg)


func on_ping(from: int, text: String) -> void:
	_log("ping from %d: %s" % [from, text])
	probe.pong.rpc_id(1, "hello from client")


func _log(msg: String) -> void:
	print("[%s] %s" % [role, msg])


func _pass() -> void:
	_log("PASS")
	quit(0)


func _fail(msg: String) -> void:
	printerr("[%s] FAIL: %s" % [role, msg])
	quit(1)
