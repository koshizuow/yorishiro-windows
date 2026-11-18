#!/bin/bash
# ONNX Runtime's official Windows CPU build (onnxruntime.dll) for the tracker, taken from Microsoft's PyPI wheel
# (the GitHub release page was gone on 2026-11-18), checked against its sha256. Into $1 (default target/win).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${1:-$ROOT/target/win}
VERSION=1.31.1
URL=https://files.pythonhosted.org/packages/45/b2/793b4051d8dc6acb379ead9b72050f0ffa283ca49a6904add2e218b83e2e/onnxruntime-$VERSION-cp312-cp312-win_amd64.whl
SHA=ae8a9a351efda685cc59a66226cdefaa37a126c1d66872ca23a2de9425326130
DL=$ROOT/target/download
mkdir -p "$DL" "$OUT"
if [ ! -f "$DL/ort-$VERSION.whl" ]; then
	curl -sSLf -o "$DL/ort-$VERSION.whl.part" "$URL"
	mv "$DL/ort-$VERSION.whl.part" "$DL/ort-$VERSION.whl"
fi
echo "$SHA  $DL/ort-$VERSION.whl" | sha256sum -c --quiet
unzip -q -o -j "$DL/ort-$VERSION.whl" onnxruntime/capi/onnxruntime.dll onnxruntime/LICENSE -d "$OUT"
mv "$OUT/LICENSE" "$OUT/LICENSE.onnxruntime.txt"
echo "onnxruntime.dll $VERSION in $OUT"
