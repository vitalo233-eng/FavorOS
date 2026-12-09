#!/usr/bin/env bash
set -euo pipefail

# Kernel-Mode Driver Framework for Windows drivers of USB devices in FavorOS's Wine:
# wdfldr.sys (KMDF loader, LiberNT) and wdf01000.sys (Microsoft's open-source WDF, MIT, as LiberNT
# builds it), compiled with MinGW against LiberNT's own DDK headers. Output in build/kmdf/,
# installed by build-image.sh into Wine's system32\drivers.
#
# Needs (once, on the build PC): sudo apt install gcc-mingw-w64 g++-mingw-w64

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
LNT_COMMIT="${LNT_COMMIT:-37d8441069b626448d4da80ed654eb22b06b8225}"
LNT="${LIBERNT_SRC:-${BUILD_DIR}/libernt-src}"
WINE_WORK="${BUILD_DIR}/wine-work"
OUT="${BUILD_DIR}/kmdf"
GEN="${BUILD_DIR}/kmdf-gen"
OBJ="${BUILD_DIR}/kmdf-obj"
CC=x86_64-w64-mingw32-gcc
CXX=x86_64-w64-mingw32-g++

command -v "$CC" >/dev/null || { echo "ERROR: $CC missing (gcc-mingw-w64)"; exit 1; }

echo "[1/4] LiberNT sources (${LNT_COMMIT:0:12})"
if [[ ! -d "${LNT}/sdk/lib/drivers/wdf" ]]; then
    git clone -q --filter=blob:none --no-checkout https://github.com/LiberNT/LiberNT.git "${LNT}"
    git -C "${LNT}" sparse-checkout set sdk/include sdk/lib/drivers/wdf sdk/lib/drivers/aux_klib \
        sdk/lib/drivers/usbdex sdk/lib/drivers/wdmsec sdk/lib/pseh sdk/tools/hpp
    git -C "${LNT}" checkout -q "${LNT_COMMIT}"
fi

echo "[2/4] Generated headers (hpp, wmc)"
rm -rf "${GEN}" "${OBJ}"
mkdir -p "${GEN}/ddk" "${GEN}/psdk" "${GEN}/mc" "${OBJ}" "${OUT}"
gcc -O1 -o "${GEN}/hpp" "${LNT}/sdk/tools/hpp/hpp.c"
(cd "${LNT}/sdk/include/xdk" && for p in "wdm ddk" "ntddk ddk" "ntifs ddk" "devioctl psdk" "ntdef psdk" "winnt psdk"; do
    set -- $p; "${GEN}/hpp" "$1.template.h" "${GEN}/$2/$1.h" >/dev/null; done)
WMC="${WINE_WORK}/build/tools/wmc/wmc"
[[ -x "$WMC" ]] || { echo "ERROR: Wine's wmc missing — run build-wine.sh first"; exit 1; }
for m in bugcodes ntiologc; do "$WMC" -U -H "${GEN}/mc/$m.h" -o "${GEN}/mc/$m.rc" "${LNT}/sdk/include/libernt/mc/$m.mc"; done

I="${LNT}/sdk/include"
INC=(-I"${GEN}/ddk" -I"${GEN}/mc" -I"${GEN}/psdk" -I"$I/ddk" -I"$I/psdk" -I"$I/crt" -I"$I/vcruntime" -I"$I"
     -I"$I/wdf/kmdf/1.33" -I"${LNT}/sdk/lib/pseh/include" -I"$I/ndk" -I"$I/libernt")
DEFS=(-D_AMD64_ -D_M_AMD64 -D_WIN64 -DWIN32 -D_WINDOWS -D_NTDRIVER_ -D_KERNEL_MODE -DNTDDI_VERSION=0x0A00000C
      -D_WIN32_WINNT=0x0A00 -DWINVER=0x0A00 -D__REACTOS__ -DUNICODE -D_UNICODE -D_NTSYSTEM_)
FLAGS=(-nostdinc -O2 -mno-red-zone -fno-builtin -fno-strict-aliasing -fms-extensions -fshort-wchar
       -Wno-attributes -Wno-unknown-pragmas -Wno-write-strings -Wno-switch)
LDFLAGS=(-shared -nostdlib -Wl,--subsystem,native -Wl,--disable-runtime-pseudo-reloc -Wl,--disable-auto-import)

def_from_spec() { # spec module.sys > .def
    echo "LIBRARY $2"; echo EXPORTS
    grep -v '^#\|^\s*$' "$1" | sed -E 's/^@ (stdcall|cdecl)( -private)? ([A-Za-z0-9_]+).*/\3/'
}

# aux_klib reads the bug-check data only for crash dumps, which user-space drivers never write.
printf 'unsigned long KiBugCheckData[5];\n' > "${OBJ}/kcompat.c"
$CC -c -O2 -o "${OBJ}/kcompat.o" "${OBJ}/kcompat.c"
for f in "${LNT}"/sdk/lib/drivers/aux_klib/*.c; do
    $CC -c "${FLAGS[@]}" "${DEFS[@]}" "${INC[@]}" -o "${OBJ}/aux_$(basename "$f").o" "$f"
done

echo "[3/4] wdfldr.sys"
W="${LNT}/sdk/lib/drivers/wdf"
for f in "$W"/wdfldr/*.c; do
    $CC -c "${FLAGS[@]}" "${DEFS[@]}" -I"$W/wdfldr" -I"$W/shared/inc/private/common" -I"$W/kmdf/inc/private" \
        "${INC[@]}" -o "${OBJ}/ldr_$(basename "$f").o" "$f"
done
def_from_spec "$W/wdfldr/wdfldr.spec" wdfldr.sys > "${OBJ}/wdfldr.def"
$CC "${LDFLAGS[@]}" -Wl,--entry,0 -o "${OUT}/wdfldr.sys" "${OBJ}"/ldr_*.o "${OBJ}"/aux_*.o "${OBJ}/kcompat.o" \
    "${OBJ}/wdfldr.def" -lntoskrnl -lhal

echo "[4/4] wdf01000.sys"
if ! command -v "$CXX" >/dev/null; then
    echo "  ! $CXX missing (g++-mingw-w64): wdf01000.sys not built"
else
    echo "  (KMDF C++ build — next step)"
fi
ls -la "${OUT}"
