#!/usr/bin/env bash
set -euo pipefail

# Builds xodus-service and xodus-cli (GPL-3.0, Xbox Live / Game Pass authentication,
# entitlement, download and launch helper) from pinned upstream commit + FavorOS patches
# in os-builder/xodus/patches/ into build/xodus/.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
PATCH_DIR="${ROOT_DIR}/os-builder/xodus/patches"
SRC_CACHE="${XODUS_SRC:-${BUILD_DIR}/xodus-src}"
WORK="${BUILD_DIR}/xodus-work"
OUT="${BUILD_DIR}/xodus"

XODUS_REPO="https://github.com/xodus-gaming/xodus.git"
XODUS_COMMIT="14783203aa8aab0b6382e656c083aef12a33abd9"

export PATH="${HOME}/.cargo/bin:${PATH}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}"

if ! command -v cargo >/dev/null 2>&1; then
    echo "ERROR: cargo not found in PATH" >&2
    exit 1
fi

mkdir -p "${BUILD_DIR}" "${OUT}"

if [[ ! -d "${SRC_CACHE}/.git" ]]; then
    echo "[build-xodus] Cloning ${XODUS_REPO} into ${SRC_CACHE}..."
    rm -rf "${SRC_CACHE}"
    git clone "${XODUS_REPO}" "${SRC_CACHE}"
fi

if ! git -C "${SRC_CACHE}" cat-file -e "${XODUS_COMMIT}^{commit}" 2>/dev/null; then
    echo "[build-xodus] Fetching commit ${XODUS_COMMIT}..."
    git -C "${SRC_CACHE}" fetch --all --tags
fi

echo "[build-xodus] Preparing clean work tree at ${XODUS_COMMIT}..."
rm -rf "${WORK}"
mkdir -p "${WORK}"
git -C "${SRC_CACHE}" archive "${XODUS_COMMIT}" | tar -x -C "${WORK}"

if [[ -d "${PATCH_DIR}" ]]; then
    shopt -s nullglob
    for p in "${PATCH_DIR}"/*.patch; do
        echo "[build-xodus] Applying $(basename "$p")..."
        patch -d "${WORK}" -p1 --forward < "$p"
    done
    shopt -u nullglob
fi

# Reuse target/ across rebuilds inside BUILD_DIR to keep incremental builds fast.
export CARGO_TARGET_DIR="${BUILD_DIR}/xodus-target"

echo "[build-xodus] Building xodus-service and xodus-cli (CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS})..."
(
    cd "${WORK}"
    cargo build --release ${CARGO_BUILD_TARGET:+--target "${CARGO_BUILD_TARGET}"} \
        -p xodus-service -p xodus-cli \
        --no-default-features \
        --features xodus/key-chain-file
)

REL="${CARGO_TARGET_DIR}/${CARGO_BUILD_TARGET:+${CARGO_BUILD_TARGET}/}release"
install -m 0755 "${REL}/xodus-service" "${OUT}/xodus-service"
install -m 0755 "${REL}/xodus-cli" "${OUT}/xodus-cli"
if [[ -f "${WORK}/LICENSE" ]]; then
    install -m 0644 "${WORK}/LICENSE" "${OUT}/LICENSE"
fi

echo "[build-xodus] Ready in ${OUT}:"
ls -lh "${OUT}/xodus-service" "${OUT}/xodus-cli"
