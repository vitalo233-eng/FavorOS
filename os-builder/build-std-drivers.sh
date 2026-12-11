#!/usr/bin/env bash
set -euo pipefail

# The standard set of Windows drivers for USB devices in Windows mode (task 58.5): what Windows
# itself brings for devices without a manufacturer driver. Built with MinGW from LiberNT:
#   winusb.sys   generic driver (WinUSB devices; programs talk to it through winusb.dll,
#                Wine patch 0005)
#   usbccgp.sys  composite devices: splits a device into its functions (USB\COMPOSITE)
#   hidusb.sys   HID minidriver under Wine's hidclass.sys (keyboards, mice, gamepads...)
#   ndis.sys     NDIS library for network adapter drivers (Wine: stub)
#   ndisuio.sys  NDIS protocol giving programs raw frames of an adapter (favor-netbridge.exe)
#   ks.sys       kernel streaming library for audio / video drivers (Wine: none)
#   portcls.sys  port class library most sound card drivers use, with drmk.sys (C++:
#                g++-mingw-w64; skipped when missing)
# Wine patches 0008 and 0009 add the kernel services ndis.sys and ks.sys import.
# with their INF files from os-builder/windows-drivers/. Output in build/windows-drivers/,
# installed by build-image.sh into /usr/share/favor/windows-drivers (Settings lists them as
# "FavorOS" drivers; Wine copies the chosen one into drive C:).
#
# Needs (once, on the build PC): sudo apt install gcc-mingw-w64

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
LNT_COMMIT="${LNT_COMMIT:-37d8441069b626448d4da80ed654eb22b06b8225}"
LNT="${LIBERNT_SRC:-${BUILD_DIR}/libernt-src}"
OUT="${BUILD_DIR}/windows-drivers"
GEN="${BUILD_DIR}/std-gen"
OBJ="${BUILD_DIR}/std-obj"
CC=x86_64-w64-mingw32-gcc

command -v "$CC" >/dev/null || { echo "ERROR: $CC missing (gcc-mingw-w64)"; exit 1; }

echo "[1/3] LiberNT sources (${LNT_COMMIT:0:12})"
if [[ ! -d "${LNT}/drivers/wdm/audio/drm/drmk" ]]; then
    [[ -d "${LNT}/.git" ]] || git clone -q --filter=blob:none --no-checkout https://github.com/LiberNT/LiberNT.git "${LNT}"
    git -C "${LNT}" sparse-checkout set sdk/include sdk/lib/drivers sdk/lib/pseh sdk/tools/hpp \
        drivers/usb/winusb drivers/usb/usbccgp drivers/hid/hidusb dll/win32/winusb \
        drivers/network/ndis drivers/network/ndisuio drivers/ksfilter/ks drivers/wdm/audio/backpln \
        drivers/wdm/audio/drm
    git -C "${LNT}" checkout -q "${LNT_COMMIT}"
fi

echo "[2/3] Generated headers"
rm -rf "${GEN}" "${OBJ}" "${OUT}"
mkdir -p "${GEN}/ddk" "${GEN}/psdk" "${GEN}/mc" "${OBJ}" "${OUT}"
gcc -O1 -o "${GEN}/hpp" "${LNT}/sdk/tools/hpp/hpp.c"
(cd "${LNT}/sdk/include/xdk" && for p in "wdm ddk" "ntddk ddk" "ntifs ddk" "devioctl psdk" "ntdef psdk" "winnt psdk"; do
    set -- $p; "${GEN}/hpp" "$1.template.h" "${GEN}/$2/$1.h" >/dev/null; done)
# Bug-check and event-log message headers are not needed by these drivers.
: > "${GEN}/mc/bugcodes.h"; : > "${GEN}/mc/ntiologc.h"

I="${LNT}/sdk/include"
INC=(-I"${GEN}/ddk" -I"${GEN}/mc" -I"${GEN}/psdk" -I"$I/ddk" -I"$I/psdk" -I"$I/crt" -I"$I/vcruntime" -I"$I"
     -I"${LNT}/sdk/lib/pseh/include" -I"$I/ndk" -I"$I/libernt" -I"$I/reactos" -I"$I/dxsdk")
