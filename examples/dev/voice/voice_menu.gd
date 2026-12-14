extends Control
## Picks a voice demo.


func _ready() -> void:
	var box := VBoxContainer.new()
	box.set_anchors_and_offsets_preset(Control.PRESET_CENTER)
	add_child(box)
	for pair in [["Loopback (no network)", "res://voice/loopback_demo.tscn"],
			["Voice chat through a relay", "res://voice/relay_voice_demo.tscn"]]:
		var b := Button.new()
		b.text = pair[0]
		b.pressed.connect(func(): get_tree().change_scene_to_file(pair[1]))
		box.add_child(b)
