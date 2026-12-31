#!/usr/bin/env bash
# FEX for Linux programs: runs x86-64 and x86 programs of the PC boxes (favor-box) on arm64.
# Result: build/fex-linux, installed as /usr/lib/favoros/x86 by build-image.sh. The folder carries
# the C library it was linked with: it is mounted into boxes that have nothing for arm64.
#   LLVM_MINGW=…/llvm-mingw [FEX_SRC=…] [ARM64_ROOT=…] os-builder/arm64/build-fex-linux.sh
# The compiler is the one of build-fex.sh: any clang makes code for arm64 Linux.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${FAVOR_BUILD_DIR:-$(readlink -f "${ROOT_DIR}/build")}"
FEX_TAG="${FEX_TAG:-FEX-2612.1}"
FEX_SRC="${FEX_SRC:-${BUILD_DIR}/fex-src}"
SYS="${ARM64_ROOT:-${BUILD_DIR}/arm64-root}"
CL="${LLVM_MINGW:?path to llvm-mingw}/bin"
B="${BUILD_DIR}/fex-linux-build"; OUT="${BUILD_DIR}/fex-linux"
HOME_DIR=/usr/lib/favoros/x86
L="${SYS}/usr/lib/aarch64-linux-gnu"
[[ -e "${L}/libc.so.6" ]] || { echo "ERROR: no arm64 build root in ${SYS} (make-root.sh)" >&2; exit 1; }
[[ -d "${FEX_SRC}/.git" ]] || git clone -q --depth 1 --branch "${FEX_TAG}" --recurse-submodules --shallow-submodules \
    https://github.com/FEX-Emu/FEX.git "${FEX_SRC}"

# Our patches go to a tree of links: the sources are shared with build-fex.sh.
SRC="${BUILD_DIR}/fex-linux-src"
rm -rf "${SRC}"; cp -as "$(readlink -f "${FEX_SRC}")" "${SRC}"
for p in "${ROOT_DIR}"/os-builder/arm64/fex-patches/*.patch; do
    sed -n 's#^+++ b/##p' "$p" | while read -r f; do cp --remove-destination "$(readlink -f "${SRC}/$f")" "${SRC}/$f"; done
    patch -s -p1 -d "${SRC}" < "$p"
done

mkdir -p "${B}"
LINK="-fuse-ld=lld --no-default-config --rtlib=libgcc --unwindlib=libgcc"
cat > "${B}/toolchain.cmake" <<EOF
set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR aarch64)
set(CMAKE_SYSROOT "${SYS}")
set(CMAKE_FIND_ROOT_PATH "${SYS}")
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
set(CMAKE_C_COMPILER "${CL}/clang")
set(CMAKE_CXX_COMPILER "${CL}/clang++")
set(CMAKE_C_COMPILER_TARGET aarch64-linux-gnu)
set(CMAKE_CXX_COMPILER_TARGET aarch64-linux-gnu)
set(CMAKE_AR "${CL}/llvm-ar" CACHE FILEPATH "")
set(CMAKE_RANLIB "${CL}/llvm-ranlib" CACHE FILEPATH "")
set(CMAKE_C_FLAGS_INIT "--no-default-config")
set(CMAKE_CXX_FLAGS_INIT "--no-default-config -stdlib=libstdc++")
set(CMAKE_SHARED_LINKER_FLAGS_INIT "${LINK}")
set(CMAKE_EXE_LINKER_FLAGS_INIT "${LINK} -static-libgcc -static-libstdc++ -Wl,--dynamic-linker=${HOME_DIR}/lib/ld-linux-aarch64.so.1 -Wl,-rpath,${HOME_DIR}/lib")
EOF
cmake -S "${SRC}" -B "${B}" -G Ninja -DCMAKE_TOOLCHAIN_FILE="${B}/toolchain.cmake" -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="${HOME_DIR}" -DCMAKE_SKIP_RPATH=ON -DENABLE_LTO=False -DTUNE_CPU=none -DTUNE_ARCH=armv8-a \
    -DBUILD_TESTING=False -DBUILD_FEXCONFIG=False -DBUILD_THUNKS=False -DENABLE_CCACHE=False -DENABLE_OFFLINE_TELEMETRY=False \
    -DHAS_CLANG_PRESERVE_ALL=FALSE
ninja -C "${B}" ${CARGO_BUILD_JOBS:+-j "${CARGO_BUILD_JOBS}"} FEX FEXServer

# mesa/ is of build-mesa-x86.sh.
mkdir -p "${OUT}"; find "${OUT}" -mindepth 1 -maxdepth 1 ! -name mesa -exec rm -rf {} +; mkdir -p "${OUT}/lib"
for x in FEX FEXServer; do
    "${CL}/llvm-strip" -o "${OUT}/$x" "${B}/Bin/$x"
    for need in $("${CL}/llvm-readelf" -d "${OUT}/$x" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'); do
        cp -L "${L}/${need}" "${OUT}/lib/"
    done
done
cp -L "${L}/ld-linux-aarch64.so.1" "${OUT}/lib/"
# Go switches between its threads by signals that change where a program goes on; under FEX that corrupts
# it (yay and other Go programs crash at random). This is Go's own switch, for every program in the boxes.
# System call filters are emulated: without them the sandboxes of GTK's image loaders and browsers fail.
mkdir -p "${OUT}/share/fex-emu"
echo '{"Config":{"Env":"GODEBUG=asyncpreemptoff=1","NeedsSeccomp":"1"}}' > "${OUT}/share/fex-emu/Config.json"
cp "${FEX_SRC}/LICENSE" "${OUT}/LICENSE"
echo "${FEX_TAG}" > "${OUT}/VERSION"
du -sh "${OUT}"; ls "${OUT}" "${OUT}/lib"
