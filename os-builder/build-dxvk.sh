#!/usr/bin/env bash
# Builds FavorOS's patched DXVK (native Windows PE x64 + x32 DLLs) completely unprivileged:
#   - fetches meson, ninja-build, and glslang-tools via apt-get download + dpkg -x if not installed
#   - checks out pinned DXVK v3.2.1 into build/dxvk-src (cached across runs)
#   - applies FavorOS patches from os-builder/dxvk/patches/ (UWP CoreWindow swapchain support, etc.)
#   - cross-compiles release x64 and x32 DLLs into build/dxvk-favor/{x64,x32}
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
DXVK_VER="3.2.1"
DXVK_TAG="v${DXVK_VER}"
DXVK_SRC="${BUILD_DIR}/dxvk-src"
DXVK_WORK="${BUILD_DIR}/dxvk-work"
DXVK_OUT="${BUILD_DIR}/dxvk-favor"
PATCH_DIR="${ROOT_DIR}/os-builder/dxvk/patches"
TOOLS_DIR="${BUILD_DIR}/dxvk-tools"
TOOL_DEBS="${BUILD_DIR}/dxvk-tool-debs"
JOBS="${JOBS:-$(nproc)}"

mkdir -p "${BUILD_DIR}" "${DXVK_OUT}/x64" "${DXVK_OUT}/x32"

# Ensure meson, ninja, and glslangValidator are available (unprivileged local unpack if missing).
if ! command -v meson >/dev/null 2>&1 || ! command -v ninja >/dev/null 2>&1 || ! command -v glslangValidator >/dev/null 2>&1; then
    mkdir -p "${TOOLS_DIR}" "${TOOL_DEBS}"
    (
        cd "${TOOL_DEBS}"
        for pkg in meson ninja-build glslang-tools; do
            ls "${pkg}"_*.deb >/dev/null 2>&1 || apt-get download "${pkg}" >/dev/null
        done
        for deb in *.deb; do
            dpkg -x "${deb}" "${TOOLS_DIR}"
        done
    )
    export PATH="${TOOLS_DIR}/usr/bin:${PATH}"
    export PYTHONPATH="${TOOLS_DIR}/usr/lib/python3/dist-packages:${PYTHONPATH:-}"
    export LD_LIBRARY_PATH="${TOOLS_DIR}/usr/lib/x86_64-linux-gnu:${LD_LIBRARY_PATH:-}"
fi

# Ensure DXVK source tree (pinned tag v3.2.1 with submodules).
if [[ ! -d "${DXVK_SRC}/.git" ]]; then
    echo "[build-dxvk] Cloning DXVK ${DXVK_TAG}..."
    git clone --branch "${DXVK_TAG}" --depth 1 --recurse-submodules --shallow-submodules \
        https://github.com/doitsujin/dxvk.git "${DXVK_SRC}"
fi

# Prepare clean patched working copy.
echo "[build-dxvk] Preparing patched source tree in ${DXVK_WORK}..."
rm -rf "${DXVK_WORK}"
cp -a "${DXVK_SRC}" "${DXVK_WORK}"

shopt -s nullglob
for p in "${PATCH_DIR}"/*.patch; do
    echo "[build-dxvk] Applying $(basename "${p}")..."
    patch -d "${DXVK_WORK}" -p1 --forward < "${p}"
done
shopt -u nullglob

make_cross_file() {
    local arch="$1" out="$2" prefix cpu_family cpu
    if [[ "${arch}" == "64" ]]; then
        prefix="x86_64-w64-mingw32"
        cpu_family="x86_64"
        cpu="x86_64"
    else
        prefix="i686-w64-mingw32"
        cpu_family="x86"
        cpu="i686"
    fi
    local cc="${prefix}-gcc"
    local cxx="${prefix}-g++"
    command -v "${prefix}-gcc-posix" >/dev/null 2>&1 && cc="${prefix}-gcc-posix"
    command -v "${prefix}-g++-posix" >/dev/null 2>&1 && cxx="${prefix}-g++-posix"
    cat > "${out}" <<EOF
[binaries]
c = '${cc}'
cpp = '${cxx}'
ar = '${prefix}-ar'
strip = '${prefix}-strip'
windres = '${prefix}-windres'

[properties]
needs_exe_wrapper = true

[host_machine]
system = 'windows'
cpu_family = '${cpu_family}'
cpu = '${cpu}'
endian = 'little'
EOF
}

build_arch() {
    local arch="$1" subdir="$2"
    local cross="${DXVK_WORK}/favoros-win${arch}.txt"
    local bdir="${DXVK_WORK}/build.${arch}"
    local idir="${DXVK_WORK}/install.${arch}"
    make_cross_file "${arch}" "${cross}"
    echo "[build-dxvk] Configuring DXVK ${DXVK_VER} (${subdir})..."
    meson setup "${bdir}" "${DXVK_WORK}" \
        --cross-file "${cross}" \
        --buildtype release \
        --prefix "${idir}" \
        --bindir "${subdir}" \
        --libdir "${subdir}" \
        --strip \
        -Denable_d3d8=true \
        -Denable_d3d9=true \
        -Denable_d3d10=true \
        -Denable_d3d11=true \
        -Denable_dxgi=true \
        > "${BUILD_DIR}/dxvk-configure-${subdir}.log" 2>&1
    echo "[build-dxvk] Compiling DXVK ${DXVK_VER} (${subdir}, -j${JOBS})..."
    ninja -C "${bdir}" -j"${JOBS}" install > "${BUILD_DIR}/dxvk-build-${subdir}.log" 2>&1
    cp -f "${idir}/${subdir}"/*.dll "${DXVK_OUT}/${subdir}/"
}

build_arch 64 x64
build_arch 32 x32

printf "FavorOS DXVK %s (CoreWindow)\n" "${DXVK_VER}" > "${DXVK_OUT}/FAVOROS-BUILD"

echo "[build-dxvk] Ready in ${DXVK_OUT}:"
ls -lh "${DXVK_OUT}/x64" "${DXVK_OUT}/x32"
