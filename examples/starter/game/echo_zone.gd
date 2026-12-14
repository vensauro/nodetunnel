extends Area3D
## Players inside sound like they're in a cave to everyone. This is the
## "environment" layer of voice effects: every machine sees the same
## positions, so each one decides it by itself, with nothing sent.


func _ready() -> void:
	body_entered.connect(func(body): if body.has_method("set_in_echo"): body.set_in_echo(true))
	body_exited.connect(func(body): if body.has_method("set_in_echo"): body.set_in_echo(false))
