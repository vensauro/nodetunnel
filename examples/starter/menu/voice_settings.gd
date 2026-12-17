class_name VoiceSettings
extends VBoxContainer
## Voice settings, built in code so the menu and the HUD can both show them:
## push to talk or voice activity, sensitivity with a level meter, the
## microphone, and an effect for your own voice. Everything goes through Net.

var mode := OptionButton.new()
var sensitivity := HSlider.new()
var meter := ProgressBar.new()
var mic := OptionButton.new()
var effect := OptionButton.new()


func _ready() -> void:
	var title := Label.new()
	title.text = "Voice"
	add_child(title)

	mode.add_item("Push to talk (hold V)", Net.VoiceMode.PUSH_TO_TALK)
	mode.add_item("Voice activity", Net.VoiceMode.VOICE_ACTIVITY)
	mode.add_item("Off", Net.VoiceMode.OFF)
	mode.select(mode.get_item_index(Net.voice_mode))
	mode.item_selected.connect(func(i): Net.set_voice_mode(mode.get_item_id(i)); _update())
	add_child(mode)

	# The slider is in decibels: sensitivity spans a wide range of levels.
	sensitivity.min_value = -60
	sensitivity.max_value = -10
	sensitivity.step = 1
	sensitivity.value = linear_to_db(Net.voice_sensitivity)
	sensitivity.tooltip_text = "Quietest sound sent as speech. Talk and watch the bar: keep the slider below your voice and above the room's noise."
	sensitivity.value_changed.connect(func(v): Net.set_voice_sensitivity(db_to_linear(v)))
	meter.min_value = -60
	meter.max_value = -10
	meter.show_percentage = false
	meter.custom_minimum_size.y = 6
	add_child(_row("Sensitivity", sensitivity))
	add_child(_row("Level", meter))

	var devices := AudioServer.get_input_device_list()
	for device in devices:
		mic.add_item(device)
	mic.select(max(devices.find(AudioServer.input_device), 0))
	mic.item_selected.connect(func(i): Net.set_microphone(mic.get_item_text(i)))
	add_child(_row("Microphone", mic))

	effect.add_item("None")
	for preset in NodeTunnelVoiceEffects.PRESETS:
		effect.add_item(String(preset).capitalize())
	effect.select(NodeTunnelVoiceEffects.PRESETS.find(Net.voice_effect) + 1)
	effect.item_selected.connect(func(i): Net.set_voice_effect(&"" if i == 0 else NodeTunnelVoiceEffects.PRESETS[i - 1]))
	add_child(_row("My effect", effect))
	_update()


func _process(_delta: float) -> void:
	if not is_visible_in_tree():
		return
	var level := Net.voice_levels().x
	meter.value = linear_to_db(level) if level > 0.0 else meter.min_value
	# Green while it counts as speech.
	var sending := Net.peer and Net.talking.has(Net.peer.get_unique_id())
	meter.modulate = Color(0.4, 1, 0.4) if sending else Color.WHITE


func _update() -> void:
	sensitivity.editable = Net.voice_mode == Net.VoiceMode.VOICE_ACTIVITY


func _row(label_text: String, field: Control) -> HBoxContainer:
	var row := HBoxContainer.new()
	var label := Label.new()
	label.text = label_text
	label.custom_minimum_size.x = 100
	field.size_flags_horizontal = Control.SIZE_EXPAND_FILL
	field.size_flags_vertical = Control.SIZE_SHRINK_CENTER
	row.add_child(label)
	row.add_child(field)
	return row
