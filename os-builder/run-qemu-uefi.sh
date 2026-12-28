#!/usr/bin/env bash
set -euo pipefail

# Boots FavorOS via REAL UEFI firmware (QEMU + OVMF) — NO -kernel / -initrd flags!
# Identical boot flow to flashing favoros-0.5-x86_64.iso onto a USB flash drive on a real PC.
#   Default         : Boot from Live USB/ISO with 2x 4GB virtual NVMe SSDs (ready for RAID 0!)
#   FAVOR_BOOT_RAID=1 : Unplug Live USB/ISO and cold-boot via UEFI directly from 2x NVMe RAID 0!

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
ISO="${BUILD_DIR}/favoros-0.5-x86_64.iso"
NV0="${BUILD_DIR}/nvme0.img"
NV1="${BUILD_DIR}/nvme1.img"
OVMF_CODE="/usr/share/OVMF/OVMF_CODE_4M.fd"
OVMF_VARS_SRC="/usr/share/OVMF/OVMF_VARS_4M.fd"
OVMF_VARS="${BUILD_DIR}/ovmf_vars.fd"
HEADLESS="${FAVOR_HEADLESS:-0}"
BOOT_RAID="${FAVOR_BOOT_RAID:-0}"

if [[ ! -f "${OVMF_CODE}" ]]; then
    echo "OVMF UEFI firmware not found at ${OVMF_CODE}."
    exit 1
fi
if [[ ! -f "${OVMF_VARS}" ]]; then
    if [[ -f "${OVMF_VARS_SRC}" ]]; then
        cp "${OVMF_VARS_SRC}" "${OVMF_VARS}"
    else
        truncate -s 4M "${OVMF_VARS}"
    fi
fi

[[ -f "${NV0}" ]] || truncate -s 4G "${NV0}"
[[ -f "${NV1}" ]] || truncate -s 4G "${NV1}"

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

MEDIA_ARGS=()
if [[ "${BOOT_RAID}" == "1" ]]; then
    echo "Booting INSTALLED FavorOS via OVMF UEFI directly from 2x NVMe RAID 0 (USB/ISO unplugged!)..."
else
    if [[ ! -f "${ISO}" ]]; then
        echo "Missing ${ISO} — run ./os-builder/build-iso.sh first."
        exit 1
    fi
    MEDIA_ARGS=(
        -device qemu-xhci,id=xhci
        -drive "if=none,id=usbstick,format=raw,readonly=on,file=${ISO}"
        -device "usb-storage,bus=xhci.0,drive=usbstick,bootindex=1"
    )
    echo "Booting FavorOS Live UEFI USB (${ISO}) via OVMF UEFI (2x 4GB NVMe attached)..."
fi

exec qemu-system-x86_64 \
    "${KVM_FLAGS[@]}" \
    -machine q35 \
    -m 2048 -smp 4 \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -drive "if=pflash,format=raw,file=${OVMF_VARS}" \
    "${MEDIA_ARGS[@]}" \
    -drive "file=${NV0},format=raw,if=none,id=nv0" \
    -device "nvme,drive=nv0,serial=FAVOR_NVME_0" \
    -drive "file=${NV1},format=raw,if=none,id=nv1" \
    -device "nvme,drive=nv1,serial=FAVOR_NVME_1" \
    -device virtio-vga,xres=1280,yres=800 \
    -device virtio-keyboard-pci \
    -device virtio-tablet-pci \
    -netdev user,id=net0 \
    -device virtio-net-pci,netdev=net0 \
    -device ich9-intel-hda \
    -device hda-duplex \
    "${DISPLAY_FLAGS[@]}"
