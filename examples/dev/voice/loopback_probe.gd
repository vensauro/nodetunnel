extends SceneTree
## Runs the loopback with the real audio driver and microphone, with the
## output muted, and prints whether input and playback keep real time.
##   godot --path examples/dev --script res://voice/loopback_probe.gd

var loopback: NodeTunnelVoiceLoopback
var elapsed := 0.0
var next_print := 1.0


func _initialize() -> void:
	AudioServer.add_bus()
	var bus := AudioServer.bus_count - 1
	AudioServer.set_bus_name(bus, &"ProbeOut")
	AudioServer.set_bus_mute(bus, true)
	loopback = NodeTunnelVoiceLoopback.new()
	loopback.output_bus = &"ProbeOut"
	root.add_child(loopback)
	print("driver=%s mix_rate=%d input_mix_rate=%s input_device=%s" % [
		AudioServer.get_driver_name(), AudioServer.get_mix_rate(),
		AudioServer.get_input_mix_rate() if AudioServer.has_method("get_input_mix_rate") else "?",
		AudioServer.input_device])


func _process(delta: float) -> bool:
	elapsed += delta
	if elapsed >= next_print:
		next_print += 1.0
		var s := loopback.get_stats()
		print("%s: wall %.2f  input %.2f s  played %.0f ms  dropped %.0f ms  queue %.0f ms" % [
			s.source, s.wall_seconds, s.seconds, s.played_ms, s.dropped_ms, s.playback_ms])
	return elapsed > 6.0
