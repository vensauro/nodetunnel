extends SceneTree
## Headless voice test through a real relay. Host and client each send a
## 440 Hz test tone and play the other's voice on a NodeTunnelVoiceSpeaker.
## Run both, sharing a directory:
##   godot --headless --path examples/dev --script res://voice/relay_voice_test.gd -- host <relay host:port> <dir>
##   godot --headless --path examples/dev --script res://voice/relay_voice_test.gd -- client <relay host:port> <dir>
## The relay must allow app ID "voice_test". Exit code 0 = pass. A fourth
## argument, the relay's public key, connects encrypted.

const APP_ID := "voice_test"
const TALK_SEC := 5.0
const TIMEOUT_SEC := 40.0

var role: String
var relay: String
var dir: String
var relay_key := ""
var peer: NodeTunnelPeer
var speaker: NodeTunnelVoiceSpeaker
## Set once this side has measured; the other side leaving is expected then.
var finishing := false


func _initialize() -> void:
	var args := OS.get_cmdline_user_args()
	if args.size() < 3:
		_fail("usage: -- host|client <relay host:port> <dir>")
		return
	role = args[0]
	relay = args[1]
	dir = args[2]
	# Optional: the relay's public key, to connect encrypted.
	relay_key = args[3] if args.size() > 3 else ""
	create_timer(TIMEOUT_SEC).timeout.connect(func(): _fail("timed out"))
	_run.call_deferred()


func _run() -> void:
	var code := ""
	if role == "client":
		while code.is_empty():
			code = _read("code.txt")
			if code.is_empty():
				await create_timer(0.2).timeout

	peer = NodeTunnelPeer.new()
	peer.error.connect(func(msg): if not finishing: _fail("relay error: %s" % msg))
	peer.voice_test_tone = true
	peer.voice_enabled = true
	if peer.connect_to_relay(relay, APP_ID, relay_key) != OK:
		_fail("connect failed")
		return
	root.multiplayer.multiplayer_peer = peer
	await peer.authenticated

	var other: int
	if role == "host":
		peer.host_room(false, "voice room")
		await peer.room_connected
		_write("code.txt", peer.room_id)
		other = await root.multiplayer.peer_connected
	else:
		peer.join_room(code, "voice client")
		await peer.room_connected
		other = 1
	_log("in room as %d, listening to %d" % [root.multiplayer.get_unique_id(), other])

	speaker = NodeTunnelVoiceSpeaker.new()
	speaker.peer_id = other
	root.add_child(speaker)

	var talking_seen := false
	var t := 0.0
	while t < TALK_SEC:
		await create_timer(0.1).timeout
		t += 0.1
		talking_seen = talking_seen or speaker.is_talking()

	var got := speaker.get_stats()
	var sent := peer.get_voice_stats()
	_log("sent %s" % _brief(sent))
	_log("heard %s" % got)
	finishing = true
	_write(role + ".done", "1")

	var failures: Array[String] = []
	if not talking_seen:
		failures.append("never saw the other player talking")
	if sent.sent < TALK_SEC * 40:
		failures.append("sent only %d frames" % sent.sent)
	# Frames rebuilt from the next packet's FEC count: with packet loss,
	# that is how most of them come back.
	var heard_frames: int = got.get("played", 0) + got.get("fec", 0)
	if heard_frames < TALK_SEC * 40:
		failures.append("played only %d frames" % heard_frames)
	# Concealed frames add a few zero crossings, so allow some slack.
	if absf(got.get("output_hz", 0.0) - 440.0) > 15.0:
		failures.append("heard %.1f Hz instead of 440" % got.get("output_hz", 0.0))
	if got.get("output_level", 0.0) < 0.1:
		failures.append("output level %.3f is too low" % got.get("output_level", 0.0))

	# Stay in the room until the other side has measured too.
	var other_role := "client" if role == "host" else "host"
	for i in 50:
		if not _read(other_role + ".done").is_empty():
			break
		await create_timer(0.2).timeout

	if failures.is_empty():
		_log("PASS")
		quit(0)
	else:
		for f in failures:
			_fail(f)


func _brief(d: Dictionary) -> String:
	return "sent=%d skipped_silent=%d kbps=%.1f source=%s" % [d.sent, d.skipped_silent, d.kbps, d.source]


func _read(file: String) -> String:
	var path := dir.path_join(file)
	return FileAccess.get_file_as_string(path).strip_edges() if FileAccess.file_exists(path) else ""


func _write(file: String, text: String) -> void:
	var f := FileAccess.open(dir.path_join(file), FileAccess.WRITE)
	f.store_string(text)
	f.close()


func _log(msg: String) -> void:
	print("[%s] %s" % [role, msg])


func _fail(msg: String) -> void:
	printerr("[%s] FAIL: %s" % [role, msg])
	quit(1)
