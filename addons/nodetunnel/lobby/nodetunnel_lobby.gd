class_name NodeTunnelLobby
extends RefCounted
## Client for a NodeTunnel lobby: anonymous device or Steam login, the room
## list, and tickets to host or join rooms on the lobby's relays.
##
## The lobby is optional. Without one, use [method NodeTunnelPeer.connect_to_relay].
## [codeblock]
## var lobby := NodeTunnelLobby.new("https://lobby.example.com", "my-app-id")
## if not await lobby.login_device():
##     return
## var room := await lobby.create_room()
## peer.connect_with_ticket(room.relay_address, room.ticket, room.session_key)
## await peer.authenticated
## peer.host_room(true, "My Game")
## [/codeblock]
## Every call returns an empty value on failure and emits [signal error].

## Emitted when a call fails, with a message fit to show the player.
signal error(message: String)

const LOGIN_MESSAGE := "gdrelay-device-login-v1\n%s\n%s"
const TIMEOUT_SEC := 10.0
const STEAM_RESULT_OK := 1

var base_url: String
var app_id: String
## Where the device key is stored. Deleting the file makes a new player.
var key_path: String
## Bearer token of the current session, empty when logged out.
var session := ""
## This player's ID, for example [code]device:3f9a…[/code] or
## [code]steam:7656…[/code].
var player_id := ""


func _init(lobby_url: String, app: String, device_key_path := "") -> void:
	base_url = lobby_url.trim_suffix("/")
	app_id = app
	key_path = device_key_path if device_key_path else "user://nodetunnel/device_%s.key" % app


## Logs in with this device's anonymous key, making the key on first run.
## Returns [code]true[/code] on success.
func login_device() -> bool:
	var key := _load_or_create_key()
	if key == null:
		return false

	var res := await _request(HTTPClient.METHOD_POST, "/v1/auth/device/challenge", {app = app_id})
	if not res.ok:
		return false
	var challenge: String = res.body.get("challenge", "")

	res = await _request(HTTPClient.METHOD_POST, "/v1/auth/device/login", {
		app = app_id,
		challenge = challenge,
		public_key = key.get_public_key(),
		signature = key.sign(LOGIN_MESSAGE % [app_id, challenge]),
	})
	return _start_session(res)


## Logs in as the current Steam user. Needs GodotSteam, already initialized
## and running its callbacks, and Steam login set up for this app on the lobby.
## Returns [code]true[/code] on success. On failure the game can fall back to
## [method login_device], which is a different player.
func login_steam() -> bool:
	# Looked up at runtime, so the addon works without GodotSteam.
	var steam: Object = Engine.get_singleton("Steam") if Engine.has_singleton("Steam") else null
	if steam == null or not steam.has_method("getAuthTicketForWebApi"):
		_fail("Steam is not available")
		return false

	# The callback may come for a ticket the game requested itself.
	var answers := {}
	var on_ticket := func(handle: int, result: int, size: int, buffer: Variant) -> void:
		answers[handle] = PackedByteArray(buffer).slice(0, size) if result == STEAM_RESULT_OK else PackedByteArray()
	steam.connect("get_ticket_for_web_api", on_ticket)
	var handle: int = steam.call("getAuthTicketForWebApi", steam_identity())
	var tree := Engine.get_main_loop() as SceneTree
	var deadline := Time.get_ticks_msec() + int(TIMEOUT_SEC * 1000)
	while handle != 0 and not answers.has(handle) and Time.get_ticks_msec() < deadline:
		await tree.process_frame
	steam.disconnect("get_ticket_for_web_api", on_ticket)

	var ticket: PackedByteArray = answers.get(handle, PackedByteArray())
	var ok := false
	if ticket.is_empty():
		_fail("Steam did not provide a login ticket")
	else:
		ok = await login_steam_ticket(ticket)
	if handle != 0:
		# The lobby has checked it; from here on nobody else can use it.
		steam.call("cancelAuthTicket", handle)
	return ok


## Like [method login_steam], for games that don't use GodotSteam: pass the
## ticket from [code]GetAuthTicketForWebApi[/code], made with
## [method steam_identity] as its identity. Cancel the ticket afterwards.
func login_steam_ticket(ticket: PackedByteArray) -> bool:
	var res := await _request(HTTPClient.METHOD_POST, "/v1/auth/steam/login", {
		app = app_id,
		ticket = ticket.hex_encode(),
	})
	return _start_session(res)


