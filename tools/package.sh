#!/bin/bash
# Builds the Windows app from the core (the yorishiro submodule, at its pinned tag) and this repo's Windows parts,
# without changing the core: its app/ is copied to target/app, then platform/ (lib/platform.gd loads it), the Windows
# libraries and their .gdextension files, Direct3D 12 in project.godot and the Windows export preset go in.
#   tools/package.sh WINDIR [version]    a release folder and zip in target/release (exported .exe + .pck)
#   tools/package.sh WINDIR --app-only   only target/app, to run the project with the Godot editor (tests)
# WINDIR holds the x86_64-pc-windows-gnu builds (tools/build.sh): katashiro_gd.dll yorishiro_spout_gd.dll
# yorishiro_cam.dll gd_keylogger.dll Yorishiro.exe
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
CORE=$ROOT/yorishiro
WIN=$(realpath "${1:?WINDIR with the Windows builds}")
MODE=${2:-}
VERSION=$(git -C "$CORE" describe --tags --always)-windows-$(git -C "$ROOT" describe --tags --always --dirty)
[ "$MODE" = "--app-only" ] || VERSION=${MODE:-$VERSION}
GODOT=${GODOT:-$( (ls -t "$CORE"/../tools/godot/Godot_v*_linux.x86_64 "$ROOT"/../tools/godot/Godot_v*_linux.x86_64 2>/dev/null || true) | head -1)}
STRIP=${STRIP:-x86_64-w64-mingw32-strip}
APP=$ROOT/target/app
for f in katashiro_gd.dll yorishiro_spout_gd.dll yorishiro_cam.dll gd_keylogger.dll Yorishiro.exe \
	yorishiro_tracking_gd_win.dll libncnn.dll libstdc++-6.dll libgcc_s_seh-1.dll libwinpthread-1.dll; do
	[ -f "$WIN/$f" ] || { echo "missing $WIN/$f"; exit 1; }
done

