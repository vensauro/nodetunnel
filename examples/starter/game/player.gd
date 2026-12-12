extends CharacterBody3D
## A player. The node is named after its peer ID, and that peer controls it:
## it moves itself and the MultiplayerSynchronizer sends its position to the
## others. Everyone else only shows it.

const SPEED := 6.0
const JUMP_VELOCITY := 5.0

var gravity: float = ProjectSettings.get_setting("physics/3d/default_gravity")


func _enter_tree() -> void:
	# Before _ready, so the synchronizer knows who sends.
	set_multiplayer_authority(name.to_int())


func _ready() -> void:
	$Camera3D.current = is_multiplayer_authority()
	var material := StandardMaterial3D.new()
	material.albedo_color = Color.from_hsv(fmod(name.to_int() * 0.618, 1.0), 0.6, 0.95)
	$Body.material_override = material
	Net.players_changed.connect(_update_name)
	_update_name()


func _update_name() -> void:
	$NameLabel.text = Net.players.get(name.to_int(), "")


func _physics_process(delta: float) -> void:
	if not is_multiplayer_authority():
		return
	if not is_on_floor():
		velocity.y -= gravity * delta

	var typing := get_viewport().gui_get_focus_owner() is LineEdit
	var input := Vector2.ZERO if typing else Input.get_vector("move_left", "move_right", "move_forward", "move_back")
	velocity.x = input.x * SPEED
	velocity.z = input.y * SPEED
	if not typing and Input.is_action_just_pressed("jump") and is_on_floor():
		velocity.y = JUMP_VELOCITY
	if input != Vector2.ZERO:
		$Body.rotation.y = atan2(-input.x, -input.y)
	move_and_slide()

	# Fell off the edge.
	if position.y < -20:
		position = Vector3(0, 2, 0)
		velocity = Vector3.ZERO
