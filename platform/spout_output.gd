## Sends the stage to OBS and other apps through Spout2 with alpha (Windows; the counterpart of the PipeWire output).
## The SpoutStageOut node (addons/yorishiro_spout, crates/spout-gd) shares a Direct3D 11 texture. Godot's Vulkan
## device on Windows cannot share its textures with Direct3D, so each frame is read back without stalling
## (RenderingDevice.texture_get_data_async, ready a frame or two later) and uploaded. OBS receives it with a
## "Spout2 Capture" source (the obs-spout2 plugin; set its composite mode to "Premultiplied Alpha"). Only the stage
## goes out, not the settings or buttons.
## The same frames feed the virtual camera (VirtualCameraOut, the DLL from crates/vcam-win), which Discord, Zoom,
## browsers and OBS list as "Yorishiro" ("Yorishiro 2" for a second copy), copied only while a program reads it.
## With the Direct3D 12 renderer the Spout frames stay on the graphics card (SpoutStageOut.gpu_*, crates/spout-gd
## src/gpu.rs): the stage is copied into a shared texture with texture_copy and handed to Spout behind a fence. The
## virtual camera still reads back, it needs the pixels on the CPU.
## Saved in the profile as window.spout_out and window.virtual_camera.
extends Node

signal status_changed(text: String, ok: bool)
signal camera_status_changed(text: String, ok: bool)

const Instance = preload("res://lib/instance.gd")
## readbacks in flight; more means the GPU is behind, skip a frame rather than queue them
const MAX_PENDING = 2

var enabled := false:
	set(on):
		if on == enabled:
			return
		enabled = on
		if on:
			_start()
		else:
			_stop()
var status := ""
var status_ok := true
var camera_enabled := false:
	set(on):
		if on == camera_enabled:
			return
		camera_enabled = on
		if on:
			_start_camera()
		else:
			_camera_on = false
			_set_camera_status("", true)
var camera_status := ""
var camera_status_ok := true
## the colour a program that ignores alpha shows behind the model, for a chroma key
var camera_background := 0x00ff00
var _cam: RefCounted
var _camera_on := false
var _camera_state := ""

var _viewport: Viewport
var _out: RefCounted
var _running := false
## frames are going out, the stage keeps drawing while the window cannot
var running: bool:
	get: return _running or _camera_wanted()
var _pending := 0
var _state := ""
## frames sent and skipped, for tests
var sent := 0
var skipped := 0
## the GPU path (Direct3D 12): "" not tried, "on", or why it is off
var gpu_mode := ""
var _gpu_tex := RID()
var _gpu_size := Vector2i.ZERO
var _gpu_copied := false

func _init() -> void:
	name = "SpoutOutput"
	add_to_group("persist")
	add_to_group("output:spout")

func _ready() -> void:
	RenderingServer.frame_post_draw.connect(_send_frame)

## the name receivers list: Yorishiro, Yorishiro-2 for a second copy
func sender_name() -> String:
	return Instance.name_with("-")

func _start() -> void:
	var stage = get_tree().get_first_node_in_group("system:stage")
	_viewport = stage.capture_viewport if stage else get_viewport()
	if not ClassDB.class_exists(&"SpoutStageOut"):
		_set_status(tr("The Spout2 output is not built (addons/yorishiro_spout)."), false)
		return
	if RenderingServer.get_rendering_device() == null:
		_set_status(tr("Sending to OBS needs the Vulkan renderer (Forward+ or Mobile)."), false)
		return
	if _out == null:
		_out = ClassDB.instantiate(&"SpoutStageOut")
	var err: String = _out.start(sender_name())
	if err:
		_set_status(err, false)
		return
	_running = true
	_state = ""
	sent = 0
	skipped = 0
	_set_status(tr("Starting..."), true)

func _stop() -> void:
	if _gpu_tex.is_valid():
		RenderingServer.get_rendering_device().free_rid(_gpu_tex)
		_gpu_tex = RID()
	_gpu_size = Vector2i.ZERO
	_gpu_copied = false
	gpu_mode = ""
	if _out:
		_out.stop()
	_running = false
	_set_status("", true)

func _exit_tree() -> void:
	_stop()

## which of the virtual cameras this copy feeds: 0 "Yorishiro", 1 "Yorishiro 2"
func camera_index() -> int:
	return clampi(Instance.number() - 1, 0, 1)

## the camera DLL: next to the exe in an export (the .gdextension lists it as a dependency), in the addon otherwise
func _camera_dll() -> String:
	var beside := OS.get_executable_path().get_base_dir().path_join("yorishiro-cam.dll")
	if FileAccess.file_exists(beside):
		return beside
	return ProjectSettings.globalize_path("res://addons/yorishiro_spout/lib/yorishiro-cam.dll")

func _start_camera() -> void:
	if not ClassDB.class_exists(&"VirtualCameraOut"):
		_set_camera_status(tr("The Spout2 output is not built (addons/yorishiro_spout)."), false)
		return
	var stage = get_tree().get_first_node_in_group("system:stage")
	if _viewport == null:
		_viewport = stage.capture_viewport if stage else get_viewport()
	if _cam == null:
		_cam = ClassDB.instantiate(&"VirtualCameraOut")
	var err: String = _cam.install(_camera_dll(), camera_index())
	if err:
		_set_camera_status(err, false)
		return
	_camera_on = true
	_camera_state = ""

