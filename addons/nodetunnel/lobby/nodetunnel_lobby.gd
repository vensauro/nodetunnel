class_name NodeTunnelLobby
extends RefCounted
## Client for a NodeTunnel lobby: anonymous device login, the room list, and
## tickets to host or join rooms on the lobby's relays.
##
## The lobby is optional. Without one, use [method NodeTunnelPeer.connect_to_relay].
## [codeblock]
## var lobby := NodeTunnelLobby.new("https://lobby.example.com", "my-app-id")
## if not await lobby.login_device():
##     return
## var room := await lobby.create_room()
## peer.connect_with_ticket(room.relay_address, room.ticket)
## await peer.authenticated
## peer.host_room(true, "My Game")
## [/codeblock]
## Every call returns an empty value on failure and emits [signal error].

## Emitted when a call fails, with a message fit to show the player.
signal error(message: String)

const LOGIN_MESSAGE := "gdrelay-device-login-v1\n%s\n%s"
const TIMEOUT_SEC := 10.0

var base_url: String
var app_id: String
## Where the device key is stored. Deleting the file makes a new player.
var key_path: String
## Bearer token of the current session, empty when logged out.
var session := ""
## This player's ID, for example [code]device:3f9a…[/code].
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
	if not res.ok:
		return false
	session = res.body.get("session", "")
	player_id = res.body.get("player_id", "")
	return session != ""


## Public rooms of this app. Each has [code]code[/code], [code]metadata[/code]
## and [code]players[/code].
func list_rooms() -> Array:
	var res := await _request(HTTPClient.METHOD_GET, "/v1/rooms")
	return res.body.get("rooms", []) if res.ok else []


## A ticket to host a new room. Returns [code]{relay_address, ticket, relay_id}[/code],
## or an empty dictionary. Connect with [method NodeTunnelPeer.connect_with_ticket],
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
	tree.root.add_child(http)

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
