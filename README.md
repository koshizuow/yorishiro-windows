# Yorishiro for Windows

The Windows build of [Yorishiro](https://github.com/koshizuow/yorishiro), source only: no Windows builds are
released here and it is not supported; we build it for our own machines. The core stays Linux-first and is used here unchanged, as the `yorishiro` submodule pinned
to a tag (now `v0.1.9.1.1`). This repository adds only the Windows parts:

- `crates/spout-gd`: Spout2 output (Direct3D 11, the GPU path under Direct3D 12) and the app side of the virtual
  camera, and the NVIDIA high performance mode (`src/nvprofile.rs`: a driver profile through NVAPI that keeps the
  GPU's clock up while the app runs; the core shows its switch when the class is there).
- `crates/vcam-win`: the virtual camera, a DirectShow source DLL ("Yorishiro", "Yorishiro 2"), registered per user.
- `crates/launcher-win`: `Yorishiro.exe`, one settings folder per copy of the app.
- `crates/camera-win`: webcam capture (Media Foundation, and DirectShow for virtual cameras) for the core's tracker,
  with test tools in `examples/`: `track_camera` (the core on a camera or a recording), `vcam_play` (plays a
  recording into the virtual camera at its timestamps).
- `platform/`: the platform layer the core loads (`lib/platform.gd` there): the Spout2 output and the virtual
  camera's switches in the camera panel, its automation options, and translations.
- `gdextension/`: `.gdextension` files with the Windows library entries the core's lack.

- `crates/tracking-gd-win`: the core's tracking node (YorishiroCore) with the Windows capture; ncnn for the GPU
  and the eye model, tract (built in) for the rest on the CPU.

## Build

On Linux, with the mingw toolchain and Rust's `x86_64-pc-windows-gnu` target:

```sh
git submodule update --init
tools/build.sh                       # target/win: the DLLs and Yorishiro.exe
tools/package.sh target/win          # target/release: the exported app as a folder and a zip
tools/package.sh target/win --app-only   # target/app only, to run with the Godot editor for tests
```

The core is never changed: `package.sh` copies its `app/` to `target/app` and adds `platform/`, the libraries,
`override.cfg` (Direct3D 12 by default) and the Windows export preset. To move to a newer core, check out its tag in
the submodule, rebuild and test.

## Releases

None: this repository builds the app for our own machines and is not released or supported. Internal builds are
tagged `v<core version>-w<n>` (`v0.1.9-w1`, the next Windows-only change `v0.1.9-w2`); a tag is never moved.

## License

Apache License 2.0 ([LICENSE](LICENSE)) for this repository's own code. The core (the `yorishiro` submodule) and the
packaged app carry their own licences: see the core's `NOTICE`; a package has them in `licenses/`.
