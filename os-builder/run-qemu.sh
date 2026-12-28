#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"

KERNEL="${KERNEL:-${BUILD_DIR}/vmlinuz-favoros}"
INITRAMFS="${INITRAMFS:-${BUILD_DIR}/favor-initramfs.cpio.gz}"
ROOTFS="${ROOTFS:-${BUILD_DIR}/favor-rootfs.sqsh}"
DRIVE_C="${DRIVE_C:-${BUILD_DIR}/drive_c.img}"
HEADLESS="${FAVOR_HEADLESS:-0}"
INSTALLER_MODE="${FAVOR_INSTALLER:-0}"
BOOT_RAID="${FAVOR_BOOT_RAID:-0}"

if [[ ! -f "${INITRAMFS}" || ! -f "${ROOTFS}" || ! -f "${DRIVE_C}" ]]; then
    echo "Missing initramfs, favor-rootfs.sqsh, or drive_c.img — run os-builder/build-image.sh first."
    exit 1
fi

if [[ ! -f "${KERNEL}" ]]; then
    echo "Missing kernel image at ${KERNEL}."
    echo "Run os-builder/fetch-and-build-kernel.sh or pass KERNEL=/path/to/bzImage."
    exit 1
fi

KVM_FLAGS=()
if [[ -r /dev/kvm && -w /dev/kvm ]]; then
    KVM_FLAGS=(-enable-kvm -cpu host)
else
    KVM_FLAGS=(-cpu max)
fi

DISPLAY_FLAGS=(-display gtk,gl=off -serial stdio)
if [[ "${HEADLESS}" == "1" ]]; then
    DISPLAY_FLAGS=(-display none -serial stdio)
fi

EXTRA_DRIVES=()
CMDLINE="console=ttyS0 quiet loglevel=3 rdinit=/init"

if [[ "${BOOT_RAID}" == "1" ]]; then
    # Boot directly from previously installed 2x NVMe RAID 0 array (no Live media attached!)
    NV0="${BUILD_DIR}/nvme0.img"
    NV1="${BUILD_DIR}/nvme1.img"
    EXTRA_DRIVES=(
        -drive "file=${NV0},format=raw,if=none,id=nv0"
        -device "nvme,drive=nv0,serial=FAVOR_NVME_0"
        -drive "file=${NV1},format=raw,if=none,id=nv1"
        -device "nvme,drive=nv1,serial=FAVOR_NVME_1"
    )
    CMDLINE="console=ttyS0 quiet loglevel=3 rdinit=/init favoros.installed=/dev/md0"
    echo "Booting INSTALLED FavorOS from 2x NVMe RAID 0 (/dev/md0)..."
elif [[ "${INSTALLER_MODE}" == "1" ]]; then
    NV0="${BUILD_DIR}/nvme0.img"
    NV1="${BUILD_DIR}/nvme1.img"
    [[ -f "${NV0}" ]] || truncate -s 4G "${NV0}"
    [[ -f "${NV1}" ]] || truncate -s 4G "${NV1}"
    EXTRA_DRIVES=(
        -drive "file=${ROOTFS},format=raw,if=virtio,readonly=on"
        -drive "file=${NV0},format=raw,if=none,id=nv0"
        -device "nvme,drive=nv0,serial=FAVOR_NVME_0"
        -drive "file=${NV1},format=raw,if=none,id=nv1"
        -device "nvme,drive=nv1,serial=FAVOR_NVME_1"
    )
    CMDLINE="console=ttyS0 quiet loglevel=3 rdinit=/init favoros.installer=1"
    echo "Booting FavorOS v0.5 Live Installer with 2x 4GB Virtual NVMe SSDs..."
else
    EXTRA_DRIVES=(
        -drive "file=${ROOTFS},format=raw,if=virtio,readonly=on"
        -drive "file=${DRIVE_C},format=raw,if=virtio"
    )
    echo "Booting FavorOS v0.5 Live Desktop in QEMU/KVM..."
fi

echo "  Kernel    : ${KERNEL} (Linux 7.3.8 + NVMe + RAID 0/1/5/10 + NTSYNC)"
echo "  Initramfs : ${INITRAMFS}"
echo

exec qemu-system-x86_64 \
    "${KVM_FLAGS[@]}" \
    -m 2048 \
    -smp 4 \
    -kernel "${KERNEL}" \
    -initrd "${INITRAMFS}" \
    "${EXTRA_DRIVES[@]}" \
    -device virtio-vga,xres=1280,yres=800 \
    -device virtio-keyboard-pci \
    -device virtio-tablet-pci \
    -netdev user,id=net0 \
    -device virtio-net-pci,netdev=net0 \
    -device ich9-intel-hda \
    -device hda-duplex \
    -append "${CMDLINE}" \
    "${DISPLAY_FLAGS[@]}"
