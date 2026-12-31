#!/usr/bin/env bash
# Models of face unlock (crates/favor-face) into build/face-models: pinned addresses, sizes and
# checksums. What each one is, its licence and what was measured: tasks/88-face.md. Without them
# the image is built without face unlock, and nothing of it is shown.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${BUILD_DIR:-${ROOT_DIR}/build}/face-models"
mkdir -p "${OUT}"

ZOO="https://media.githubusercontent.com/media/opencv/opencv_zoo/48b10fa505aeb51fbd127fc60a5c660040e823b7"
ZOO_RAW="https://raw.githubusercontent.com/opencv/opencv_zoo/48b10fa505aeb51fbd127fc60a5c660040e823b7"
FAS="https://github.com/yakhyo/face-anti-spoofing/releases/download/weights"

get() { # name sha256 url
    local f="${OUT}/$1"
    if [[ -f "$f" ]] && echo "$2  $f" | sha256sum -c --quiet - 2>/dev/null; then return; fi
    echo "  -> $3"
    curl -fL --proto =https --tlsv1.2 --retry 3 -o "$f.part" "$3"
    echo "$2  $f.part" | sha256sum -c --quiet - || { rm -f "$f.part"; echo "ERROR: $1: checksum mismatch" >&2; exit 1; }
    mv "$f.part" "$f"
}

# Finds faces. YuNet 2023mar, MIT.
get yunet.onnx 8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4 \
    "${ZOO}/models/face_detection_yunet/face_detection_yunet_2023mar.onnx"
# Whose face it is. AuraFace v1, Apache-2.0.
get auraface.onnx a7933ea5330113b01c9b60351d8f4c33003f145d8470ac5f0e52ee2effe25c60 \
    "https://huggingface.co/fal/AuraFace-v1/resolve/af6d057c9b0ec4071d4c49c80e3539258798b609/glintr100.onnx"
# A live face or a picture. MiniFASNet V2 and V1SE, Apache-2.0.
get minifasnet-v2.onnx b32929adc2d9c34b9486f8c4c7bc97c1b69bc0ea9befefc380e4faae4e463907 "${FAS}/MiniFASNetV2.onnx"
get minifasnet-v1se.onnx ebab7f90c7833fbccd46d3a555410e78d969db5438e169b6524be444862b3676 "${FAS}/MiniFASNetV1SE.onnx"
# Points of the face: are the eyes open. MediaPipe Face Mesh V2 as ONNX, Apache-2.0.
get face-mesh.onnx d16e5a55e6a480284d468ee32469692464049518c311662ab3956681de31e3e9 \
    "https://huggingface.co/fernandotonon/QtMeshEditor-facemesh-onnx/resolve/32714088ed9830a98df6ee653ad406a3b83ef014/face_landmarks.onnx"
get LICENSE.MIT c83b8120c50ccbd4c4f96edf53141bdd566ebb8f8e9227e415326aa1b1aba958 "${ZOO_RAW}/models/face_detection_yunet/LICENSE"
get LICENSE.Apache-2.0 c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4 "${ZOO_RAW}/LICENSE"
echo "Face models: $(du -sh "${OUT}" | cut -f1) in ${OUT}"
