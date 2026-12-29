#!/usr/bin/env bash
# The common arm64 kernel as the TB323FU starts it → build/boards/tb323fu/Image.gz.
# Its bootloader is locked to boot_a and hands over a device tree of Android's kernel, so the
# Image carries the tablet's own tree, the command line and an initial system with the modules.
# The same sources, options and modules as for every other board: only these are linked in.
# Run after build-kernel.sh. TB323FU_FIRMWARE: a root with lib/firmware of the tablet (GPU, touch).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${HERE}/../../../.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
. "${ROOT_DIR}/os-builder/lib.sh"
SRC="${KERNEL_SRC:-${BUILD_DIR}/linux-arm64}"
KOUT="${KERNEL_OUT:-${BUILD_DIR}/linux-arm64-out}"
MODS="${KERNEL_MODULES:-${BUILD_DIR}/kernel-modules}"
EXTRA="${KERNEL_EXTRA:-${BUILD_DIR}/modules}"
STAGE="${ARM64_STAGE:-$(readlink -f "${BUILD_DIR}")/arm64/runtime-stage}"
FW="${TB323FU_FIRMWARE:?a root with lib/firmware of the tablet}"
OUT="${BUILD_DIR}/boards/tb323fu"
DEV="${ROOT_DIR}/os-builder/devices/tb323fu"
export ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu-
CMDLINE="icc-rpmh.qos_disable=1 icc_rpmh.qos_disable=1 fw_devlink.sync_state=timeout cma=256M fbcon=font:TER16x32 panic=10 oops=panic \
console=tty1 keep_bootcon baldur.end=hold consoleblank=120 mem_sleep_default=s2idle cpuidle_psci_domain.allow_cluster_off=0 \
msm.dpu_use_virtual_planes=0 msm.idle_refresh_policy=2 favoros.installed=name:userdata"
# Needed before the tablet's root is there; the rest is loaded from it.
FIRMWARE=(qcom/gen80200_sqe.fw qcom/gen80200_gmu.bin qcom/gen80200_aqe.fw qcom/kaanapali/Lenovo/baldur/gen80200_zap.mbn
          novatek/novatek_ts_fw.bin)
EARLY=(qcom_pil_info qcom_common qcom_sysmon qcom_q6v5 qcom_q6v5_pas nt36536_hostdl)

REL="$(make -s -C "${SRC}" O="${KOUT}" LOCALVERSION= kernelrelease)"
[[ -s "${MODS}/lib/modules/${REL}/modules.dep" ]] || { echo "no modules of ${REL} in ${MODS}: run build-kernel.sh" >&2; exit 1; }
for m in "${EARLY[@]}"; do
    grep -qE "(^|/)${m}\.ko:" "${MODS}/lib/modules/${REL}/modules.dep" || { echo "${m}.ko is not among the modules" >&2; exit 1; }
done

