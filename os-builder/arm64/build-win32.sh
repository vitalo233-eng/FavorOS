#!/usr/bin/env bash
# Windows programs on arm64, built on the x86_64 PC: Wine with our patches, the FEX translator (also
# the one for Linux programs), DXVK/VKD3D, the driver bridges and Xodus. A part is built when its result is missing; name it to
# build it again:  os-builder/arm64/build-win32.sh [wine|fex|fex-linux|mesa-x86|runtime|dxvk|mono|bridges|xodus]…
#   LLVM_MINGW  llvm-mingw (ucrt, with arm64ec)      WINE_TOOLS  build dir of an x86_64 Wine build
#   DXVK_FAVOR  ready result of os-builder/build-dxvk.sh, to take instead of building (optional)
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
SYS="$(readlink -f "${ARM64_ROOT:-${BUILD_DIR}/arm64-root}")"
: "${LLVM_MINGW:?path to llvm-mingw}"
want() { [[ " ${PARTS} " == *" $1 "* ]] || { [[ -z "${PARTS}" ]] && [[ ! -e "$2" ]]; }; }
PARTS="$*"

want wine "${BUILD_DIR}/wine-favor/opt/wine-stable/FAVOROS-BUILD" && WINE_HOST=aarch64 "${ROOT_DIR}/os-builder/build-wine.sh"
want fex "${BUILD_DIR}/fex/VERSION" && "${ROOT_DIR}/os-builder/arm64/build-fex.sh"
want fex-linux "${BUILD_DIR}/fex-linux/FEX" && FAVOR_BUILD_DIR="${BUILD_DIR}" ARM64_ROOT="${SYS}" "${ROOT_DIR}/os-builder/arm64/build-fex-linux.sh"
want mesa-x86 "${BUILD_DIR}/fex-linux/mesa/32" && FAVOR_BUILD_DIR="${BUILD_DIR}" "${ROOT_DIR}/os-builder/arm64/build-mesa-x86.sh"
if want runtime "${BUILD_DIR}/win32-runtime/opt/favoros/runtime/dxvk/x64/dxgi.dll"; then
    # The runtime script starts from an empty directory: keep wine-mono and wine-gecko (fetch-extras).
    keep="${BUILD_DIR}/win32-share-wine"
    [[ -d "${BUILD_DIR}/win32-runtime/usr/share/wine" ]] && { rm -rf "${keep}"; mv "${BUILD_DIR}/win32-runtime/usr/share/wine" "${keep}"; }
    FAVOR_ARCH=aarch64 "${ROOT_DIR}/os-builder/fetch-win32-runtime.sh"
    [[ -d "${keep}" ]] && { mkdir -p "${BUILD_DIR}/win32-runtime/usr/share"; mv "${keep}" "${BUILD_DIR}/win32-runtime/usr/share/wine"; }
fi
# DXVK with our patches: the released one has no swap chain for a CoreWindow, and games of the
# Xbox app and the Store crash at their first picture.
if want dxvk "${BUILD_DIR}/dxvk-favor/FAVOROS-BUILD"; then
    if [[ -n "${DXVK_FAVOR:-}" ]]; then
        rm -rf "${BUILD_DIR}/dxvk-favor"; cp -a "${DXVK_FAVOR}" "${BUILD_DIR}/dxvk-favor"
    else
        PATH="${LLVM_MINGW}/bin:${PATH}" BUILD_DIR="${BUILD_DIR}" "${ROOT_DIR}/os-builder/build-dxvk.sh"
    fi
fi
# .NET: a program for any processor runs as arm64, one for x64 or x86 with the libraries of its
# own. The arm64 archive holds all three; the one of fetch-extras has no arm64 half, and with it
# such a program ends at once («Wine Mono is not installed»). The launcher links the folder into
# C:, so the installers are not needed.
MONO_VER="$(tr -d '\0' < "${BUILD_DIR}/wine-favor/opt/wine-stable/lib/wine/aarch64-windows/appwiz.cpl" | grep -aoE 'wine-mono-[0-9]+(\.[0-9]+)+' | head -1 | sed 's/^wine-mono-//')"
MONO_DIR="${BUILD_DIR}/win32-runtime/usr/share/wine/mono"
if want mono "${MONO_DIR}/wine-mono-${MONO_VER}/bin/libmono-2.0-arm64.dll"; then
    name="wine-mono-${MONO_VER}-arm64.tar.xz"
    mkdir -p "${MONO_DIR}" "${BUILD_DIR}/debs"
    if [[ ! -s "${BUILD_DIR}/debs/${name}" ]]; then
        curl -fL --proto =https --tlsv1.2 --retry 3 -o "${BUILD_DIR}/debs/${name}.part" "https://dl.winehq.org/wine/wine-mono/${MONO_VER}/${name}"
        mv "${BUILD_DIR}/debs/${name}.part" "${BUILD_DIR}/debs/${name}"
    fi
    rm -rf "${MONO_DIR:?}/wine-mono-${MONO_VER}"
    tar -xJf "${BUILD_DIR}/debs/${name}" -C "${MONO_DIR}" --no-same-owner
    for dll in x86 x86_64 arm64; do
        [[ -s "${MONO_DIR}/wine-mono-${MONO_VER}/bin/libmono-2.0-${dll}.dll" ]] || { echo "wine-mono ${MONO_VER}: no library for ${dll}" >&2; exit 1; }
    done
    rm -f "${MONO_DIR}"/*.msi
fi
if want bridges "${BUILD_DIR}/win-bridges/favor-combridge.exe"; then
    CC="${LLVM_MINGW}/bin/aarch64-w64-mingw32-clang" BUILD_DIR="${BUILD_DIR}" "${ROOT_DIR}/os-builder/build-win-bridges.sh"
fi
if want xodus "${BUILD_DIR}/xodus/xodus-service"; then
    . "${ROOT_DIR}/os-builder/arm64/cross-env.sh"
    CARGO_BUILD_TARGET=aarch64-unknown-linux-gnu BUILD_DIR="${BUILD_DIR}" "${ROOT_DIR}/os-builder/build-xodus.sh"
fi
echo "Windows part: $(cat "${BUILD_DIR}/wine-favor/opt/wine-stable/FAVOROS-BUILD"), $(cat "${BUILD_DIR}/fex/VERSION")"
