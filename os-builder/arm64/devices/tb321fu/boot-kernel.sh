#!/usr/bin/env bash
# The common arm64 kernel as the TB321FU starts it → build/boards/tb321fu/Image.gz.
# Its boot loader passes the ramdisk and the device tree of Android whatever boot_a holds, so the Image
# carries the tablet's own trees (one for each make of the panel), the command line and a small initial
# system. The same sources, options and modules as for every other board: only these are linked in.
# Run after build-kernel.sh. TB321FU_GPU: a folder with qcom/gen70900_sqe.fw and qcom/gmu_gen70900.bin
# (Ubuntu's linux-firmware-qualcomm-graphics), TB321FU_FIRMWARE: as for pack.sh.
#   boot-kernel.sh [--trial FIRST.cpio.gz RESCUE.sqsh]
# --trial puts the first stage and Favor Boot inside, → build/boards/tb321fu/Image-trial.gz: such a kernel
# starts from a cable (fastboot boot) with nothing written.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${HERE}/../../../.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
SRC="${KERNEL_SRC:-${BUILD_DIR}/linux-arm64}"
KOUT="${KERNEL_OUT:-${BUILD_DIR}/linux-arm64-out}"
STAGE="${ARM64_STAGE:-$(readlink -f "${BUILD_DIR}")/arm64/runtime-stage}"
FW="${TB321FU_FIRMWARE:?the unpacked firmware-lenovo-tb321fu}/usr/lib/firmware"
GPU="${TB321FU_GPU:?a folder with qcom/gen70900_sqe.fw}"
OUT="${BOARD_OUT:-${BUILD_DIR}/boards/tb321fu}"
NAME=Image TRIAL=()
if [[ "${1:-}" == --trial ]]; then NAME=Image-trial; TRIAL=("$2" "$3"); fi
export ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu-
CMDLINE="fw_devlink.sync_state=timeout cma=256M fbcon=font:TER16x32 panic=10 oops=panic \
consoleblank=120 mem_sleep_default=s2idle favoros.installed=name:userdata"
# A start from the storage shows the logo alone: the text goes to the second console, which nobody sees. The
# first one stays on the screen, empty: it switches the panel on at once, and the touch driver waits for that
# (with fbcon=vc:2-6, as on a PC, the tablet restarted by itself). A trial start keeps the text, for a photo.
if (( ${#TRIAL[@]} )); then CMDLINE+=" console=tty1 keep_bootcon"
else CMDLINE+=" console=tty2 quiet loglevel=0 rd.udev.log_level=0 vt.global_cursor_default=0 udev.log_priority=3"; fi
# TRIAL_SYSTEM=SHA256 with --trial: the whole system comes over the cable into memory (../../trial-push.py);
# it is not the installed one, which tells the boot loader in the partition table that its slot starts.
if (( ${#TRIAL[@]} )) && [[ -n "${TRIAL_SYSTEM:-}" ]]; then CMDLINE="${CMDLINE/favoros.installed=name:userdata/favoros.trial=usb:${TRIAL_SYSTEM}}"; fi
# Needed before the tablet's root is there: the graphics are built in.
FIRMWARE=("${GPU}:qcom/gen70900_sqe.fw" "${GPU}:qcom/gmu_gen70900.bin" "${FW}:qcom/sm8650/lenovo/tb321fu/gen70900_zap.mbn")

ST="$(mktemp -d "${BUILD_DIR}/tb321fu-boot.XXXXXX")"
cp "${KOUT}/.config" "${ST}/config.common"
trap 'cp "${ST}/config.common" "${KOUT}/.config"; rm -rf "${ST}"' EXIT
cc -O2 -o "${ST}/gen_init_cpio" "${SRC}/usr/gen_init_cpio.c"
{
    for d in /bin /dev /proc /sys /lib /lib/firmware; do echo "dir $d 0755 0 0"; done
    echo "nod /dev/console 0600 0 0 c 5 1"
    echo "file /init ${HERE}/initramfs/init 0755 0 0"
    echo "file /bin/busybox ${STAGE}/usr/bin/busybox 0755 0 0"
    for f in "${FIRMWARE[@]}"; do d="$(dirname "${f#*:}")"; while [[ "$d" != . ]]; do echo "$d"; d="$(dirname "$d")"; done; done |
        sort -u | sed 's|.*|dir /lib/firmware/& 0755 0 0|'
    for f in "${FIRMWARE[@]}"; do
        [[ -f "${f%%:*}/${f#*:}" ]] || { echo "no ${f#*:} in ${f%%:*}" >&2; exit 1; }
        echo "file /lib/firmware/${f#*:} ${f%%:*}/${f#*:} 0644 0 0"
    done
    for f in regulatory.db regulatory.db.p7s; do echo "file /lib/firmware/$f ${STAGE}/lib/firmware/$f 0644 0 0"; done
    if (( ${#TRIAL[@]} )); then
        echo "dir /favor 0755 0 0"
        echo "file /favor/first.cpio.gz ${TRIAL[0]} 0644 0 0"
        echo "file /favor/rescue.sqsh ${TRIAL[1]} 0644 0 0"
    fi
} > "${ST}/initramfs.list"
"${ST}/gen_init_cpio" "${ST}/initramfs.list" | gzip -9n > "${ST}/initramfs.cpio.gz"

# The other tree is taken when the boot loader names the BOE panel in its own command line.
"${SRC}/scripts/config" --file "${KOUT}/.config" --enable ARM64_BUILTIN_FDT \
    --set-str ARM64_BUILTIN_FDT_NAME qcom/sm8650-lenovo-tb321fu.dtb \
    --set-str ARM64_BUILTIN_FDT_OTHER_NAME qcom/sm8650-lenovo-tb321fu-boe.dtb --set-str ARM64_BUILTIN_FDT_OTHER_WORD _boe_ \
    --enable CMDLINE_FORCE --disable CMDLINE_FROM_BOOTLOADER --set-str CMDLINE "${CMDLINE}" \
    --set-str INITRAMFS_SOURCE "${ST}/initramfs.cpio.gz"
make -s -C "${SRC}" O="${KOUT}" LOCALVERSION= olddefconfig
# Whatever else followed these options would not fit the modules, made with the common ones.
CHANGED="$(diff <(grep '^CONFIG_' "${ST}/config.common" | sort) <(grep '^CONFIG_' "${KOUT}/.config" | sort) | sed -n 's/^[<>] CONFIG_\([A-Z0-9_]*\)=.*/\1/p' | sort -u |
    grep -vE '^(ARM64_BUILTIN_FDT(_NAME|_OTHER_NAME|_OTHER_WORD)?|CMDLINE(_.*)?|INITRAMFS_.*)$' || true)"
[[ -z "${CHANGED}" ]] || { echo "these options changed too: ${CHANGED//$'\n'/ }" >&2; exit 1; }
make -C "${SRC}" O="${KOUT}" LOCALVERSION= -j"$(nproc)" dtbs Image > "${ST}/make.log" 2>&1 || { tail -30 "${ST}/make.log" >&2; exit 1; }
mkdir -p "${OUT}"
gzip -9nc "${KOUT}/arch/arm64/boot/Image" > "${OUT}/${NAME}.gz"
ls -lh "${OUT}/${NAME}.gz"; sha256sum "${OUT}/${NAME}.gz"