DEFS=(-D_AMD64_ -D_M_AMD64 -D_WIN64 -DWIN32 -D_WINDOWS -D_NTDRIVER_ -D_KERNEL_MODE -DNTDDI_VERSION=0x0A00000C
      -D_WIN32_WINNT=0x0A00 -DWINVER=0x0A00 -D__REACTOS__ -DUNICODE -D_UNICODE -D_NTSYSTEM_
      -DMANUALLY_INITIATED_CRASH=0xE2 -DBUGCODE_ID_DRIVER=0xAC)
FLAGS=(-nostdinc -O2 -mno-red-zone -fno-builtin -fno-strict-aliasing -fms-extensions -fshort-wchar
       -Wno-attributes -Wno-unknown-pragmas -Wno-write-strings -Wno-switch -Wno-multichar)
LDFLAGS=(-shared -nostdlib -Wl,--subsystem,native -Wl,--disable-runtime-pseudo-reloc -Wl,--disable-auto-import
         -Wl,--entry,DriverEntry)

echo "[3/3] Drivers"
# hidusb reads KdDebuggerEnabled only to decide on debug output; no kernel debugger in Wine.
printf 'unsigned char KdDebuggerEnabled;\n' > "${OBJ}/kcompat.c"
$CC -c -O2 -o "${OBJ}/kcompat.o" "${OBJ}/kcompat.c"
build() { # dir name libs...
    local dir="$1" name="$2"; shift 2
    for f in "${LNT}/drivers/${dir}"/*.c; do
        $CC -c "${FLAGS[@]}" "${DEFS[@]}" "${INC[@]}" -I"${LNT}/drivers/${dir}" -o "${OBJ}/${name}_$(basename "$f").o" "$f"
    done
    $CC "${LDFLAGS[@]}" -o "${OUT}/${name}.sys" "${OBJ}/${name}"_*.o "${OBJ}/kcompat.o" "$@" -lgcc
    echo "  ${name}.sys"
}
build usb/winusb winusb -lntoskrnl -lhal -lusbd
build usb/usbccgp usbccgp -lntoskrnl -lhal -lusbd
build hid/hidusb hidusb -lhidclass -lntoskrnl -lusbd -lhal

# Libraries other drivers link against: built as drivers (not _NTSYSTEM_) with their exports.
def_from_spec() { # spec module > .def
    echo "LIBRARY $2"; echo EXPORTS
    grep -v '^\s*#\|^\s*$' "$1" | sed -E 's/^\s*@ +(stdcall|cdecl|fastcall|extern)( +-[a-z_=0-9,-]+)* +([A-Za-z0-9_]+).*/\3/' \
        | grep -E '^[A-Za-z_][A-Za-z0-9_]*$'
}
library() { # srcdir name spec entry extra-flags...
    local src="$1" name="$2" spec="$3" entry="$4"; shift 4
    for f in "$src"/*.c; do
        $CC -c "${FLAGS[@]}" "${DEFS[@]}" "$@" "${INC[@]}" -I"$src" -o "${OBJ}/${name}_$(basename "$f").o" "$f"
    done
    def_from_spec "$spec" "${name}.sys" > "${OBJ}/${name}.def"
    $CC "${LDFLAGS[@]/--entry,DriverEntry/--entry,$entry}" -o "${OUT}/${name}.sys" "${OBJ}/${name}"_*.o \
        "${OBJ}/kcompat.o" "${OBJ}/${name}.def" -lntoskrnl -lhal -lgcc
    echo "  ${name}.sys"
}
# object.c is not part of LiberNT's ndis build (NDIS 6 generic objects).
mkdir -p "${OBJ}/ndis-src" && cp "${LNT}"/drivers/network/ndis/ndis/*.c "${OBJ}/ndis-src/" && rm -f "${OBJ}/ndis-src/object.c"
library "${OBJ}/ndis-src" ndis "${LNT}/drivers/network/ndis/ndis.spec" DriverEntry -U_NTSYSTEM_ \
    -I"${LNT}/drivers/network/ndis/include" -I"${LNT}/drivers/network/ndis/ndis" -DNDIS_WRAPPER -DNDIS51 \
    -DNDIS51_MINIPORT -DNDIS_MINIPORT_DRIVER -DNDIS_LEGACY_DRIVER=1 -DNDIS_LEGACY_MINIPORT=1 -DNDIS_LEGACY_PROTOCOL=1
x86_64-w64-mingw32-dlltool -d "${OBJ}/ndis.def" -l "${OBJ}/libndis.a"
for f in "${LNT}"/drivers/network/ndisuio/*.c; do
    $CC -c "${FLAGS[@]}" "${DEFS[@]}" -U_NTSYSTEM_ -DNDIS60 "${INC[@]}" -I"$I/libernt/drivers/ndisuio" \
        -I"${LNT}/drivers/network/ndisuio" -o "${OBJ}/ndisuio_$(basename "$f").o" "$f"
done
$CC "${LDFLAGS[@]}" -o "${OUT}/ndisuio.sys" "${OBJ}"/ndisuio_*.o "${OBJ}/kcompat.o" -L"${OBJ}" -lndis -lntoskrnl -lhal -lgcc
echo "  ndisuio.sys"
library "${LNT}/drivers/ksfilter/ks" ks "${LNT}/drivers/ksfilter/ks/ks.spec" 0 -U_NTSYSTEM_ -DBUILDING_KS -D_COMDDK_
CXX=x86_64-w64-mingw32-g++
if ! command -v "$CXX" >/dev/null; then
    echo "  ! $CXX missing (g++-mingw-w64): portcls.sys and drmk.sys not built"
else
    CXXFLAGS=("${FLAGS[@]}" -nostdinc++ -fno-exceptions -fno-rtti -fno-aligned-new -fno-sized-deallocation -fpermissive)
    CXXDEFS=()
    for d in "${DEFS[@]}"; do [[ "$d" == -D_NTSYSTEM_ ]] || CXXDEFS+=("$d"); done
    LIBLD=("${LDFLAGS[@]/--entry,DriverEntry/--entry,0}")
    DRM="${LNT}/drivers/wdm/audio/drm/drmk"
    $CXX -c "${CXXFLAGS[@]}" "${CXXDEFS[@]}" -DBUILDING_DRMK "${INC[@]}" -o "${OBJ}/drmk.o" "${DRM}/stubs.cpp"
    def_from_spec "${DRM}/drmk.spec" drmk.sys > "${OBJ}/drmk.def"
    $CXX "${LIBLD[@]}" -o "${OUT}/drmk.sys" "${OBJ}/drmk.o" "${OBJ}/drmk.def" -lntoskrnl -lgcc
    echo "  drmk.sys"
    x86_64-w64-mingw32-dlltool -d "${OBJ}/drmk.def" -l "${OBJ}/libdrmk.a"
    x86_64-w64-mingw32-dlltool -d "${OBJ}/ks.def" -l "${OBJ}/libks.a"
    PC="${LNT}/drivers/wdm/audio/backpln/portcls"
    for f in "$PC"/*.cpp; do
        extra=()
        # kcom.h defines the pool new/delete inline; miniport.cpp has the real ones.
        [[ "$(basename "$f")" == miniport.cpp ]] && extra=(-D_NEW_DELETE_OPERATORS_)
        $CXX -c "${CXXFLAGS[@]}" "${CXXDEFS[@]}" "${extra[@]}" "${INC[@]}" -I"$PC" -o "${OBJ}/portcls_$(basename "$f").o" "$f"
    done
    def_from_spec "${PC}/portcls.spec" portcls.sys > "${OBJ}/portcls.def"
    $CXX "${LIBLD[@]}" -o "${OUT}/portcls.sys" "${OBJ}"/portcls_*.o "${OBJ}/kcompat.o" "${OBJ}/portcls.def" \
        -L"${OBJ}" -lks -ldrmk -lntoskrnl -lhal -lgcc
    echo "  portcls.sys"
fi
cp "${ROOT_DIR}"/os-builder/windows-drivers/*.inf "${OUT}/"
ls -la "${OUT}"
