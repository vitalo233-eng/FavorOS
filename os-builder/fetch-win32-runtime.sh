#!/usr/bin/env bash
set -euo pipefail

# Downloads and extracts a self-contained Win32 engine — Wine 11.0 (WineHQ's own build: new
# WoW64 with 64- and 32-bit Windows code in one package, NTSync) + DXVK + VKD3D — completely
# unprivileged (no sudo / no host system pollution) into build/win32-runtime.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
DEB_DIR="${BUILD_DIR}/deb-cache"
STAGE_DIR="${BUILD_DIR}/win32-runtime"
# arm64 (os-builder/arm64/build-win32.sh): our Wine is required, the Linux libraries come from the
# build root; DXVK and VKD3D are the same x86 DLLs, translated by FEX like the programs using them.
RT_ARCH="${FAVOR_ARCH:-$(uname -m)}"

mkdir -p "${DEB_DIR}" "${STAGE_DIR}"

# Wine itself comes from WineHQ (Ubuntu ships 10.0); pinned version and checksum.
WINE_VER="11.0.0.0~stonking-1"
WINE_DEB="wine-stable_${WINE_VER}_amd64.deb"
WINE_URL="https://dl.winehq.org/wine-builds/ubuntu/pool/main/w/wine/${WINE_DEB}"
WINE_SHA256="a5d6dcd5695bf62adb3685e1193fb1e7ab3d743b8304134ee0e0aa21b7c0868d"

# Official native Windows PE DXVK (both 64-bit and 32-bit for new WoW64) and vkd3d-proton.
DXVK_VER="3.2.1"
DXVK_TAR="dxvk-${DXVK_VER}.tar.gz"
DXVK_URL="https://github.com/doitsujin/dxvk/releases/download/v${DXVK_VER}/${DXVK_TAR}"
DXVK_SHA256="18798917339c189a6b310f7f72a52fb85bbffc3b2c947b7934b5d271e522405c"

VKD3D_VER="3.2"
VKD3D_TAR="vkd3d-proton-${VKD3D_VER}.tar.zst"
VKD3D_URL="https://github.com/HansKristian-Work/vkd3d-proton/releases/download/v${VKD3D_VER}/${VKD3D_TAR}"
VKD3D_SHA256="48c7bec7ce0846d045d97998a66a9d1a34bc7643ef6dae75a3cb81e810d08d9b"

DXVK_NVAPI_VER="0.9.3"
DXVK_NVAPI_TAR="dxvk-nvapi-v${DXVK_NVAPI_VER}.tar.gz"
DXVK_NVAPI_URL="https://github.com/jp7677/dxvk-nvapi/releases/download/v${DXVK_NVAPI_VER}/${DXVK_NVAPI_TAR}"
DXVK_NVAPI_SHA256="284033c38e463ba31d40466d650d0c411df6f64bbf8ed3d19c9ca0cadf31dfd3"

PACKAGES=(
    libvkd3d1
    libvkd3d-shader1
    libpcsclite1
    libunwind8
    libxkbregistry0
)
[[ "${RT_ARCH}" == x86_64 ]] || PACKAGES=()

echo "[1/3] Downloading Win32 runtime packages (Wine + DXVK ${DXVK_VER} + vkd3d-proton ${VKD3D_VER})..."
(
    cd "${DEB_DIR}"
    # Older Ubuntu Wine 10 and Winelib DXVK packages must not be extracted over WineHQ/FavorOS Wine.
    rm -f wine64_*.deb wine64-preloader_*.deb wine-common_*.deb libwine_*.deb dxvk_*.deb dxvk-wine64_*.deb
    download_pinned() {
        local file="$1" url="$2" sha="$3"
        if [[ ! -f "${file}" ]] || ! echo "${sha}  ${file}" | sha256sum -c --quiet - 2>/dev/null; then
            echo "  -> ${url}"
            curl -fL --proto =https --tlsv1.2 --retry 3 -o "${file}.part" "${url}"
            echo "${sha}  ${file}.part" | sha256sum -c --quiet - || { echo "ERROR: ${file}: checksum mismatch"; exit 1; }
            mv "${file}.part" "${file}"
        fi
    }
    [[ "${RT_ARCH}" != x86_64 ]] || download_pinned "${WINE_DEB}" "${WINE_URL}" "${WINE_SHA256}"
    download_pinned "${DXVK_TAR}" "${DXVK_URL}" "${DXVK_SHA256}"
    download_pinned "${VKD3D_TAR}" "${VKD3D_URL}" "${VKD3D_SHA256}"
    download_pinned "${DXVK_NVAPI_TAR}" "${DXVK_NVAPI_URL}" "${DXVK_NVAPI_SHA256}"
    for pkg in ${PACKAGES[@]+"${PACKAGES[@]}"}; do
        if ! ls "${pkg}_"*.deb >/dev/null 2>&1; then
            echo "  -> apt-get download ${pkg}"
            apt-get download "${pkg}" || true
        fi
    done
)