func _camera_wanted() -> bool:
	return _camera_on and _cam.wanted()

## the GPU path: hand over the copy the last frame made, then make this frame's copy (the stage drawn by now)
func _gpu_frame() -> bool:
	if gpu_mode != "" and gpu_mode != "on":
		return false
	if RenderingServer.get_current_rendering_driver_name() != "d3d12":
		gpu_mode = "not Direct3D 12"
		return false
	var rd := RenderingServer.get_rendering_device()
	var stage_tex := RenderingServer.texture_get_rd_texture(_viewport.get_texture().get_rid())
	if not stage_tex.is_valid():
		return true
	var size := Vector2i(_viewport.get_texture().get_size())
	if _gpu_copied and size == _gpu_size:
		var err: String = _out.gpu_frame()
		if err:
			gpu_mode = err
			_set_status(err, false)
			return false
		sent += 1
	if size != _gpu_size:
		if _gpu_tex.is_valid():
			rd.free_rid(_gpu_tex)
			_gpu_tex = RID()
		_gpu_copied = false
		var image: int = _out.gpu_prepare(size.x, size.y)
		if image == 0:
			gpu_mode = _out.last_error()
			push_warning("Spout2 GPU path off: %s" % gpu_mode)
			return false
		var fmt := rd.texture_get_format(stage_tex)
		_gpu_tex = rd.texture_create_from_extension(RenderingDevice.TEXTURE_TYPE_2D, fmt.format,
			RenderingDevice.TEXTURE_SAMPLES_1, RenderingDevice.TEXTURE_USAGE_CAN_COPY_TO_BIT | RenderingDevice.TEXTURE_USAGE_SAMPLING_BIT,
			image, size.x, size.y, 1, 1)
		if not _gpu_tex.is_valid():
			gpu_mode = "Godot could not use the shared texture (format %d)" % fmt.format
			push_warning("Spout2 GPU path off: %s" % gpu_mode)
			return false
		_gpu_size = size
		gpu_mode = "on"
	var copied := rd.texture_copy(stage_tex, _gpu_tex, Vector3.ZERO, Vector3.ZERO, Vector3(size.x, size.y, 1), 0, 0, 0, 0)
	_gpu_copied = copied == OK
	return true

func _send_frame() -> void:
	if not _running and not _camera_wanted():
		return
	# Spout on the GPU when it works; the readback below then only feeds the virtual camera
	var spout_on_gpu := _running and _gpu_frame()
	if spout_on_gpu and not _camera_wanted():
		return
	if _pending >= MAX_PENDING:
		skipped += 1
		return
	var rd := RenderingServer.get_rendering_device()
	var texture := RenderingServer.texture_get_rd_texture(_viewport.get_texture().get_rid())
	if not texture.is_valid():
		return
	var size := Vector2i(_viewport.get_texture().get_size())
	_pending += 1
	var err := rd.texture_get_data_async(texture, 0, _on_frame.bind(size))
	if err != OK:
		_pending -= 1
		_running = false
		_set_status(tr("Reading the stage back failed (%s).") % error_string(err), false)

func _on_frame(data: PackedByteArray, size: Vector2i) -> void:
	_pending -= 1
	if _camera_wanted():
		_cam.send(data, size.x, size.y, camera_background)
	if not _running or gpu_mode == "on":
		return
	var err: String = _out.send(data, size.x, size.y)
	if err:
		_running = false
		_set_status(err, false)
		return
	sent += 1

func _process(_delta: float) -> void:
	if _camera_on:
		var cam_name := "Yorishiro" if camera_index() == 0 else "Yorishiro 2"
		var cs := "in use" if _cam.wanted() else "idle"
		if cs != _camera_state:
			_camera_state = cs
			if cs == "in use":
				_set_camera_status(tr("A program is showing the \"%s\" camera.") % cam_name, true)
			else:
				_set_camera_status(tr("Pick \"%s\" as the camera in OBS, Discord, Zoom or the browser.") % cam_name, true)
	if not _running:
		return
	var state: String = _out.state()
	var shown := state.get_slice(",", 0)
	if shown == _state:
		return
	_state = shown
	if shown.begins_with("sending"):
		_set_status(tr("Sending to OBS as \"%s\" (%s)") % [sender_name(), shown.trim_prefix("sending ")], true)
	else:
		_set_status(tr("Starting..."), true)

func _set_status(text: String, ok: bool) -> void:
	status = text
	status_ok = ok
	status_changed.emit(text, ok)

func _set_camera_status(text: String, ok: bool) -> void:
	camera_status = text
	camera_status_ok = ok
	camera_status_changed.emit(text, ok)

func load_settings(data: Dictionary) -> void:
	enabled = bool(data.get("window", {}).get("spout_out", false))
	camera_enabled = bool(data.get("window", {}).get("virtual_camera", false))

func save_settings(data: Dictionary) -> void:
	var w = data.get("window", {})
	w["spout_out"] = enabled
	w["virtual_camera"] = camera_enabled
	data["window"] = w
