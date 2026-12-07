extends Node
## RPC target for smoke_test.gd. Lives at /root/Probe in both processes.

signal pong_received

var test: Object
var got_ping := false


@rpc("authority", "call_remote", "reliable")
func ping(text: String) -> void:
	got_ping = true
	test.on_ping(multiplayer.get_remote_sender_id(), text)


@rpc("any_peer", "call_remote", "reliable")
func pong(text: String) -> void:
	print("[host] pong from %d: %s" % [multiplayer.get_remote_sender_id(), text])
	pong_received.emit()
