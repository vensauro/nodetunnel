extends Control
## Main menu: name, server settings, host, join by code, and the room list.
## It sits on top of the level and main.gd hides it while in a room.

@onready var name_edit: LineEdit = %NameEdit
@onready var code_edit: LineEdit = %CodeEdit
@onready var lobby_edit: LineEdit = %LobbyEdit
@onready var relay_edit: LineEdit = %RelayEdit
@onready var room_list: ItemList = %RoomList
@onready var status: Label = %Status
@onready var buttons: Array[Button] = [%HostPublic, %HostPrivate, %Join, %Refresh]
var relay_key_edit := LineEdit.new()


func _ready() -> void:
	name_edit.text = Net.player_name
	lobby_edit.text = Net.lobby_url
	relay_edit.text = Net.relay_address
	# Under the relay address: only used without a lobby.
	relay_key_edit.placeholder_text = "Relay key (optional, encrypts without a lobby)"
	relay_key_edit.text = Net.relay_key
	relay_edit.add_sibling(relay_key_edit)
	status.text = Net.last_reason

	%HostPublic.pressed.connect(_host.bind(true))
	%HostPrivate.pressed.connect(_host.bind(false))
	%Join.pressed.connect(_join)
	code_edit.text_submitted.connect(func(_t): _join())
	%Refresh.pressed.connect(_refresh)
	room_list.item_activated.connect(_on_room_activated)

	Net.status_changed.connect(_on_status)
	Net.rooms_listed.connect(_on_rooms_listed)
	Net.room_left.connect(_on_room_left)

	# Voice settings under the server addresses.
	%RelayEdit.get_parent().add_child(VoiceSettings.new())

	_apply_command_line()
	if not Net.is_busy():
		_refresh()


func _apply() -> void:
	Net.player_name = name_edit.text.strip_edges().left(Net.MAX_NAME_LEN)
	if Net.player_name.is_empty():
		Net.player_name = "Player%d" % randi_range(100, 999)
		name_edit.text = Net.player_name
	Net.lobby_url = lobby_edit.text.strip_edges()
	Net.relay_address = relay_edit.text.strip_edges()
	Net.relay_key = relay_key_edit.text.strip_edges()
	_set_busy(true)


func _host(public: bool) -> void:
	_apply()
	Net.host(public)


func _on_room_activated(index: int) -> void:
	code_edit.text = room_list.get_item_metadata(index)
	_join()


func _join() -> void:
	if code_edit.text.strip_edges().is_empty():
		status.text = "Type a room code first"
		return
	_apply()
	Net.join(code_edit.text)


func _refresh() -> void:
	var typed := name_edit.text.strip_edges().left(Net.MAX_NAME_LEN)
	if typed:
		Net.player_name = typed
	Net.lobby_url = lobby_edit.text.strip_edges()
	Net.relay_address = relay_edit.text.strip_edges()
	Net.relay_key = relay_key_edit.text.strip_edges()
	Net.list_rooms()


func _on_room_left(reason: String) -> void:
	_set_busy(false)
	status.text = reason
	_refresh()


func _set_busy(busy: bool) -> void:
	for b in buttons:
		b.disabled = busy


func _on_status(text: String) -> void:
	status.text = text


func _on_rooms_listed(rooms: Array) -> void:
	room_list.clear()
	for room in rooms:
		var players := "" if room.players < 0 else "  (%d)" % room.players
		var i := room_list.add_item("%s  %s%s" % [room.code, room.name, players])
		room_list.set_item_metadata(i, room.code)
	if rooms.is_empty():
		room_list.add_item("No public rooms. Host one!", null, false)


## godot -- --name=Ana --host | --join=CODE [--lobby=URL] [--relay=HOST:PORT] [--relay-key=KEY]
## Handy for starting two copies of the game at once. --lobby= with nothing
## after it connects straight to the relay.
func _apply_command_line() -> void:
	var args := {}
	for arg in OS.get_cmdline_user_args():
		var parts := arg.trim_prefix("--").split("=", true, 1)
		args[parts[0]] = parts[1] if parts.size() > 1 else ""
	if args.has("name"):
		name_edit.text = args.name
	if args.has("lobby"):
		lobby_edit.text = args.lobby
	if args.has("relay"):
		# Another relay: its key, or none, not the one saved for the last.
		relay_edit.text = args.relay
		relay_key_edit.text = args.get("relay-key", "")
	if args.has("host"):
		_host(true)
	elif args.has("join"):
		code_edit.text = args.join
		_join()
