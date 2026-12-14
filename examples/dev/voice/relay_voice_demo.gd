extends Control
## Voice chat through a relay. Run it in two windows (or on two machines):
## one hosts, the other joins with the code. Each window plays the others'
## voices on a NodeTunnelVoiceSpeaker made for every player heard.
## The relay must allow the app ID below and protocol 1.3.0_beta, e.g.
##   UDP_BIND_ADDRESS=0.0.0.0:18080 WHITELIST=voice_test ALLOWED_VERSIONS=1.3.0_beta cargo run -p relay-server

var peer: NodeTunnelPeer
var speakers := {}  # peer id -> NodeTunnelVoiceSpeaker

var relay_edit := LineEdit.new()
var app_edit := LineEdit.new()
var code_edit := LineEdit.new()
var voice_toggle := CheckButton.new()
var tone_toggle := CheckButton.new()
var status := Label.new()
var players := Label.new()


func _ready() -> void:
	var box := VBoxContainer.new()
	box.set_anchors_and_offsets_preset(Control.PRESET_FULL_RECT, Control.PRESET_MODE_MINSIZE, 24)
	add_child(box)

	relay_edit.text = "127.0.0.1:18080"
	app_edit.text = "voice_test"
	code_edit.placeholder_text = "room code"
	box.add_child(_row("Relay", relay_edit))
	box.add_child(_row("App ID", app_edit))

	var host := Button.new()
	host.text = "Host"
	host.pressed.connect(_connect.bind(true))
	var join := Button.new()
	join.text = "Join"
	join.pressed.connect(_connect.bind(false))
	var actions := HBoxContainer.new()
	actions.add_child(host)
	actions.add_child(code_edit)
	code_edit.custom_minimum_size.x = 120
	actions.add_child(join)
	box.add_child(actions)

	voice_toggle.text = "Send my voice"
	voice_toggle.button_pressed = true
	tone_toggle.text = "Send a test tone instead of the microphone"
	box.add_child(voice_toggle)
	box.add_child(tone_toggle)

	status.text = "Not connected. Use headphones."
	box.add_child(status)
	box.add_child(players)

	var back := Button.new()
	back.text = "Back"
	back.pressed.connect(func(): get_tree().change_scene_to_file("res://voice/voice_menu.tscn"))
	box.add_child(back)


func _row(label_text: String, field: Control) -> HBoxContainer:
	var row := HBoxContainer.new()
	var label := Label.new()
	label.text = label_text
	label.custom_minimum_size.x = 80
	field.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	row.add_child(label)
	row.add_child(field)
	return row


func _connect(hosting: bool) -> void:
	if peer:
		return
	peer = NodeTunnelPeer.new()
	peer.error.connect(func(msg): status.text = "Relay error: %s" % msg)
	peer.forced_disconnect.connect(func(): status.text = "Disconnected by the relay")
	if peer.connect_to_relay(relay_edit.text, app_edit.text) != OK:
		status.text = "Could not connect"
		peer = null
		return
	multiplayer.multiplayer_peer = peer
	status.text = "Connecting…"
	await peer.authenticated
	if hosting:
		peer.host_room(false, "voice demo")
	else:
		peer.join_room(code_edit.text.strip_edges().to_upper(), "voice demo")
	await peer.room_connected
	code_edit.text = peer.room_id
	status.text = "In room %s as player %d" % [peer.room_id, multiplayer.get_unique_id()]


func _process(_delta: float) -> void:
	if not peer:
		return
	peer.voice_enabled = voice_toggle.button_pressed
	peer.voice_test_tone = tone_toggle.button_pressed

	var stats := peer.get_voice_stats()
	var heard: Dictionary = stats.get("speakers", {})
	# A speaker for everyone heard, freed when they leave.
	for id in heard:
		if not speakers.has(id):
			var s := NodeTunnelVoiceSpeaker.new()
			s.peer_id = id
			add_child(s)
			speakers[id] = s
	for id in speakers.keys():
		if not heard.has(id):
			speakers[id].queue_free()
			speakers.erase(id)

	var lines := ["Me: %s, %.1f kbit/s, mic level %.2f" % [
		stats.get("source", "") if stats.get("sending", false) else "not sending",
		stats.get("kbps", 0.0), stats.get("input_level", 0.0)]]
	for id in speakers:
		var s: Dictionary = speakers[id].get_stats()
		lines.append("Player %d: %s  played %d, recovered %d, concealed %d, late %d, buffer %d ms" % [
			id, "TALKING" if speakers[id].is_talking() else "quiet",
			s.get("played", 0), s.get("fec", 0), s.get("concealed", 0), s.get("late", 0),
			s.get("buffered_ms", 0.0) + s.get("queued_ms", 0.0)])
	players.text = "\n".join(lines)
