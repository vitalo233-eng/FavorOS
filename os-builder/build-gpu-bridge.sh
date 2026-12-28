#!/usr/bin/env bash
# The renderer for Android on cards whose driver exists only for the PC (NVIDIA): virglrenderer (MIT)
# with only its Vulkan part and our patches. Result: build/gpu-bridge/, packed to
# /usr/libexec/favoros/gpu-bridge; started by favor-droid (crates/favor-droid/src/renderer.rs).
# Needs git, meson, ninja, a C compiler and the headers of libdrm, libepoxy and Vulkan.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
OUT="${BUILD_DIR}/gpu-bridge"
W="${GPU_BRIDGE_WORK:-${BUILD_DIR}/gpu-bridge-work}"
URL="https://gitlab.freedesktop.org/virgl/virglrenderer.git"
TAG="1.3.0"
COMMIT="ca50e008863837e094747a69974dde3ae148aeaa"

rm -rf "$W"
mkdir -p "$W"
git clone -q --depth 1 --branch "$TAG" "$URL" "$W/src"
[[ "$(git -C "$W/src" rev-parse HEAD)" == "$COMMIT" ]] || { echo "ERROR: tag $TAG is not $COMMIT" >&2; exit 1; }
for p in "$ROOT_DIR"/os-builder/gpu-bridge/*.patch; do
    git -C "$W/src" apply "$p"
done

meson setup "$W/b" "$W/src" --buildtype=release -Dvenus=true -Dplatforms= -Dtests=false \
    -Drender-server-worker=process -Dprefix=/usr
ninja -C "$W/b"

rm -rf "$OUT"
install -d "$OUT"
install -s -m 0755 "$W/b/vtest/virgl_test_server" "$W/b/server/virgl_render_server" "$OUT/"
install -s -m 0644 "$W/b/src/libvirglrenderer.so.1" "$OUT/libvirglrenderer.so.1"
install -m 0644 "$W/src/COPYING" "$OUT/LICENSE"
rm -rf "$W"
ls -la "$OUT"
