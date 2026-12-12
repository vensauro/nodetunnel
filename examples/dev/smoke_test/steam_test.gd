extends SceneTree
## Headless test of Steam login, with a stand-in for GodotSteam. The lobby's
## STEAM_API_URL must point at fake_steam.py, with Steam login set up for the
## app "smoke_test". Logs in, hosts a room on the relay, and checks failures.
## godot --headless --path examples/dev --script res://smoke_test/steam_test.gd -- <lobby url>

const APP_ID := "smoke_test"
const TIMEOUT_SEC := 60.0


## Answers like GodotSteam: the ticket comes later, through a signal.
class FakeSteam extends Object:
	signal get_ticket_for_web_api(auth_ticket: int, result: int, ticket_size: int, ticket_buffer: PackedByteArray)

	var result := 1
	var cancelled: Array[int] = []
	var _next := 7

	func getAuthTicketForWebApi(identity: String) -> int:
		_next += 1
		_answer.call_deferred(_next, ("ticket:" + identity).to_utf8_buffer())
		return _next

	func cancelAuthTicket(handle: int) -> void:
		cancelled.append(handle)

	func _answer(handle: int, ticket: PackedByteArray) -> void:
		# Someone else's ticket first, then ours in a buffer that is too large.
		get_ticket_for_web_api.emit(1, 1, 5, "other".to_utf8_buffer())
		var size := ticket.size()
		ticket.resize(2560)
		get_ticket_for_web_api.emit(handle, result, size, ticket)


func _initialize() -> void:
	create_timer(TIMEOUT_SEC).timeout.connect(func(): _check(false, "timed out"))
	_run.call_deferred()


func _run() -> void:
	var lobby := NodeTunnelLobby.new(OS.get_cmdline_user_args()[0], APP_ID)
	# The same value as in crates/lobby/src/steam.rs.
	for url in ["https://lobby.example.com", "https://Lobby.Example.com/", "lobby.example.com/path"]:
		if not _check(NodeTunnelLobby.new(url, APP_ID).steam_identity() == "89ac8928f1f8d795922e8d32", "identity of " + url):
			return

	if not _check(not await lobby.login_steam(), "fails without GodotSteam"):
		return

	var steam := FakeSteam.new()
	Engine.register_singleton("Steam", steam)
	steam.result = 2
	if not _check(not await lobby.login_steam(), "fails when Steam refuses a ticket"):
		return
	steam.result = 1
	if not _check(await lobby.login_steam(), "logs in"):
		return
	if not _check(lobby.player_id == "steam:76561190000000001", "is " + lobby.player_id):
		return
	if not _check(str(steam.cancelled) == "[8, 9]", "cancels its tickets"):
		return

	var room := await lobby.create_room()
	if not _check(not room.is_empty(), "gets a relay ticket"):
		return
	var peer := NodeTunnelPeer.new()
	peer.error.connect(func(msg): _check(false, "relay says: " + msg))
	peer.connect_with_ticket(room["relay_address"], room["ticket"], room["session_key"])
	root.multiplayer.multiplayer_peer = peer
	await peer.authenticated
	peer.host_room(true, "steam room")
	await peer.room_connected
	_check(true, "hosts room " + peer.room_id)

	Engine.unregister_singleton("Steam")
	steam.free()
	print("[steam] PASS")
	quit(0)


func _check(ok: bool, what: String) -> bool:
	if ok:
		print("[steam] ok: ", what)
	else:
		printerr("[steam] FAIL: ", what)
		quit(1)
	return ok
