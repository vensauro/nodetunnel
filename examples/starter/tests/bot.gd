extends Node
## Plays the starter by itself, for automated tests. Net adds it when the game
## runs with --bot=host or --bot=guest. The host writes the room code to
## --code-file, the guest reads it from there and joins.
##   godot --path examples/starter -- --bot=host --name=Host --code-file=/tmp/code --host
##   godot --path examples/starter -- --bot=guest --name=Guest --code-file=/tmp/code
## Host: waits for the guest's player, its chat message, its movement and its
## voice, then kicks it. Guest: joins, sees both players, chats, walks, talks
## with push to talk (a test tone) and the monster effect, steps into the echo
## zone, expects the kick.
## Exit code 0 = pass.

const TIMEOUT_SEC := 60.0

var role := ""
var code_file := ""
var chat: Array[String] = []
var heard_talking := {}


func _ready() -> void:
	for arg in OS.get_cmdline_user_args():
		if arg.begins_with("--code-file="):
			code_file = arg.trim_prefix("--code-file=")
	Net.chat_received.connect(func(from, text): chat.append("%s: %s" % [from, text]))
	Net.status_changed.connect(func(text): _log("status: %s" % text))
	Net.talking_changed.connect(func(id, on): if on: heard_talking[id] = true)
	get_tree().create_timer(TIMEOUT_SEC).timeout.connect(func(): _fail("timed out"))
	if role == "host":
		_host.call_deferred()
	else:
		_guest.call_deferred()


func _host() -> void:
	await Net.room_joined
	_log("hosting %s" % Net.room_code)
	var f := FileAccess.open(code_file, FileAccess.WRITE)
	f.store_string(Net.room_code)
	f.close()

	await _until(func(): return _players().size() == 2 and Net.players.size() == 2)
	var guest_id: int = Net.players.keys().filter(func(id): return id != 1)[0]
	_log("guest %s joined as %d" % [Net.players[guest_id], guest_id])
	var guest: Node3D = _players_root().get_node(str(guest_id))
	var start := guest.position

	await _until(func(): return chat.has("Guest: hello from guest"))
	_log("chat from guest arrived")
	await _until(func(): return chat.has("Guest: done walking"))
	if guest.position.distance_to(start) < 1.0:
		_fail("the guest's movement did not arrive: %s" % guest.position)
		return
	_log("guest walked from %s to %s" % [start, guest.position])

	if not heard_talking.has(guest_id):
		_fail("never saw the guest talking")
		return
	var voice: Node = guest.get_node("Voice")
	var stats: Dictionary = voice.get_stats()
	if stats.get("played", 0) + stats.get("fec", 0) < 40:
		_fail("heard too little of the guest: %s" % stats)
		return
	var bus := AudioServer.get_bus_index(voice.bus)
	# Monster is 3 effects, the echo zone's cave 1 more.
	if Net.voice_effects.get(guest_id) != &"monster" or bus <= 0 or AudioServer.get_bus_effect_count(bus) != 4:
		_fail("the guest's voice should have monster and cave: %s, %d effects on bus %s" % [
			Net.voice_effects, AudioServer.get_bus_effect_count(bus), voice.bus])
		return
	_log("heard the guest: %d frames, effect %s" % [stats.played, Net.voice_effects[guest_id]])

	Net.say("hi guest")
	await _until(func(): return chat.has("Host: hi guest"))
	await get_tree().create_timer(1.0).timeout
	Net.kick(guest_id)
	await _until(func(): return _players().size() == 1 and Net.players.size() == 1)
	_log("guest kicked and despawned")
	_pass()


func _guest() -> void:
	var code := ""
	while code.is_empty():
		if FileAccess.file_exists(code_file):
			code = FileAccess.get_file_as_string(code_file).strip_edges()
		await get_tree().create_timer(0.2).timeout
	_log("joining %s" % code)
	var reasons: Array[String] = []
	Net.room_left.connect(func(reason): reasons.append(reason))
	Net.join(code)
	await Net.room_joined
	var me := str(multiplayer.get_unique_id())

	await _until(func(): return _players().size() == 2 and _players_root().has_node(me) and _players_root().has_node("1"))
	await _until(func(): return Net.players.get(1) == "Host")
	_log("sees both players, host is named %s" % Net.players[1])
	if not get_node("/root/Main/HudLayer/Hud").visible:
		_fail("the HUD is not shown")

	Net.say("hello from guest")
	Input.action_press("move_right")
	await get_tree().create_timer(1.5).timeout
	Input.action_release("move_right")
	_log("walked to %s" % _players_root().get_node(me).position)

	# Talk for 2 s with push to talk: a test tone instead of a microphone.
	var old_mode := Net.voice_mode
	Net.set_voice_effect(&"monster")
	Net.peer.voice_test_tone = true
	Net.peer.voice_enabled = true
	Net.voice_mode = Net.VoiceMode.PUSH_TO_TALK
	Net._apply_voice()
	Input.action_press("talk")
	await get_tree().create_timer(2.0).timeout
	Input.action_release("talk")
	await _until(func(): return not Net.talking.has(int(me)))
	_log("talked: %s" % Net.peer.get_voice_stats().sent)
	var body: CharacterBody3D = _players_root().get_node(me)
	body.position = Vector3(-18, 1, -18)  # into the echo zone
	await get_tree().create_timer(0.5).timeout
	# Not saved for next time.
	Net.voice_effect = &""
	Net.voice_mode = old_mode
	Net.save_settings()
	# Positions are sent every frame; give the last ones time to arrive.
	await get_tree().create_timer(0.5).timeout
	Net.say("done walking")

	await _until(func(): return chat.has("Host: hi guest"))
	_log("chat from host arrived")
	await _until(func(): return not reasons.is_empty())
	if not reasons[0].contains("Kicked"):
		_fail("left with %s" % reasons[0])
	await get_tree().process_frame
	await get_tree().process_frame
	if _players().size() != 0 or not get_node("/root/Main/MenuLayer/Menu").visible:
		_fail("still shows the room after the kick")
	_log("kicked: %s, back in the menu" % reasons[0])
	_pass()


func _players_root() -> Node:
	return get_node("/root/Main/Players")


func _players() -> Array:
	return _players_root().get_children().filter(func(n): return not n.is_queued_for_deletion())


func _until(condition: Callable) -> void:
	while not condition.call():
		await get_tree().process_frame


func _log(msg: String) -> void:
	print("[%s] %s" % [role, msg])


func _pass() -> void:
	_log("PASS")
	get_tree().quit(0)


func _fail(msg: String) -> void:
	printerr("[%s] FAIL: %s" % [role, msg])
	get_tree().quit(1)
