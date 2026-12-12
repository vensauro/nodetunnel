extends SceneTree
## Headless end-to-end test of limits and bans, through a lobby and a relay
## in ticket mode. The lobby's policy must set max_room_size = 2. Roles, run
## in this order by a driver script, sharing files in <dir>:
##   host    hosts a room, writes code.txt, bans the first peer that joins,
##           and passes once done.txt appears.
##   guest   joins, expects "Banned by host", then expects a rejoin to be
##           refused with "You are banned from this room".
##   member  joins, writes its player ID to member.txt, then expects to be
##           kicked by a lobby ban ("Banned").
##   extra   joins while member is in (room of 2 is full), expects "Room is full".
## godot --headless --path examples/dev --script res://smoke_test/limits_test.gd -- <role> <lobby url> <dir>

const APP_ID := "smoke_test"
const TIMEOUT_SEC := 60.0

var role: String
var lobby_url: String
var dir: String
var lobby: NodeTunnelLobby
var peer: NodeTunnelPeer
var last_error := ""


func _initialize() -> void:
	var args := OS.get_cmdline_user_args()
	if args.size() < 3:
		_fail("usage: -- <host|guest|member|extra> <lobby url> <dir>")
		return
	role = args[0]
	lobby_url = args[1]
	dir = args[2]
	create_timer(TIMEOUT_SEC).timeout.connect(func(): _fail("timed out"))
	_run.call_deferred()


func _run() -> void:
	lobby = NodeTunnelLobby.new(lobby_url, APP_ID, "user://nodetunnel/limits_%s.key" % role)
	lobby.error.connect(func(msg): _log("lobby says: %s" % msg))
	if not await lobby.login_device():
		_fail("lobby login failed")
		return
	_log("logged in as %s" % lobby.player_id)

	match role:
		"host": await _host()
		"guest": await _guest()
		"member": await _member()
		"extra": await _extra()
		_: _fail("unknown role %s" % role)


func _host() -> void:
	var room := await lobby.create_room()
	if room.is_empty() or not await _connect(room):
		_fail("could not connect")
		return
	peer.host_room(true, "limits room")
	await peer.room_connected
	_write("code.txt", peer.room_id)
	_log("hosting %s" % peer.room_id)

	var first: int = await root.multiplayer.peer_connected
	_log("peer %d joined, banning it" % first)
	peer.ban_peer(first)

	while not FileAccess.file_exists(dir.path_join("done.txt")):
		if last_error:
			_fail("relay error: %s" % last_error)
			return
		await create_timer(0.2).timeout
	_pass()


func _guest() -> void:
	if not await _join():
		_fail("first join failed: %s" % last_error)
		return
	_log("joined, waiting for the host's ban")
	if not await _wait_error("Banned by host"):
		return

	_log("rejoining")
	last_error = ""
	if await _join():
		_fail("rejoined a room it is banned from")
		return
	if last_error.contains("banned from this room"):
		_pass()
	else:
		_fail("unexpected error: %s" % last_error)


func _member() -> void:
	if not await _join():
		_fail("join failed: %s" % last_error)
		return
	_write("member.txt", lobby.player_id)
	_log("joined, waiting for a lobby ban")
	if await _wait_error("Banned"):
		_pass()


func _extra() -> void:
	if await _join():
		_fail("joined a full room")
		return
	if last_error.contains("Room is full"):
		_pass()
	else:
		_fail("unexpected error: %s" % last_error)


# Gets a join ticket from the lobby, connects and joins. True if joined.
func _join() -> bool:
	var code := FileAccess.get_file_as_string(dir.path_join("code.txt")).strip_edges()
	var room := await lobby.join_room(code)
	if room.is_empty() or not await _connect(room):
		return false
	peer.join_room(code, role)
	while peer.room_id == "" and last_error == "":
		await create_timer(0.1).timeout
	return peer.room_id != ""


func _connect(room: Dictionary) -> bool:
	if peer:
		root.multiplayer.multiplayer_peer = null
	peer = NodeTunnelPeer.new()
	peer.error.connect(func(msg):
		_log("relay says: %s" % msg)
		last_error = msg)
	if peer.connect_with_ticket(room["relay_address"], room["ticket"], room["session_key"]) != OK:
		return false
	root.multiplayer.multiplayer_peer = peer
	await peer.authenticated
	return true


func _wait_error(expected: String) -> bool:
	while last_error == "":
		await create_timer(0.1).timeout
	if last_error.contains(expected):
		return true
	_fail("expected \"%s\", got \"%s\"" % [expected, last_error])
	return false


func _write(file: String, text: String) -> void:
	var f := FileAccess.open(dir.path_join(file), FileAccess.WRITE)
	f.store_string(text)
	f.close()


func _log(msg: String) -> void:
	print("[%s] %s" % [role, msg])


func _pass() -> void:
	_log("PASS")
	quit(0)


func _fail(msg: String) -> void:
	printerr("[%s] FAIL: %s" % [role, msg])
	quit(1)
