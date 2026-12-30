#!/usr/bin/env bash
# The quick engine of face unlock: ncnn (BSD-3-Clause) with the network of AuraFace, for the processor.
#   build-facenet.sh [x86_64|aarch64]   -> build/facenet-<arch>/   (after fetch-face-models.sh)
# It carries code for every kind of processor and picks at start. Without it favor-face counts with
# its own engine, which gives the same answers three times slower (tasks/88-face.md).
# Another compiler for aarch64: CROSS=<prefix>, as in build-whisper.sh; NCNN_SRC=<ready sources>.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="${1:-$(uname -m)}"
VERSION=20261020
COMMIT=7e36d25cb153092ba87a60530455c7376fedf452
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
SRC="${NCNN_SRC:-${BUILD_DIR}/ncnn-src}"
WORK="${BUILD_DIR}/facenet-work-${ARCH}"
DEST="${BUILD_DIR}/facenet-${ARCH}"
MODEL="${BUILD_DIR}/face-models/auraface.onnx"

[[ -f "$MODEL" ]] || { echo "ERROR: no ${MODEL} (os-builder/fetch-face-models.sh)" >&2; exit 1; }
[[ -d "$SRC" ]] || git clone -q --depth 1 -b "$VERSION" https://github.com/Tencent/ncnn "$SRC"
[[ "$(git -C "$SRC" rev-parse HEAD)" == "$COMMIT" ]] || { echo "ERROR: ncnn is not at $COMMIT" >&2; exit 1; }

args=(-DCMAKE_BUILD_TYPE=Release -DNCNN="$SRC")
command -v ninja >/dev/null && args+=(-G Ninja)
if [[ "$ARCH" != "$(uname -m)" ]]; then
    CROSS="${CROSS:-${ARCH}-linux-gnu-}"
    args+=(-DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR="$ARCH"
           -DCMAKE_C_COMPILER="${CROSS}gcc" -DCMAKE_CXX_COMPILER="${CROSS}g++")
    SYSROOT="${SYSROOT-${BUILD_DIR}/arm64-root}"
    [[ -d "$SYSROOT" ]] && args+=(-DCMAKE_SYSROOT="$SYSROOT" -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER)
fi
mkdir -p "$WORK" "$DEST"
cmake -S "${ROOT_DIR}/os-builder/facenet" -B "$WORK" "${args[@]}" >"${WORK}.log" 2>&1 || { tail -30 "${WORK}.log"; exit 1; }
cmake --build "$WORK" --target facenet -j"$(nproc)" >>"${WORK}.log" 2>&1 || { grep -m20 -i "error" "${WORK}.log" || tail -30 "${WORK}.log"; exit 1; }
cp "${WORK}/libfacenet.so" "${DEST}/libfavor-facenet.so"
python3 -I "${ROOT_DIR}/os-builder/facenet/convert.py" "$MODEL" "${DEST}/auraface"
cp "$SRC/LICENSE.txt" "$DEST/LICENSE"
echo "facenet for $ARCH is ready: $(du -sh "$DEST" | cut -f1)"
