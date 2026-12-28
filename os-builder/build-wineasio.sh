#!/usr/bin/env bash
set -euo pipefail

# Builds WineASIO (LGPL-2.1, low-latency ASIO -> PipeWire JACK bridge for FL Studio / Ableton /
# REAPER / Cubase) against FavorOS's built Wine (build/wine-favor) into build/wineasio.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
WINE_DIR="${BUILD_DIR}/wine-favor/opt/wine-stable"
OUT="${BUILD_DIR}/wineasio"
CACHE="${BUILD_DIR}/deb-cache"
WORK="${BUILD_DIR}/wineasio-work"

WINEASIO_VER="1.3.0"
WINEASIO_TAR="wineasio-${WINEASIO_VER}.tar.gz"
WINEASIO_URL="https://github.com/wineasio/wineasio/releases/download/v${WINEASIO_VER}/${WINEASIO_TAR}"
WINEASIO_SHA256="f8bf74c871233f65e5befecc7b4f2629f2566f84e951e363af0ad51eae516a4c"

if [[ ! -x "${WINE_DIR}/bin/winegcc" ]]; then
    echo "ERROR: ${WINE_DIR}/bin/winegcc not found (run os-builder/build-wine.sh first)" >&2
    exit 1
fi

mkdir -p "${CACHE}" "${OUT}/x64" "${OUT}/x86_64-unix"
if [[ ! -f "${CACHE}/${WINEASIO_TAR}" ]] || ! echo "${WINEASIO_SHA256}  ${CACHE}/${WINEASIO_TAR}" | sha256sum -c --quiet - 2>/dev/null; then
    curl -fL --proto =https --tlsv1.2 --retry 3 -o "${CACHE}/${WINEASIO_TAR}.part" "${WINEASIO_URL}"
    echo "${WINEASIO_SHA256}  ${CACHE}/${WINEASIO_TAR}.part" | sha256sum -c --quiet -
    mv "${CACHE}/${WINEASIO_TAR}.part" "${CACHE}/${WINEASIO_TAR}"
fi

rm -rf "${WORK}"
mkdir -p "${WORK}"
tar -xzf "${CACHE}/${WINEASIO_TAR}" -C "${WORK}"
cd "${WORK}/wineasio-${WINEASIO_VER}"

export PATH="${WINE_DIR}/bin:${PATH}"
make -f Makefile.mk ARCH=x86_64 M=64 \
    PREFIX="${WINE_DIR}" \
    WINEBUILD_INCLUDEDIR="${WINE_DIR}/include/wine/windows" \
    WINEBUILD_LIBDIR="${WINE_DIR}/lib/wine/x86_64-unix" \
    build64/wineasio64.dll build64/wineasio64.dll.so

cp -f build64/wineasio64.dll "${OUT}/x64/wineasio64.dll"
cp -f build64/wineasio64.dll.so "${OUT}/x86_64-unix/wineasio64.dll.so"
echo "WineASIO ${WINEASIO_VER} ready in ${OUT}"