# the core's app, then the Windows layer
mkdir -p "$APP"
rsync -a --delete --exclude .godot --exclude userdata --exclude bin --exclude 'addons/*/lib' "$CORE/app/" "$APP/"
rsync -a --delete "$ROOT/platform/" "$APP/platform/"
A=$APP/addons
# the core's Linux-only addons (PipeWire, v4l2 camera); the app checks for their classes
rm -rf "$A/yorishiro_pipewire" "$A/virtualcamera"
# the libraries are copied fresh: nothing left from an earlier build (onnxruntime.dll before tract)
rm -rf "$A"/*/lib
mkdir -p "$A/katashiro/lib" "$A/yorishiro_spout/lib" "$A/keylogger/lib" "$A/yorishiro_tracking/lib"
cp "$ROOT/gdextension/katashiro.gdextension" "$A/katashiro/"
cp "$ROOT/crates/spout-gd/addons/yorishiro_spout/yorishiro_spout.gdextension" "$A/yorishiro_spout/"
cp "$CORE/crates/keylogger-gd/addons/keylogger/keylogger.gdextension" "$A/keylogger/"
cp "$WIN/katashiro_gd.dll" "$A/katashiro/lib/katashiro_gd.x86_64.dll"
cp "$WIN/yorishiro_spout_gd.dll" "$A/yorishiro_spout/lib/yorishiro_spout_gd.x86_64.dll"
cp "$WIN/yorishiro_cam.dll" "$A/yorishiro_spout/lib/yorishiro-cam.dll"
cp "$WIN/gd_keylogger.dll" "$A/keylogger/lib/libgd_keylogger.release.x86_64.dll"
cp "$WIN/gd_keylogger.dll" "$A/keylogger/lib/libgd_keylogger.debug.x86_64.dll"
# the tracking node (the core's YorishiroCore with Windows capture, its CPU path built in), ncnn and the mingw C++ runtime
cp "$ROOT/gdextension/yorishiro_tracking.gdextension" "$A/yorishiro_tracking/"
cp "$WIN/yorishiro_tracking_gd_win.dll" "$A/yorishiro_tracking/lib/yorishiro_tracking_gd.x86_64.dll"
for f in libncnn.dll libstdc++-6.dll libgcc_s_seh-1.dll libwinpthread-1.dll; do cp "$WIN/$f" "$A/yorishiro_tracking/lib/"; done
"$STRIP" "$A"/*/lib/*.dll 2>/dev/null || true
# The import and the export run the Linux editor, which cannot load the DLLs above. Without the extensions' classes
# every script that names one (GlobalInput, Katashiro*, YorishiroCore) fails to parse, and turning the scenes into
# binary then drops each connection from a signal such a script declares: the hotkey nodes' activate/deactivate
# were gone, so no hotkey did anything (v0.1.9-w1). Linux builds of the same sources (tracking without ncnn: only
# its classes are needed) go beside the DLLs; the Windows export takes only the windows entries.
LIN=$ROOT/target/linux-export
STAMP=$(git -C "$CORE" rev-parse HEAD)
if [ "$(cat "$LIN/stamp" 2>/dev/null)" != "$STAMP" ]; then
	cargo build --release --manifest-path "$CORE/Cargo.toml" -p katashiro-gd -p yorishiro-tracking-gd --target-dir "$LIN/core"
	cargo build --release --manifest-path "$CORE/crates/keylogger-gd/Cargo.toml" --target-dir "$LIN/keylogger"
	echo "$STAMP" > "$LIN/stamp"
fi
cp "$LIN/core/release/libkatashiro_gd.so" "$A/katashiro/lib/libkatashiro_gd.release.x86_64.so"
cp "$LIN/keylogger/release/libgd_keylogger.so" "$A/keylogger/lib/libgd_keylogger.release.x86_64.so"
cp "$LIN/keylogger/release/libgd_keylogger.so" "$A/keylogger/lib/libgd_keylogger.debug.x86_64.so"
cp "$LIN/core/release/libyorishiro_tracking_gd.so" "$A/yorishiro_tracking/lib/libyorishiro_tracking_gd.x86_64.so"
# the tracking models beside the app folder (the tracker looks in <app dir>/models): the set the core submodule names
# in models/RELEASE (a release of github.com/koshizuow/models and its tar.gz's SHA-256), downloaded once into
# MODELS_CACHE (put the tar.gz there to build offline), plus the files the core keeps in git; every file checked
# against the submodule's models/SHA256SUMS. Cores before models/RELEASE (v0.1.9.1.1 and older) used
# yorishiro-tracking-v1 (then the core's own release models-v1, the same tar.gz).
if [ -f "$CORE/models/RELEASE" ]; then
	read -r SET SUM < <(grep -v '^#' "$CORE/models/RELEASE")
else
	SET=yorishiro-tracking-v1 SUM=767360f4d0b727f872a2c6c776cb3ebe258860524a628a662ca46674e97c9c74
fi
MODELS_CACHE=${MODELS_CACHE:-$HOME/.cache/yorishiro-models}
TGZ=$MODELS_CACHE/$SET.tar.gz
if [ ! -f "$TGZ" ]; then
	mkdir -p "$MODELS_CACHE"
	curl -sSfL "https://github.com/koshizuow/models/releases/download/$SET/$SET.tar.gz" -o "$TGZ.part"
	mv "$TGZ.part" "$TGZ"
fi
echo "$SUM  $TGZ" | sha256sum -c --quiet || { echo "$TGZ is not $SET"; exit 1; }
rm -rf "$ROOT/target/models" && mkdir -p "$ROOT/target/models"
tar xzf "$TGZ" -C "$ROOT/target/models"
for f in README.md SHA256SUMS $(awk '{print $2}' "$CORE/models/SHA256SUMS"); do
	[ -f "$ROOT/target/models/$f" ] || (cd "$CORE/models" && cp --parents "$f" "$ROOT/target/models/")
done
(cd "$ROOT/target/models" && sha256sum -c --quiet SHA256SUMS) || { echo "the models do not match the core's SHA256SUMS"; exit 1; }
# Direct3D 12 (Spout's GPU path needs it), in project.godot itself: the export leaves override.cfg out of the .pck, so
# v0.1.9.1-w1 and earlier ran on Vulkan
rm -f "$APP/override.cfg"
sed -i 's/^\[rendering\]$/[rendering]\n\nrendering_device\/driver.windows="d3d12"/' "$APP/project.godot"
cp "$ROOT/tools/export_presets.cfg" "$APP/export_presets.cfg"
sed -i "s/^config\/version=.*/config\/version=\"${VERSION#v}\"/" "$APP/project.godot"
# the first import makes .godot and the platform translations (i18n/windows.csv)
"$GODOT" --headless --path "$APP" --import > "$ROOT/target/import.log" 2>&1 || true
[ -f "$APP/platform/i18n/windows.zh_TW.translation" ] || { echo "the platform translations were not made"; tail -20 "$ROOT/target/import.log"; exit 1; }
if [ "$MODE" = "--app-only" ]; then
	echo "app in $APP ($VERSION)"
	exit 0
fi

OUT=$ROOT/target/release
NAME=yorishiro-$VERSION-x86_64
DIR=$OUT/$NAME
rm -rf "${DIR:?}"
mkdir -p "$DIR"
# scenes converted by an earlier export are reused while their source is unchanged, even when they were converted
# without the extensions' classes; convert everything again
rm -rf "$APP/.godot/exported"
"$GODOT" --headless --path "$APP" --export-release windows "$DIR/yorishiro-app.exe" > "$OUT/export-windows.log" 2>&1 \
	|| { tail -20 "$OUT/export-windows.log"; exit 1; }
[ -f "$DIR/yorishiro-app.pck" ] || { echo "no .pck exported"; tail -20 "$OUT/export-windows.log"; exit 1; }
cp "$WIN/Yorishiro.exe" "$DIR/Yorishiro.exe"
rsync -a "$ROOT/target/models/" "$DIR/models/"
"$STRIP" "$DIR"/*.dll "$DIR/Yorishiro.exe" 2>/dev/null || true
mkdir -p "$DIR/licenses"
cp "$CORE/NOTICE" "$DIR/"
cp "$ROOT/README.md" "$DIR/README.txt"
cp "$CORE/app/LICENSE.txt" "$DIR/licenses/LICENSE.app.txt"
cp "$CORE"/app/license/* "$DIR/licenses/" 2>/dev/null || true
cp "$CORE/crates/keylogger-gd/LICENSE.md" "$DIR/licenses/LICENSE.keylogger.md"
cp "$ROOT/crates/spout-gd/LICENSE" "$DIR/licenses/LICENSE.windows-outputs.txt"
cp "$WIN/LICENSE.ncnn.txt" "$DIR/licenses/"
rm -f "$OUT/$NAME.zip"
(cd "$OUT" && zip -qr "$NAME.zip" "$NAME")
ls -la "$DIR" "$OUT/$NAME.zip"
