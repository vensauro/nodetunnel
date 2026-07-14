extends Node2D

# Create GodotRelayPeer
var relay_peer := GodotRelayPeer.new()

func _ready():
	# Initialize the peer
	var err = relay_peer.initialize("127.0.0.1:8080", "some_app_id")
	
	# Log any client-side errors
	if err != Error.OK:
		print("Encountered error: " + str(err))
	
	# Tell Godot to use the GodotRelayPeer that we created
	multiplayer.multiplayer_peer = relay_peer

func _on_host_pressed() -> void:
	# Host a room when we press the host button
	relay_peer.host_room(false)

func _on_join_pressed() -> void:
	# Join a room when we press the join button
	relay_peer.join_room(%RoomId.text)