echo "[2/3] Extracting packages into ${STAGE_DIR}..."
. "${ROOT_DIR}/os-builder/lib.sh"
empty_case_dir "${STAGE_DIR}"
[[ "${RT_ARCH}" != x86_64 ]] || dpkg-deb -x "${DEB_DIR}/${WINE_DEB}" "${STAGE_DIR}"
unpack_debs "${DEB_DIR}" "${STAGE_DIR}" ${PACKAGES[@]+"${PACKAGES[@]}"}

# FavorOS's own Wine (os-builder/build-wine.sh: upstream + our patches + LiberNT code) replaces
# WineHQ's package when it has been built.
FAVOR_WINE="${BUILD_DIR}/wine-favor/opt/wine-stable"
if [[ -x "${FAVOR_WINE}/bin/wine" ]]; then
    echo "  + FavorOS Wine: $(cat "${FAVOR_WINE}/FAVOROS-BUILD" 2>/dev/null)"
    rm -rf "${STAGE_DIR}/opt/wine-stable"
    mkdir -p "${STAGE_DIR}/opt"
    cp -a "${FAVOR_WINE}" "${STAGE_DIR}/opt/wine-stable"
fi

echo "[3/3] Creating normalized /opt/favoros/runtime layout..."
RUNTIME_DIR="${STAGE_DIR}/opt/favoros/runtime"
mkdir -p "${RUNTIME_DIR}/bin" "${RUNTIME_DIR}/dxvk/x64" "${RUNTIME_DIR}/dxvk/x32" \
         "${RUNTIME_DIR}/vkd3d/x64" "${RUNTIME_DIR}/vkd3d/x32" \
         "${RUNTIME_DIR}/nvapi/x64" "${RUNTIME_DIR}/nvapi/x32"

# WineHQ layout: /opt/wine-stable/{bin,lib/wine/{x86_64-unix,x86_64-windows,i386-windows}}.
WINE_BIN="${STAGE_DIR}/opt/wine-stable/bin/wine"
WINESERVER_BIN="${STAGE_DIR}/opt/wine-stable/bin/wineserver"
PRELOADER_BIN=""
[[ -x "${WINE_BIN}" ]] || WINE_BIN=""
# Developer tools are not needed at run time.
rm -f "${STAGE_DIR}"/opt/wine-stable/bin/{widl,winebuild,winedump,winegcc,wineg++,winecpp,winemaker,wmc,wrc,function_grep.pl}
rm -rf "${STAGE_DIR}/opt/wine-stable/include" "${STAGE_DIR}/opt/wine-stable/share/man"

if [[ -z "${WINE_BIN}" ]]; then
    echo "ERROR: Could not locate extracted wine binary inside ${STAGE_DIR}"
    find "${STAGE_DIR}" -maxdepth 4
    exit 1
fi

REL_WINE="/${WINE_BIN#${STAGE_DIR}/}"
echo "  Found wine binary      : ${REL_WINE}"
echo "  Found wineserver       : /${WINESERVER_BIN#${STAGE_DIR}/}"

# Create clean entrypoints in /opt/favoros/runtime/bin
cat > "${RUNTIME_DIR}/bin/wine" <<EOF
#!/bin/sh
export WINELOADER="${REL_WINE}"
export WINESERVER="/${WINESERVER_BIN#${STAGE_DIR}/}"
export LD_LIBRARY_PATH="/usr/lib/x86_64-linux-gnu:/lib/x86_64-linux-gnu:\${LD_LIBRARY_PATH:-}"
exec "${REL_WINE}" "\$@"
EOF
chmod 0755 "${RUNTIME_DIR}/bin/wine"
ln -sf wine "${RUNTIME_DIR}/bin/wine64"

if [[ -n "${WINESERVER_BIN}" ]]; then
    ln -sf "/${WINESERVER_BIN#${STAGE_DIR}/}" "${RUNTIME_DIR}/bin/wineserver"
fi
if [[ -n "${PRELOADER_BIN}" ]]; then
    ln -sf "/${PRELOADER_BIN#${STAGE_DIR}/}" "${RUNTIME_DIR}/bin/wine-preloader"
