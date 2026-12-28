#!/usr/bin/env bash
# whisper.cpp (MIT): turns speech into text for Live captions, on this computer only.
#   build-whisper.sh [x86_64|aarch64]   -> build/whisper-<arch>/
# The code for each kind of processor is a library of its own, chosen at start, so one build
# is fast on new processors and still runs on old ones. The speech models are downloaded by the
# person in the captions window.
# Another compiler for aarch64: CROSS=<prefix>, e.g. CROSS=/path/bin/aarch64-linux-gnu-; the
# system it is linked against is build/arm64-root (os-builder/make-root.sh arm64).
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="${1:-$(uname -m)}"
VERSION=v1.9.6
COMMIT=96ec4d9823e9d0211944172da35f9f29134af990
SRC="${WHISPER_SRC:-${ROOT_DIR}/build/whisper-src}"
WORK="${ROOT_DIR}/build/whisper-work-${ARCH}"
DEST="${ROOT_DIR}/build/whisper-${ARCH}"

[[ -d "$SRC" ]] || git clone -q --depth 1 -b "$VERSION" https://github.com/ggml-org/whisper.cpp "$SRC"
[[ "$(git -C "$SRC" rev-parse HEAD)" == "$COMMIT" ]] || { echo "whisper.cpp is not at $COMMIT"; exit 1; }

args=(-G Ninja -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=ON
      -DGGML_NATIVE=OFF -DGGML_BACKEND_DL=ON -DGGML_CPU_ALL_VARIANTS=ON -DGGML_OPENMP=OFF
      -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF -DWHISPER_BUILD_EXAMPLES=ON
      -DCMAKE_INSTALL_RPATH='$ORIGIN' -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON)
STRIP=strip
if [[ "$ARCH" != "$(uname -m)" ]]; then
    CROSS="${CROSS:-${ARCH}-linux-gnu-}"
    args+=(-DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR="$ARCH"
           -DCMAKE_C_COMPILER="${CROSS}gcc" -DCMAKE_CXX_COMPILER="${CROSS}g++")
    SYSROOT="${SYSROOT-${ROOT_DIR}/build/arm64-root}"
    [[ -d "$SYSROOT" ]] && args+=(-DCMAKE_SYSROOT="$SYSROOT" -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER)
    command -v "${CROSS}strip" >/dev/null && STRIP="${CROSS}strip" || STRIP=true
fi
cmake -S "$SRC" -B "$WORK" "${args[@]}" >"${WORK}.log" 2>&1 || { tail -30 "${WORK}.log"; exit 1; }
cmake --build "$WORK" >>"${WORK}.log" 2>&1 || { grep -m20 -i "error" "${WORK}.log" || tail -30 "${WORK}.log"; exit 1; }

mkdir -p "$DEST"
cp -L "$WORK/bin/whisper-cli" "$DEST/"
# Each library under the name the program asks for.
find "$WORK" \( -name 'libwhisper.so.[0-9]' -o -name 'libggml.so.[0-9]' -o -name 'libggml-base.so.[0-9]' -o -name 'libggml-cpu*.so' \) \
    -exec cp -L {} "$DEST/" \;
"$STRIP" "$DEST"/* 2>/dev/null || true
cp "$SRC/LICENSE" "$DEST/LICENSE"
echo "whisper-cli for $ARCH is ready: $(du -sh "$DEST" | cut -f1), $(ls "$DEST" | grep -c cpu) processor variants"
