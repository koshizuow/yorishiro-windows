## Yorishiro's platform layer for Windows (res://platform/ in the Windows build; the core loads it through
## lib/platform.gd and calls these hooks where its own Linux parts would be):
##   stage_output()                 the stage to OBS through Spout2, and the Windows virtual camera (spout_output.gd)
##   add_output_rows(panel, anchor) their switches in the camera panel, where Linux has the PipeWire and v4l2 rows
##   automation(automation, args)   --spout-test and --camera-on
## Translations of these strings: i18n/windows.csv.
extends RefCounted

const SpoutOutput = preload("res://platform/spout_output.gd")

func stage_output() -> Node:
	return SpoutOutput.new()

## the Spout2 switch with its status, then the virtual camera's; returns the box, the last row added
func add_output_rows(panel: Node, anchor: Node) -> Node:
	var output = panel.get_tree().get_first_node_in_group("output:spout")
	if output == null:
		return null
	var box := VBoxContainer.new()
	box.name = "StageOutputRow"
	_switch(box, "StageOutput", "Send the stage to OBS (Spout2, transparent)",
		"In OBS add a \"Spout2 Capture\" source (obs-spout2 plugin) and pick Yorishiro. Only the stage is sent, without buttons or settings.",
		output.enabled, func (on): output.enabled = on, output.status_changed, output.status, output.status_ok)
	# the virtual camera, fed by the same frames
	_switch(box, "VirtualCameraWin", "Virtual camera (\"Yorishiro\" in camera lists)",
		"Discord, Zoom, browsers and OBS can pick Yorishiro as a camera. Programs that keep transparency get it, others show green behind the model.",
		output.camera_enabled, func (on): output.camera_enabled = on, output.camera_status_changed, output.camera_status, output.camera_status_ok)
	var parent: Node = anchor.get_parent()
	parent.add_child(box)
	parent.move_child(box, anchor.get_index() + 1)
	return box

## a switch and the status line under it
func _switch(box: VBoxContainer, name: String, text: String, tip: String, on: bool, set_on: Callable, changed: Signal,
		status: String, ok: bool) -> void:
	var toggle := CheckButton.new()
	toggle.name = name + "Toggle"
	toggle.text = text
	toggle.tooltip_text = tip
	toggle.button_pressed = on
	toggle.toggled.connect(set_on)
	box.add_child(toggle)
	var state := Label.new()
	state.name = name + "Status"
	state.theme_type_variation = &"SubscriptLabel"
	state.autowrap_mode = TextServer.AUTOWRAP_WORD_SMART
	box.add_child(state)
	var show := func (t: String, good: bool):
		state.text = t
		state.visible = t != ""
		state.modulate = Color.WHITE if good else Color(1, 0.45, 0.45)
	changed.connect(show)
	show.call(status, ok)

## --camera-on: the virtual camera on at start (it feeds only while a program reads it)
## --spout-test[=<s>]: send the stage to Spout2 for s seconds (default 5), print the frames sent and skipped and the
##   output's state; with --hold-output it keeps sending until the app quits
func automation(auto: Node, args: Dictionary) -> void:
	var out = auto.get_tree().get_first_node_in_group("output:spout")
	if args.has("camera-on") and out:
		out.camera_enabled = true
		print("[automation] virtual camera: %s" % (out.camera_status if out.camera_status else "on"))
	if args.has("spout-test"):
		var seconds := float(args["spout-test"]) if str(args["spout-test"]).is_valid_float() else 5.0
		if out == null:
			print("[automation] spout: no Spout2 output on this system")
			return
		out.enabled = true
		var start := Time.get_ticks_msec()
		await auto.get_tree().create_timer(seconds).timeout
		var secs := (Time.get_ticks_msec() - start) / 1000.0
		print("[automation] spout: %s, %d frames sent (%.1f fps), %d skipped, GPU path \"%s\", status \"%s\"" % [
			"ok" if out.running and out.sent > 0 else "FAILED", out.sent, out.sent / secs, out.skipped, out.gpu_mode, out.status])
		if not args.has("hold-output"):
			out.enabled = false
