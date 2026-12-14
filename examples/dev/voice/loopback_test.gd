extends SceneTree
## Headless test of the voice loopback: a 440 Hz tone goes through Opus
## and back at the project's mix rate, with no network.
##   godot --headless --path examples/dev --script res://voice/loopback_test.gd
## Exit code 0 = pass.

const RUN_SEC := 3.0

var loopback: NodeTunnelVoiceLoopback
var elapsed := 0.0


func _initialize() -> void:
	loopback = NodeTunnelVoiceLoopback.new()
	loopback.test_tone = true
	root.add_child(loopback)


func _process(delta: float) -> bool:
	elapsed += delta
	if elapsed < RUN_SEC:
		return false

	var s: Dictionary = loopback.get_stats()
	print("[loopback] ", s)
	var failures: Array[String] = []
	var expected_packets: float = s.seconds * 50.0
	if absf(s.packets - expected_packets) > 3:
		failures.append("%d packets for %.2f s, expected about %d" % [s.packets, s.seconds, expected_packets])
	if absf(s.output_hz - 440.0) > 5.0:
		failures.append("tone came out at %.1f Hz" % s.output_hz)
	if s.output_level < 0.1:
		failures.append("output level %.3f is too low" % s.output_level)
	if s.kbps < 10.0 or s.kbps > 40.0:
		failures.append("%.1f kbit/s for a 24 kbit/s setting" % s.kbps)
	if s.codec_ms_per_second > 100.0:
		failures.append("codec used %.1f ms of CPU per second" % s.codec_ms_per_second)

	if failures.is_empty():
		print("PASS voice loopback at %d Hz, %.1f kbit/s, codec %.1f ms/s" % [s.mix_rate, s.kbps, s.codec_ms_per_second])
		quit(0)
	else:
		for f in failures:
			printerr("FAIL ", f)
		quit(1)
	return true
