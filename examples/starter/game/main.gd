extends Node
## The whole game in one scene: the level is always loaded, the menu sits on
## top of it, and the HUD shows while in a room. Keeping the level loaded
## means the Players node exists on every machine before anyone joins, so the
## MultiplayerSpawner can always place players.
##
## The host spawns a player for everyone in the room; the spawner makes the
## same nodes appear for the others.

const PLAYER := preload("res://game/player.tscn")

@onready var players_root: Node3D = $Players
@onready var menu: Control = $MenuLayer/Menu
@onready var hud: Control = $HudLayer/Hud
@onready var player_list: VBoxContainer = %PlayerList
@onready var chat_log: RichTextLabel = %ChatLog
@onready var chat_input: LineEdit = %ChatInput


func _ready() -> void:
	%CopyCode.pressed.connect(func(): DisplayServer.clipboard_set(Net.room_code))
	%Leave.pressed.connect(Net.leave)
	chat_input.text_submitted.connect(_on_chat_submitted)
	Net.room_joined.connect(_on_room_joined)
	Net.room_left.connect(_on_room_left)
	Net.chat_received.connect(_on_chat)
	Net.players_changed.connect(_update_player_list)
	multiplayer.peer_connected.connect(_spawn_player)
	multiplayer.peer_disconnected.connect(_despawn_player)
	hud.hide()
	# Voice settings in the room panel too, above Leave.
	var voice := VoiceSettings.new()
	%Leave.add_sibling(voice)
	%Leave.get_parent().move_child(voice, %Leave.get_index())


func _on_room_joined() -> void:
	menu.hide()
	hud.show()
	%RoomLabel.text = "Room %s" % Net.room_code
	chat_log.clear()
	_update_player_list()
	if multiplayer.is_server():
		_spawn_player(1)


func _on_room_left(_reason: String) -> void:
	for player in players_root.get_children():
		player.queue_free()
	$MenuCamera.current = true
	hud.hide()
	menu.show()


func _unhandled_input(event: InputEvent) -> void:
	if not hud.visible:
		return
	if event.is_action_pressed("chat"):
		chat_input.grab_focus()
		get_viewport().set_input_as_handled()
	elif event.is_action_pressed("ui_cancel") and chat_input.has_focus():
		chat_input.release_focus()


func _spawn_player(id: int) -> void:
	if not multiplayer.is_server() or players_root.has_node(str(id)):
		return
	var player := PLAYER.instantiate()
	player.name = str(id)
	player.position = Vector3(randf_range(-4, 4), 1, randf_range(-4, 4))
	# true: keep the name, so the node path is the same for everyone.
	players_root.add_child(player, true)


func _despawn_player(id: int) -> void:
	if not multiplayer.is_server():
		return
	var player := players_root.get_node_or_null(str(id))
	if player:
		player.queue_free()
func _update_player_list() -> void:
	for child in player_list.get_children():
		child.queue_free()
	for id in Net.players:
		var row := HBoxContainer.new()
		var label := Label.new()
		label.text = Net.players[id] + (" (host)" if id == 1 else "")
		label.size_flags_horizontal = Control.SIZE_EXPAND_FILL
		row.add_child(label)
		if multiplayer.is_server() and id != 1:
			var kick := Button.new()
			kick.text = "Kick"
			kick.pressed.connect(Net.kick.bind(id))
			row.add_child(kick)
			var ban := Button.new()
			ban.text = "Ban"
			ban.pressed.connect(Net.ban.bind(id))
			row.add_child(ban)
		player_list.add_child(row)


func _on_chat_submitted(text: String) -> void:
	Net.say(text)
	chat_input.clear()
	chat_input.release_focus()


func _on_chat(from: String, text: String) -> void:
	chat_log.append_text("[b]%s:[/b] %s\n" % [from.replace("[", "[lb]"), text.replace("[", "[lb]")])
