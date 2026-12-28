#!/usr/bin/env bash
# The model of the strongest noise suppression (crates/favor-denoise) into build/denoise-model:
# DeepFilterNet 3, MIT or Apache-2.0, pinned address and checksum. Without it the image is built
# without that choice, and the ordinary suppression stays.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${BUILD_DIR:-${ROOT_DIR}/build}/denoise-model"
mkdir -p "${OUT}"
F="${OUT}/DeepFilterNet3_onnx.tar.gz"
SUM=c94d91f70911001c946e0fabb4aa9adc37045f45a03b56008cb0c8244cb63616
URL="https://raw.githubusercontent.com/Rikorose/DeepFilterNet/7b14b895fe7fc42cab72b4a4c1e49c982bd6404b/models/DeepFilterNet3_onnx.tar.gz"
if ! { [[ -f "$F" ]] && echo "${SUM}  $F" | sha256sum -c --quiet - 2>/dev/null; }; then
    curl -fL --proto =https --tlsv1.2 --retry 3 -o "$F.part" "${URL}"
    echo "${SUM}  $F.part" | sha256sum -c --quiet - || { rm -f "$F.part"; echo "ERROR: the model does not match its checksum" >&2; exit 1; }
    mv "$F.part" "$F"
fi
echo "Noise suppression model: $(du -h "$F" | cut -f1) in ${OUT}"
