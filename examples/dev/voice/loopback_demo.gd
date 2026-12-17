extends Control
## Talk and hear yourself through Opus, with no network. Shows the levels,
## bitrate and estimated latency, and lets you try effects on the decoded
## voice. Use headphones, or the speaker feeds back into the microphone.

const OUTPUT_BUS := &"VoiceOut"
const EFFECTS := ["None", "Radio", "Cave", "Underwater", "Monster", "Deep", "Chipmunk", "Ghost"]

var loopback: NodeTunnelVoiceLoopback
var input_meter := ProgressBar.new()
var output_meter := ProgressBar.new()
var stats_label := Label.new()
var tone_toggle := CheckButton.new()
var effect_picker := OptionButton.new()


func _ready() -> void:
	_ensure_output_bus()
	_build_ui()
	loopback = NodeTunnelVoiceLoopback.new()
	loopback.output_bus = OUTPUT_BUS
	add_child(loopback)


func _process(_delta: float) -> void:
	input_meter.value = loopback.get_input_level()
	output_meter.value = loopback.get_output_level()
	var s := loopback.get_stats()
	if s.is_empty():
		return
	stats_label.text = "\n".join([
		"Mix rate: %d Hz" % s.mix_rate,
		"Bitrate: %.1f kbit/s (%.0f-byte packets, %d of %d silent)" % [s.kbps, s.avg_packet_bytes, s.dtx_packets, s.packets],
		"Codec CPU: %.2f ms per second" % s.codec_ms_per_second,
		"Latency: about %.0f ms" % s.latency_ms,
		"  game frame %.1f + Opus frame %.1f + codec %.1f + queue %.1f + driver %.1f" % [s.capture_ms, s.frame_ms, s.codec_ms, s.playback_ms, s.output_ms],
		"Underruns: %d   Dropped: %.0f ms" % [s.underruns, s.dropped_ms],
	])


func _build_ui() -> void:
	var box := VBoxContainer.new()
	box.set_anchors_and_offsets_preset(Control.PRESET_FULL_RECT, Control.PRESET_MODE_MINSIZE, 24)
	add_child(box)

	var title := Label.new()
	title.text = "Voice loopback: microphone → Opus → speaker. Use headphones."
	box.add_child(title)

	for pair in [["Microphone", input_meter], ["Decoded", output_meter]]:
		var row := HBoxContainer.new()
		var label := Label.new()
		label.text = pair[0]
		label.custom_minimum_size.x = 120
		var meter: ProgressBar = pair[1]
		meter.max_value = 0.3
		meter.show_percentage = false
		meter.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		row.add_child(label)
		row.add_child(meter)
		box.add_child(row)

	tone_toggle.text = "Test tone instead of the microphone"
	tone_toggle.toggled.connect(_on_tone_toggled)
	box.add_child(tone_toggle)

	var effect_row := HBoxContainer.new()
	var effect_label := Label.new()
	effect_label.text = "Effect"
	effect_label.custom_minimum_size.x = 120
	for e in EFFECTS:
		effect_picker.add_item(e)
	effect_picker.item_selected.connect(_on_effect_selected)
	effect_row.add_child(effect_label)
	effect_row.add_child(effect_picker)
	box.add_child(effect_row)

	box.add_child(stats_label)

	var back := Button.new()
	back.text = "Back"
	back.pressed.connect(func(): get_tree().change_scene_to_file("res://voice/voice_menu.tscn"))
	box.add_child(back)

	if not ProjectSettings.get_setting("audio/driver/enable_input"):
		var warn := Label.new()
		warn.text = "audio/driver/enable_input is off: the microphone won't work."
		warn.modulate = Color.ORANGE
		box.add_child(warn)


func _on_tone_toggled(on: bool) -> void:
	loopback.stop()
	loopback.test_tone = on
	loopback.start()


func _ensure_output_bus() -> void:
	if AudioServer.get_bus_index(OUTPUT_BUS) >= 0:
		return
	AudioServer.add_bus()
	var index := AudioServer.bus_count - 1
	AudioServer.set_bus_name(index, OUTPUT_BUS)
	AudioServer.set_bus_send(index, &"Master")


func _on_effect_selected(index: int) -> void:
	var bus := AudioServer.get_bus_index(OUTPUT_BUS)
	while AudioServer.get_bus_effect_count(bus) > 0:
		AudioServer.remove_bus_effect(bus, 0)
	for effect in _effect_chain(EFFECTS[index]):
		AudioServer.add_bus_effect(bus, effect)


func _effect_chain(effect_name: String) -> Array[AudioEffect]:
	# The addon's presets; see addons/nodetunnel/voice/nodetunnel_voice_effects.gd.
	return NodeTunnelVoiceEffects.effects(StringName(effect_name.to_lower()))
