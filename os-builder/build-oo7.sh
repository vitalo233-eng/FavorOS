#!/usr/bin/env bash
set -euo pipefail

# Builds oo7-daemon (MIT, the freedesktop Secret Service: the store where browsers and Electron
# apps keep logins and tokens) from crates.io at a pinned version into build/oo7/.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
OUT="${BUILD_DIR}/oo7"
OO7_VERSION="0.7.3"

export PATH="${HOME}/.cargo/bin:${PATH}"
command -v cargo >/dev/null 2>&1 || { echo "ERROR: cargo not found in PATH" >&2; exit 1; }

# OO7_ARCH=aarch64: cross-compiled for the arm64 image (os-builder/arm64/build.sh parts).
TARGET_ARGS=()
if [[ "${OO7_ARCH:-}" == aarch64 ]]; then
    SYS="$(readlink -f "${ARM64_ROOT:-${BUILD_DIR}/arm64-root}")"
    . "${ROOT_DIR}/os-builder/arm64/cross-env.sh"
    TARGET_ARGS=(--target "$T")
fi

mkdir -p "${OUT}"
cargo install oo7-daemon --version "${OO7_VERSION}" --locked ${TARGET_ARGS[@]+"${TARGET_ARGS[@]}"} \
    --root "${BUILD_DIR}/oo7-root" --target-dir "${BUILD_DIR}/oo7-target"
install -m 0755 "${BUILD_DIR}/oo7-root/bin/oo7-daemon" "${OUT}/oo7-daemon"
echo "[build-oo7] ${OUT}/oo7-daemon (${OO7_VERSION})"
