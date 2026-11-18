#!/bin/bash
# Cross-builds the Windows libraries and the launcher with x86_64-pc-windows-gnu (mingw; no VC++ runtime needed)
# into target/win: this repo's crates, and Katashiro and the keylogger from the core (yorishiro submodule, by path,
# nothing written into it). The tracking node needs ncnn built for Windows with the same mingw (posix threads):
# NCNN_DIR, default ~/ncnn-win/install (ncnn 20261020, NCNN_VULKAN, NCNN_SIMPLEVK, shared, OpenMP off: ncnn's
# SIMPLEOMP does not build with mingw). Then tools/fetch_onnxruntime.sh and tools/package.sh target/win.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
T=x86_64-pc-windows-gnu
OUT=$ROOT/target/win
mkdir -p "$OUT"
cd "$ROOT"
cargo build --release --target $T -p yorishiro-spout-gd -p yorishiro-cam -p yorishiro-launcher
export NCNN_DIR=${NCNN_DIR:-$HOME/ncnn-win/install}
export CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++-posix CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc-posix
cargo build --release --target $T -p yorishiro-tracking-gd-win --features ncnn
cargo build --release --target $T --manifest-path yorishiro/Cargo.toml -p katashiro-gd --target-dir target/core
cargo build --release --target $T --manifest-path yorishiro/crates/keylogger-gd/Cargo.toml --target-dir target/keylogger
R=target/$T/release
cp $R/yorishiro_spout_gd.dll $R/yorishiro_cam.dll $R/Yorishiro.exe $R/yorishiro_tracking_gd_win.dll "$OUT/"
cp "$NCNN_DIR/bin/libncnn.dll" "$NCNN_DIR/LICENSE.txt" "$OUT/"
mv "$OUT/LICENSE.txt" "$OUT/LICENSE.ncnn.txt"
# the C++ runtime of ncnn and the node's ncnn shim (mingw, posix threads)
for f in /usr/lib/gcc/x86_64-w64-mingw32/*-posix/libstdc++-6.dll /usr/lib/gcc/x86_64-w64-mingw32/*-posix/libgcc_s_seh-1.dll \
	/usr/x86_64-w64-mingw32/lib/libwinpthread-1.dll; do cp "$f" "$OUT/"; done
cp target/core/$T/release/katashiro_gd.dll "$OUT/"
cp target/keylogger/$T/release/gd_keylogger.dll "$OUT/"
ls -la "$OUT"
