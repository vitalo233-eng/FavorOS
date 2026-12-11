#!/usr/bin/env bash
set -euo pipefail

# The standard set of Windows drivers for USB devices in Windows mode (task 58.5): what Windows
# itself brings for devices without a manufacturer driver. Built with MinGW from LiberNT:
#   winusb.sys   generic driver (WinUSB devices; programs talk to it through winusb.dll,
#                Wine patch 0005)
#   usbccgp.sys  composite devices: splits a device into its functions (USB\COMPOSITE)
#   hidusb.sys   HID minidriver under Wine's hidclass.sys (keyboards, mice, gamepads...)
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
if [[ ! -d "${LNT}/drivers/usb/winusb" ]]; then
    [[ -d "${LNT}/.git" ]] || git clone -q --filter=blob:none --no-checkout https://github.com/LiberNT/LiberNT.git "${LNT}"
    git -C "${LNT}" sparse-checkout set sdk/include sdk/lib/drivers sdk/lib/pseh sdk/tools/hpp \
        drivers/usb/winusb drivers/usb/usbccgp drivers/hid/hidusb dll/win32/winusb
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
     -I"${LNT}/sdk/lib/pseh/include" -I"$I/ndk" -I"$I/libernt")
DEFS=(-D_AMD64_ -D_M_AMD64 -D_WIN64 -DWIN32 -D_WINDOWS -D_NTDRIVER_ -D_KERNEL_MODE -DNTDDI_VERSION=0x0A00000C
      -D_WIN32_WINNT=0x0A00 -DWINVER=0x0A00 -D__REACTOS__ -DUNICODE -D_UNICODE -D_NTSYSTEM_
      -DMANUALLY_INITIATED_CRASH=0xE2)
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
cp "${ROOT_DIR}"/os-builder/windows-drivers/*.inf "${OUT}/"
ls -la "${OUT}"
