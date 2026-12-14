class_name NodeTunnelVoiceEffects
extends RefCounted
## Ready-made voice effects for [NodeTunnelVoiceSpeaker] and
## [NodeTunnelVoiceSpeaker3D], built from Godot's own audio effects.
##
## Each speaker gets its own bus, so every player can sound different. Which
## player gets which effect is up to your game: send the preset's name with an
## RPC, like any other player state, and apply it on every machine.
## [codeblock]
## NodeTunnelVoiceEffects.apply($Head/Voice, [&"monster"])
## NodeTunnelVoiceEffects.apply($Head/Voice, [&"monster", &"cave"])  # stacked
## NodeTunnelVoiceEffects.apply($Head/Voice, [])                     # back to normal
## [/codeblock]
## Copy this file into your game to change or add presets.

const PRESETS: Array[StringName] = [&"radio", &"cave", &"underwater", &"monster", &"deep", &"chipmunk", &"ghost"]

const _BUS_META := &"nodetunnel_voice_bus"
const _SEND_META := &"nodetunnel_voice_send"


## Puts [param presets] on [param speaker]'s voice, in order. An empty list
## removes them. Unknown names are skipped.
static func apply(speaker: Node, presets: Array) -> void:
	var chain: Array[AudioEffect] = []
	for preset in presets:
		chain.append_array(effects(preset))
	if chain.is_empty():
		_remove_bus(speaker)
		return

	var bus := _bus_for(speaker)
	var index := AudioServer.get_bus_index(bus)
	while AudioServer.get_bus_effect_count(index) > 0:
		AudioServer.remove_bus_effect(index, 0)
	for effect in chain:
		AudioServer.add_bus_effect(index, effect)


## The effects for one preset, new each call. Empty for an unknown name.
static func effects(preset: StringName) -> Array[AudioEffect]:
	var chain: Array[AudioEffect] = []
	match preset:
		&"radio":
			var high := AudioEffectHighPassFilter.new()
			high.cutoff_hz = 300
			var low := AudioEffectLowPassFilter.new()
			low.cutoff_hz = 3000
			var dist := AudioEffectDistortion.new()
			dist.mode = AudioEffectDistortion.MODE_LOFI
			dist.drive = 0.4
			chain.assign([high, low, dist])
		&"cave":
			var reverb := AudioEffectReverb.new()
			reverb.room_size = 0.9
			reverb.damping = 0.3
			reverb.wet = 0.5
			chain.assign([reverb])
		&"underwater":
			var low := AudioEffectLowPassFilter.new()
			low.cutoff_hz = 500
			var chorus := AudioEffectChorus.new()
			chorus.wet = 0.6
			var reverb := AudioEffectReverb.new()
			reverb.room_size = 0.6
			reverb.damping = 0.8
			reverb.wet = 0.4
			chain.assign([low, chorus, reverb])
		&"monster":
			var pitch := AudioEffectPitchShift.new()
			pitch.pitch_scale = 0.6
			pitch.oversampling = 8
			var dist := AudioEffectDistortion.new()
			dist.mode = AudioEffectDistortion.MODE_OVERDRIVE
			dist.drive = 0.3
			var reverb := AudioEffectReverb.new()
			reverb.room_size = 0.8
			reverb.wet = 0.3
			chain.assign([pitch, dist, reverb])
		&"deep":
			var pitch := AudioEffectPitchShift.new()
			pitch.pitch_scale = 0.75
			chain.assign([pitch])
		&"chipmunk":
			var pitch := AudioEffectPitchShift.new()
			pitch.pitch_scale = 1.8
			chain.assign([pitch])
		&"ghost":
			var pitch := AudioEffectPitchShift.new()
			pitch.pitch_scale = 0.9
			var delay := AudioEffectDelay.new()
			delay.tap1_delay_ms = 180
			delay.tap1_level_db = -8
			delay.tap2_delay_ms = 360
			delay.tap2_level_db = -14
			var reverb := AudioEffectReverb.new()
			reverb.room_size = 1.0
			reverb.wet = 0.6
			chain.assign([pitch, delay, reverb])
	return chain


# A bus just for this speaker, sending to the bus it used before.
static func _bus_for(speaker: Node) -> StringName:
	if speaker.has_meta(_BUS_META):
		var existing: StringName = speaker.get_meta(_BUS_META)
		if AudioServer.get_bus_index(existing) != -1:
			return existing
	var name := StringName("Voice_%d" % speaker.get_instance_id())
	var send: StringName = speaker.get(&"bus")
	AudioServer.add_bus()
	var index := AudioServer.bus_count - 1
	AudioServer.set_bus_name(index, name)
	AudioServer.set_bus_send(index, send)
	speaker.set_meta(_BUS_META, name)
	speaker.set_meta(_SEND_META, send)
	speaker.set(&"bus", name)
	var cleanup := _remove_bus.bind(speaker)
	if not speaker.tree_exiting.is_connected(cleanup):
		speaker.tree_exiting.connect(cleanup)
	return name


static func _remove_bus(speaker: Node) -> void:
	if not speaker.has_meta(_BUS_META):
		return
	var index := AudioServer.get_bus_index(speaker.get_meta(_BUS_META))
	if index != -1:
		AudioServer.remove_bus(index)
	speaker.set(&"bus", speaker.get_meta(_SEND_META))
	speaker.remove_meta(_BUS_META)
	speaker.remove_meta(_SEND_META)