## The identity Steam tickets for this lobby must be made with. It comes from
## the lobby's address, so a ticket sent to one lobby is useless on another.
func steam_identity() -> String:
	var url := base_url.strip_edges().to_lower()
	var host := url.get_slice("://", 1) if url.contains("://") else url
	return ("nodetunnel-steam-v1\n" + host.get_slice("/", 0)).sha256_text().left(24)


## Public rooms of this app. Each has [code]code[/code], [code]metadata[/code]
## and [code]players[/code].
func list_rooms() -> Array:
	var res := await _request(HTTPClient.METHOD_GET, "/v1/rooms")
	return res.body.get("rooms", []) if res.ok else []


## A ticket to host a new room. Returns
## [code]{relay_address, ticket, session_key, relay_id}[/code], or an empty
## dictionary. Pass the first three to [method NodeTunnelPeer.connect_with_ticket],
## then call [method NodeTunnelPeer.host_room].
func create_room() -> Dictionary:
	var res := await _request(HTTPClient.METHOD_POST, "/v1/rooms")
	return res.body if res.ok else {}


## A ticket to join room [param code], like [method create_room]. Connect with
## [method NodeTunnelPeer.connect_with_ticket], then call [method NodeTunnelPeer.join_room].
func join_room(code: String) -> Dictionary:
	var res := await _request(HTTPClient.METHOD_POST, "/v1/rooms/%s/join" % code.uri_encode())
	return res.body if res.ok else {}


## Ends the session on the lobby.
func logout() -> void:
	if session:
		await _request(HTTPClient.METHOD_POST, "/v1/auth/logout")
	session = ""
	player_id = ""


func _start_session(res: Dictionary) -> bool:
	if not res.ok:
		return false
	session = res.body.get("session", "")
	player_id = res.body.get("player_id", "")
	return session != ""


func _load_or_create_key() -> NodeTunnelDeviceKey:
	if FileAccess.file_exists(key_path):
		var key := NodeTunnelDeviceKey.from_seed(FileAccess.get_file_as_bytes(key_path))
		if key:
			return key
		push_warning("[NodeTunnel] device key at %s is invalid, making a new one" % key_path)

	var key := NodeTunnelDeviceKey.generate()
	DirAccess.make_dir_recursive_absolute(key_path.get_base_dir())
	var file := FileAccess.open(key_path, FileAccess.WRITE)
	if file == null:
		_fail("Could not save the device key: %s" % error_string(FileAccess.get_open_error()))
		return null
	file.store_buffer(key.get_seed())
	file.close()
	return key


func _request(method: HTTPClient.Method, path: String, body: Variant = null) -> Dictionary:
	var tree := Engine.get_main_loop() as SceneTree
	var http := HTTPRequest.new()
	http.timeout = TIMEOUT_SEC
	# Called from a _ready, the tree may still be adding nodes; wait for that.
	tree.root.add_child.call_deferred(http)
	for i in 3:
		await tree.process_frame
		if http.is_inside_tree():
			break
	if not http.is_inside_tree():
		http.free()
		return _fail("Lobby request failed: the scene tree is not running")

	var headers := PackedStringArray(["Content-Type: application/json"])
	if session:
		headers.append("Authorization: Bearer " + session)
	var data := "" if body == null else JSON.stringify(body)

	var err := http.request(base_url + path, headers, method, data)
	if err != OK:
		http.queue_free()
		return _fail("Lobby request failed: %s" % error_string(err))

	var result: Array = await http.request_completed
	http.queue_free()
	if result[0] != HTTPRequest.RESULT_SUCCESS:
		return _fail("Lobby unreachable (%d)" % result[0])

	var status: int = result[1]
	var text: String = (result[3] as PackedByteArray).get_string_from_utf8()
	var parsed: Variant = JSON.parse_string(text) if text else {}
	if not parsed is Dictionary:
		parsed = {}

	if status >= 400:
		if status == 401:
			session = ""
		return _fail(parsed.get("error", "Lobby error %d" % status), status)
	return {ok = true, status = status, body = parsed}


func _fail(message: String, status := 0) -> Dictionary:
	push_warning("[NodeTunnel] " + message)
	error.emit(message)
	return {ok = false, status = status, body = {}, error = message}
