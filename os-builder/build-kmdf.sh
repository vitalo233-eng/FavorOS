#!/usr/bin/env bash
set -euo pipefail

# Kernel-Mode Driver Framework for Windows drivers of USB devices in FavorOS's Wine:
# wdfldr.sys (KMDF loader, LiberNT) and wdf01000.sys (Microsoft's open-source WDF, MIT, as LiberNT
# builds it), compiled with MinGW against LiberNT's own DDK headers. Output in build/kmdf/,
# installed by build-image.sh into Wine's system32\drivers.
#
# Needs (once, on the build PC): sudo apt install gcc-mingw-w64 g++-mingw-w64

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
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
if [[ ! -d "${LNT}/sdk/lib/drivers/wdf" || ! -d "${LNT}/drivers/usb/wpdmtp" || ! -d "${LNT}/drivers/bluetooth/bthusb" || ! -d "${LNT}/sdk/lib/drivers/rtkbtfw" ]]; then
    [[ -d "${LNT}/.git" ]] || git clone -q --filter=blob:none --no-checkout https://github.com/LiberNT/LiberNT.git "${LNT}"
    git -C "${LNT}" sparse-checkout set sdk/include sdk/lib/drivers/wdf sdk/lib/drivers/aux_klib \
        sdk/lib/drivers/usbdex sdk/lib/drivers/wdmsec sdk/lib/drivers/rtkbtfw sdk/lib/pseh \
        sdk/tools/hpp drivers/usb/wpdmtp drivers/bluetooth/bthusb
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
for m in bugcodes ntiologc; do
    "$WMC" -U -H "${GEN}/mc/$m.h" -o "${GEN}/mc/$m.rc" "${LNT}/sdk/include/libernt/mc/$m.mc"
    sed -i "s/__WMCGENERATED_H/__WMCGENERATED_${m}_H/g" "${GEN}/mc/$m.h"
