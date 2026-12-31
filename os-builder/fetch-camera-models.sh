#!/usr/bin/env bash
# The model FavorOS Camera tells people from their background with (portrait mode): MODNet by
# Zhanghan Ke et al., Apache-2.0, in ONNX form, into build/camera-models. It runs on the device
# itself. Things someone points at are found by NanoDet-Plus by RangiLyu (Apache-2.0). The small face model (YuNet, MIT) lies in crates/favor-camera/models.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${BUILD_DIR:-${ROOT_DIR}/build}/camera-models"
SUM=07c308cf0fc7e6e8b2065a12ed7fc07e1de8febb7dc7839d7b7f15dd66584df9
mkdir -p "$DEST"
good() { [[ -f "$1" ]] && echo "${SUM}  $1" | sha256sum -c --status; }
get() { curl -fL --proto =https --tlsv1.2 --retry 3 -o "$2.part" "$1"; }
if ! good "$DEST/modnet.onnx"; then
    get https://huggingface.co/Xenova/modnet/resolve/main/onnx/model.onnx "$DEST/modnet.onnx"
    good "$DEST/modnet.onnx.part" || { echo "ERROR: the model of the camera is not the expected file" >&2; exit 1; }
    mv "$DEST/modnet.onnx.part" "$DEST/modnet.onnx"
fi
if [[ ! -s "$DEST/LICENSE" ]]; then
    get https://raw.githubusercontent.com/ZHKKKe/MODNet/master/LICENSE "$DEST/LICENSE"
    mv "$DEST/LICENSE.part" "$DEST/LICENSE"
fi
T=be3a96588c5a551ebd2133a915acff67034d6c2a03f8fb5f8042ad0c414eff34
if ! echo "$T  $DEST/things.onnx" | sha256sum -c --status 2>/dev/null; then
    get https://github.com/RangiLyu/nanodet/releases/download/v1.0.0-alpha-1/nanodet-plus-m-1.5x_416.onnx "$DEST/things.onnx"
    echo "$T  $DEST/things.onnx.part" | sha256sum -c --status || { echo "ERROR: the model of things is not the expected file" >&2; exit 1; }
    mv "$DEST/things.onnx.part" "$DEST/things.onnx"
fi
if [[ ! -s "$DEST/LICENSE-nanodet" ]]; then
    get https://raw.githubusercontent.com/RangiLyu/nanodet/main/LICENSE "$DEST/LICENSE-nanodet"
    mv "$DEST/LICENSE-nanodet.part" "$DEST/LICENSE-nanodet"
fi
echo "camera models ready in $DEST"
