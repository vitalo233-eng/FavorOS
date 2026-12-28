#!/usr/bin/env bash
# FEX: runs the x86 code of Windows programs under Wine on arm64. Two Windows DLLs:
#   libarm64ecfex.dll (64-bit programs, ARM64EC) and libwow64fex.dll (32-bit, WoW64).
# Result: build/fex/*.dll, installed into Wine's aarch64-windows directory by build-image.sh.
#   LLVM_MINGW=…/llvm-mingw [FEX_SRC=…] os-builder/arm64/build-fex.sh
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
FEX_TAG="${FEX_TAG:-FEX-2612.1}"
FEX_SRC="${FEX_SRC:-${BUILD_DIR}/fex-src}"
OUT="${BUILD_DIR}/fex"
export PATH="${LLVM_MINGW:?path to llvm-mingw}/bin:${PATH}"
[[ -d "${FEX_SRC}/.git" ]] || git clone -q --depth 1 --branch "${FEX_TAG}" --recurse-submodules --shallow-submodules \
    https://github.com/FEX-Emu/FEX.git "${FEX_SRC}"
mkdir -p "${OUT}"
# HAS_CLANG_PRESERVE_ALL=FALSE: clang 23 for Windows puts the locals of a preserve_all function over
# the registers it saved. fsin and f2xm1 of a 64-bit program came back with another rbx.
for t in arm64ec:arm64ecfex aarch64:wow64fex; do
    B="${BUILD_DIR}/fex-${t%%:*}"
    cmake -S "${FEX_SRC}" -B "${B}" -G "Unix Makefiles" \
        -DCMAKE_TOOLCHAIN_FILE="${FEX_SRC}/Data/CMake/toolchain_mingw.cmake" -DMINGW_TRIPLE="${t%%:*}-w64-mingw32" \
        -DCMAKE_BUILD_TYPE=Release -DENABLE_LTO=False -DTUNE_CPU=none -DBUILD_TESTING=False -DENABLE_JEMALLOC_GLIBC_ALLOC=False \
        -DHAS_CLANG_PRESERVE_ALL=FALSE
    cmake --build "${B}" -j"$(nproc)" --target "${t##*:}"
    f="$(find "${B}" -name "lib${t##*:}.dll" | head -1)"
    [[ -n "$f" ]] || { echo "ERROR: lib${t##*:}.dll was not built" >&2; exit 1; }
    "${t%%:*}-w64-mingw32-strip" -o "${OUT}/lib${t##*:}.dll" "$f"
done
cp "${FEX_SRC}/LICENSE" "${OUT}/LICENSE"
echo "${FEX_TAG}" > "${OUT}/VERSION"
ls -lh "${OUT}"