done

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
    x86_64-w64-mingw32-dlltool -d "${OBJ}/wdfldr.def" -l "${OBJ}/libwdfldr.a"
    for f in "${LNT}/sdk/lib/drivers/usbdex"/*.c; do
        $CC -c "${FLAGS[@]}" "${DEFS[@]}" "${INC[@]}" -o "${OBJ}/usbdex_$(basename "$f").o" "$f"
    done
    $CC -c "${FLAGS[@]}" "${DEFS[@]}" -U_NTSYSTEM_ "${INC[@]}" -o "${OBJ}/wdmsec.o" "${LNT}/sdk/lib/drivers/wdmsec/wdmsec.c"
    $CC -c "${FLAGS[@]}" "${DEFS[@]}" -DUSE_DUMMY_PSEH "${INC[@]}" -o "${OBJ}/pseh_dummy.o" "${LNT}/sdk/lib/pseh/dummy.c"

    WDF_INC=(
        -I"$W"
        -I"$W/wdfldr"
        -I"$W/shared/inc/primitives/common"
        -I"$W/shared/inc/primitives/km"
        -I"$W/shared/inc/private/common"
        -I"$W/shared/inc/private/km"
        -I"$W/kmdf/inc/private"
        -I"$W/shared/object"
        -I"$W/shared/support"
        -I"$W/shared/core"
        -I"$W/shared/irphandlers"
        -I"$W/shared/irphandlers/pnp"
        -I"$W/shared/irphandlers/pnp/km"
        -I"$W/shared/targets/usb"
        "${INC[@]}"
    )
    WDF_DEFS=(
        -DFX_CORE_MODE=1 -DFX_CORE_KERNEL_MODE=1 -DWDF_EVERYTHING_ALWAYS_AVAILABLE
        -D__WDF_MAJOR_VERSION=1 -D__WDF_MINOR_VERSION=33 -D__WDF_BUILD_NUMBER=22000
        -D__WDF_MAJOR_VERSION_STRING=01 -D__WDF_MINOR_VERSION_STRING=33
        -DNO_KERNEL_LIST_ENTRY_CHECKS -DUSE_DUMMY_PSEH
    )
    for d in "${DEFS[@]}"; do [[ "$d" == -D_NTSYSTEM_ ]] || WDF_DEFS+=("$d"); done
    CXXFLAGS=("${FLAGS[@]}" -nostdinc++ -fno-exceptions -fno-rtti -fno-aligned-new -fno-sized-deallocation
              -fpermissive -Wno-reorder -Wno-invalid-offsetof -Wno-mismatched-new-delete -Wno-multichar)

    # Extract deduplicated source list from LiberNT's CMakeLists.txt
    mapfile -t WDF_SRCS < <(awk '
        /^list\(APPEND SOURCE_(SHARED|KM)/ { in_list=1; next }
        in_list && /^\s*\)/ { in_list=0; next }
        in_list {
            sub(/#.*/, "")
            gsub(/^[ \t]+|[ \t]+$/, "")
            if ($0 != "" && !seen[$0]++) print $0
        }
    ' "$W/CMakeLists.txt")

    WDF_OBJS=()
    for rel in "${WDF_SRCS[@]}"; do
        src="$W/$rel"
        obj="${OBJ}/wdf_$(echo "$rel" | tr '/.' '__').o"
        WDF_OBJS+=("$obj")
    done

    # Compile in parallel (max 3 jobs at lowest CPU/IO priority)
    export CC CXX W OBJ
    compile_one() {
        local rel="$1"
        local src="$W/$rel"
        local obj="${OBJ}/wdf_$(echo "$rel" | tr '/.' '__').o"
        if [[ "$rel" == *.c ]]; then
            nice -n 19 ionice -c3 "$CC" -c "${FLAGS[@]}" "${WDF_DEFS[@]}" -I"$(dirname "$src")" "${WDF_INC[@]}" -o "$obj" "$src"
        else
            nice -n 19 ionice -c3 "$CXX" -c "${CXXFLAGS[@]}" "${WDF_DEFS[@]}" -I"$(dirname "$src")" "${WDF_INC[@]}" -o "$obj" "$src"
        fi
    }
    JOBS=3
    pids=()
    for rel in "${WDF_SRCS[@]}"; do
        compile_one "$rel" &
        pids+=($!)
        if (( ${#pids[@]} >= JOBS )); then
            wait "${pids[0]}"
            pids=("${pids[@]:1}")
        fi
    done
    for pid in "${pids[@]}"; do wait "$pid"; done

    cat > "${OBJ}/ntoskrnl_extra.def" <<'EOF'
LIBRARY ntoskrnl.exe
EXPORTS
IoCreateDeviceSecure
PoFxActivateComponent
PoFxCompleteDevicePowerNotRequired
PoFxCompleteIdleCondition
PoFxCompleteIdleState
PoFxIdleComponent
PoFxRegisterDevice
PoFxReportDevicePoweredOn
PoFxSetDeviceIdleTimeout
PoFxStartDevicePowerManagement
PoFxUnregisterDevice
EOF
    x86_64-w64-mingw32-dlltool -d "${OBJ}/ntoskrnl_extra.def" -l "${OBJ}/libntoskrnl_extra.a"

    $CXX "${LDFLAGS[@]}" -Wl,--entry,DriverEntry -o "${OUT}/wdf01000.sys" \
        "${WDF_OBJS[@]}" "${OBJ}"/aux_*.o "${OBJ}"/usbdex_*.o "${OBJ}/wdmsec.o" "${OBJ}/pseh_dummy.o" "${OBJ}/kcompat.o" \
        -L"${OBJ}" -lwdfldr -lntoskrnl_extra -lntoskrnl -lhal -lgcc
    echo "  wdf01000.sys"

    # KMDF 1.33 client stub (wdfdriverentry) + MTP (wpdmtp.sys) and USB Bluetooth (bthusb.sys) drivers
    if [[ -d "${LNT}/drivers/usb/wpdmtp" || -d "${LNT}/drivers/bluetooth/bthusb" ]]; then
        for f in classbind.c inittypes.c wdfdriverentry.c; do
            $CC -c "${FLAGS[@]}" "${WDF_DEFS[@]}" \
                -DWDF_STUB -DWDF_STUB_VERSION=33 -D__WDF_MAJOR_VERSION=1 -D__WDF_MINOR_VERSION=33 -D__WDF_BUILD_NUMBER=0 \
                -I"$W/shared/inc/private/common" -I"$W/kmdf/inc/private" "${INC[@]}" \
                -o "${OBJ}/wdfentry_${f}.o" "$W/wdfdriverentry/$f"
        done
    fi
    if [[ -d "${LNT}/drivers/usb/wpdmtp" ]]; then
        for f in "${LNT}/drivers/usb/wpdmtp"/*.c; do
            $CC -c "${FLAGS[@]}" "${WDF_DEFS[@]}" "${INC[@]}" -I"${LNT}/drivers/usb/wpdmtp" \
                -o "${OBJ}/wpdmtp_$(basename "$f").o" "$f"
        done
        $CC "${LDFLAGS[@]}" -Wl,--entry,FxDriverEntry -o "${OUT}/wpdmtp.sys" \
            "${OBJ}"/wpdmtp_*.o "${OBJ}"/wdfentry_*.o "${OBJ}/pseh_dummy.o" "${OBJ}/kcompat.o" \
            -L"${OBJ}" -lwdfldr -lusbd -lntoskrnl_extra -lntoskrnl -lhal -lgcc
        echo "  wpdmtp.sys"
    fi
    if [[ -d "${LNT}/drivers/bluetooth/bthusb" && -d "${LNT}/sdk/lib/drivers/rtkbtfw" ]]; then
        $CC -c "${FLAGS[@]}" "${WDF_DEFS[@]}" "${INC[@]}" -I"${LNT}/sdk/lib/drivers/rtkbtfw" \
            -o "${OBJ}/rtkbtfw.o" "${LNT}/sdk/lib/drivers/rtkbtfw/rtkbtfw.c"
        for f in "${LNT}/drivers/bluetooth/bthusb"/*.c; do
            $CC -c "${FLAGS[@]}" "${WDF_DEFS[@]}" "${INC[@]}" \
                -I"${LNT}/drivers/bluetooth/bthusb" -I"${LNT}/sdk/lib/drivers/rtkbtfw" \
                -o "${OBJ}/bthusb_$(basename "$f").o" "$f"
        done
        $CC "${LDFLAGS[@]}" -Wl,--entry,FxDriverEntry -o "${OUT}/bthusb.sys" \
            "${OBJ}"/bthusb_*.o "${OBJ}/rtkbtfw.o" "${OBJ}"/wdfentry_*.o "${OBJ}/pseh_dummy.o" "${OBJ}/kcompat.o" \
            -L"${OBJ}" -lwdfldr -lusbd -lntoskrnl_extra -lntoskrnl -lhal -lgcc
        echo "  bthusb.sys"
    fi
fi
ls -la "${OUT}"