ST="$(mktemp -d "${BUILD_DIR}/tb323fu-boot.XXXXXX")"
cp "${KOUT}/.config" "${ST}/config.common"
trap 'cp "${ST}/config.common" "${KOUT}/.config"; rm -rf "${ST}"' EXIT
empty_case_dir "${ST}/modules"
cp -a "${MODS}/lib/modules/${REL}/." "${ST}/modules/"
rm -f "${ST}/modules/"{build,source}
# Cards for PCI Express slots, which the tablet has none of. The bootloader unpacks the kernel into memory
# of a size nobody has published: 80 MiB in memory is what is known to start.
rm -rf "${ST}/modules/kernel/drivers/gpu/drm/"{amd,radeon,nouveau,xe,i915} "${ST}/modules/kernel/drivers/net/ethernet"
mkdir -p "${ST}/modules/extra"
cp "${EXTRA}"/*.ko "${ST}/modules/extra/"
mkdir -p "${ST}/tree/lib/modules"
ln -s "${ST}/modules" "${ST}/tree/lib/modules/${REL}"
depmod -b "${ST}/tree" "${REL}"
# Only the early ones and what they need: the system brings all the others with it (favor-init hands
# over to it from Favor Boot), and boot_a needs the room for Favor Boot.
need() { local m; for m in "$@"; do grep -E "(^|/)${m}\.ko:" "${ST}/modules/modules.dep" | head -1; done; }
mapfile -t KEEP < <(need "${EARLY[@]}" | tr ' ' '\n' | sed 's/:$//' | grep . | sort -u)
mkdir -p "${ST}/early"
for k in "${KEEP[@]}"; do install -Dm 0644 "${ST}/modules/$k" "${ST}/early/$k"; done
rm -f "${ST}/tree/lib/modules/${REL}"; ln -s "${ST}/early" "${ST}/tree/lib/modules/${REL}"
depmod -b "${ST}/tree" "${REL}"

"${CROSS_COMPILE}gcc" -static -O2 -o "${ST}/keyhold" "${DEV}/src/keyhold.c"
make -s -C "${SRC}" O="${KOUT}" LOCALVERSION= INSTALL_HDR_PATH="${ST}/uapi" headers_install > /dev/null
"${CROSS_COMPILE}gcc" -static -O2 -I"${ST}/uapi/include" -o "${ST}/gpu-probe" "${HERE}/initramfs/gpu-probe.c"
cc -O2 -o "${ST}/gen_init_cpio" "${SRC}/usr/gen_init_cpio.c"
{
    for d in /bin /dev /proc /sys /sys/fs /sys/fs/pstore /lib /lib/modules "/lib/modules/${REL}"; do echo "dir $d 0755 0 0"; done
    echo "nod /dev/console 0600 0 0 c 5 1"
    echo "file /init ${HERE}/initramfs/init 0755 0 0"
    echo "file /bin/busybox ${STAGE}/usr/bin/busybox 0755 0 0"
    echo "file /bin/back-to-android ${DEV}/android/back-to-android 0755 0 0"
    echo "file /bin/keyhold ${ST}/keyhold 0755 0 0"
    echo "file /bin/gpu-probe ${ST}/gpu-probe 0755 0 0"
    (cd "${ST}/early" && find . -mindepth 1 -type d | sed "s|^\.|dir /lib/modules/${REL}|; s|\$| 0755 0 0|")
    (cd "${ST}/early" && find . -type f | sed "s|^\./\(.*\)|file /lib/modules/${REL}/\1 ${ST}/early/\1 0644 0 0|")
    printf '%s\n' "${FIRMWARE[@]}" | while read -r f; do
        d="$(dirname "$f")"; while [[ "$d" != . ]]; do echo "$d"; d="$(dirname "$d")"; done
    done | sort -u | sed 's|.*|dir /lib/firmware/& 0755 0 0|' | sed '1i dir /lib/firmware 0755 0 0'
    for f in "${FIRMWARE[@]}"; do
        [[ -f "${FW}/lib/firmware/$f" ]] || { echo "no $f in ${FW}" >&2; exit 1; }
        echo "file /lib/firmware/$f ${FW}/lib/firmware/$f 0644 0 0"
    done
    for f in regulatory.db regulatory.db.p7s; do echo "file /lib/firmware/$f ${STAGE}/lib/firmware/$f 0644 0 0"; done
} > "${ST}/initramfs.list"
"${ST}/gen_init_cpio" "${ST}/initramfs.list" | gzip -9n > "${ST}/initramfs.cpio.gz"

"${SRC}/scripts/config" --file "${KOUT}/.config" --enable ARM64_BUILTIN_FDT \
    --set-str ARM64_BUILTIN_FDT_NAME qcom/kaanapali-lenovo-baldur-display.dtb \
    --enable BOOT_MARKS --enable CMDLINE_FORCE --disable CMDLINE_FROM_BOOTLOADER --set-str CMDLINE "${CMDLINE}" \
    --set-str INITRAMFS_SOURCE "${ST}/initramfs.cpio.gz"
make -s -C "${SRC}" O="${KOUT}" LOCALVERSION= olddefconfig
# Whatever else followed these options would not fit the modules, made with the common ones.
CHANGED="$(diff <(grep '^CONFIG_' "${ST}/config.common" | sort) <(grep '^CONFIG_' "${KOUT}/.config" | sort) | sed -n 's/^[<>] CONFIG_\([A-Z0-9_]*\)=.*/\1/p' | sort -u |
    grep -vE '^(ARM64_BUILTIN_FDT(_NAME|_OTHER_NAME|_OTHER_WORD)?|BOOT_MARKS(_.*)?|CMDLINE(_.*)?|INITRAMFS_.*)$' || true)"
[[ -z "${CHANGED}" ]] || { echo "these options changed too: ${CHANGED//$'\n'/ }" >&2; exit 1; }
make -C "${SRC}" O="${KOUT}" LOCALVERSION= -j"$(nproc)" dtbs Image > "${ST}/make.log" 2>&1 || { tail -30 "${ST}/make.log" >&2; exit 1; }
mkdir -p "${OUT}"
MEMORY="$(od -An -tu8 -j16 -N8 "${KOUT}/arch/arm64/boot/Image" | tr -d ' ')"
(( MEMORY <= 80 << 20 )) || { echo "the kernel takes $((MEMORY >> 20)) MiB in memory, more than has been started on a TB323FU" >&2; exit 1; }
gzip -9nc "${KOUT}/arch/arm64/boot/Image" > "${OUT}/Image.gz"
ls -lh "${OUT}/Image.gz"; sha256sum "${OUT}/Image.gz"