fi

# Ensure user32.dll can always find mingw zlib1.dll in both 64-bit & 32-bit WoW64 directories
if [[ -f "${STAGE_DIR}/usr/x86_64-w64-mingw32/lib/zlib1.dll" && -d "${STAGE_DIR}/opt/wine-stable/lib/wine/x86_64-windows" ]]; then
    cp -f "${STAGE_DIR}/usr/x86_64-w64-mingw32/lib/zlib1.dll" \
          "${STAGE_DIR}/opt/wine-stable/lib/wine/x86_64-windows/zlib1.dll"
fi
if [[ -f "${STAGE_DIR}/usr/i686-w64-mingw32/lib/zlib1.dll" && -d "${STAGE_DIR}/opt/wine-stable/lib/wine/i386-windows" ]]; then
    cp -f "${STAGE_DIR}/usr/i686-w64-mingw32/lib/zlib1.dll" \
          "${STAGE_DIR}/opt/wine-stable/lib/wine/i386-windows/zlib1.dll"
fi

# Extract official native Windows PE DXVK (64-bit & 32-bit), vkd3d-proton (64-bit & 32-bit),
# and dxvk-nvapi (NVIDIA DLSS / Reflex / NVAPI).
DXVK_TMP="$(mktemp -d)"
VKD3D_TMP="$(mktemp -d)"
NVAPI_TMP="$(mktemp -d)"
trap 'rm -rf "${DXVK_TMP}" "${VKD3D_TMP}" "${NVAPI_TMP}"' EXIT
tar -xzf "${DEB_DIR}/${DXVK_TAR}" -C "${DXVK_TMP}"
cp -f "${DXVK_TMP}/dxvk-${DXVK_VER}/x64"/*.dll "${RUNTIME_DIR}/dxvk/x64/"
cp -f "${DXVK_TMP}/dxvk-${DXVK_VER}/x32"/*.dll "${RUNTIME_DIR}/dxvk/x32/"
tar --zstd -xf "${DEB_DIR}/${VKD3D_TAR}" -C "${VKD3D_TMP}"
cp -f "${VKD3D_TMP}/vkd3d-proton-${VKD3D_VER}/x64"/*.dll "${RUNTIME_DIR}/vkd3d/x64/"
cp -f "${VKD3D_TMP}/vkd3d-proton-${VKD3D_VER}/x86"/*.dll "${RUNTIME_DIR}/vkd3d/x32/"
tar -xzf "${DEB_DIR}/${DXVK_NVAPI_TAR}" -C "${NVAPI_TMP}"
cp -f "${NVAPI_TMP}/x64"/*.dll "${RUNTIME_DIR}/nvapi/x64/"
cp -f "${NVAPI_TMP}/x32"/*.dll "${RUNTIME_DIR}/nvapi/x32/"
if [[ "${RT_ARCH}" == x86_64 && -f "${NVAPI_TMP}/layer/libdxvk_nvapi_vkreflex_layer.so" ]]; then
    mkdir -p "${STAGE_DIR}/usr/lib/x86_64-linux-gnu" "${STAGE_DIR}/usr/share/vulkan/implicit_layer.d"
    cp -f "${NVAPI_TMP}/layer/libdxvk_nvapi_vkreflex_layer.so" "${STAGE_DIR}/usr/lib/x86_64-linux-gnu/"
    sed 's|"library_path": *"[^"]*"|"library_path": "/usr/lib/x86_64-linux-gnu/libdxvk_nvapi_vkreflex_layer.so"|' \
        "${NVAPI_TMP}/layer/VkLayer_DXVK_NVAPI_reflex.json" \
        > "${STAGE_DIR}/usr/share/vulkan/implicit_layer.d/VkLayer_DXVK_NVAPI_reflex.json"
fi

# Strip man/doc/lintian to keep FavorOS rootfs lean and fast
[[ ! -d "${STAGE_DIR}/usr/share/doc" ]] || find "${STAGE_DIR}/usr/share/doc" ! -type d ! -name copyright -delete
rm -rf "${STAGE_DIR}/usr/share/man" "${STAGE_DIR}/usr/share/bug" "${STAGE_DIR}/usr/share/lintian"

echo "=== Win32 Runtime staged ==="
du -sh "${STAGE_DIR}"
ls -lh "${RUNTIME_DIR}/bin" "${RUNTIME_DIR}/dxvk/x64" "${RUNTIME_DIR}/dxvk/x32" "${RUNTIME_DIR}/vkd3d/x64" "${RUNTIME_DIR}/vkd3d/x32"
