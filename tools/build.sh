#!/bin/bash
# Cross-builds the Windows libraries and the launcher with x86_64-pc-windows-gnu (mingw; no VC++ runtime needed)
# into target/win: this repo's crates, and Katashiro and the keylogger from the core (yorishiro submodule, by path,
# nothing written into it but its own target/). Then tools/package.sh target/win.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
T=x86_64-pc-windows-gnu
OUT=$ROOT/target/win
mkdir -p "$OUT"
cd "$ROOT"
cargo build --release --target $T -p yorishiro-spout-gd -p yorishiro-cam -p yorishiro-launcher
cargo build --release --target $T --manifest-path yorishiro/Cargo.toml -p katashiro-gd --target-dir target/core
cargo build --release --target $T --manifest-path yorishiro/crates/keylogger-gd/Cargo.toml --target-dir target/keylogger
R=target/$T/release
cp $R/yorishiro_spout_gd.dll $R/yorishiro_cam.dll $R/Yorishiro.exe "$OUT/"
cp target/core/$T/release/katashiro_gd.dll "$OUT/"
cp target/keylogger/$T/release/gd_keylogger.dll "$OUT/"
ls -la "$OUT"
