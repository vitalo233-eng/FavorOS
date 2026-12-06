#!/usr/bin/env bash
set -euo pipefail

# Builds a real UEFI-bootable hybrid USB/ISO image (`build/wili-os-0.5-x86_64.iso`)
# ready to write directly onto a USB flash drive (`dd`, Rufus, BalenaEtcher, Ventoy)
# or boot in QEMU/KVM with OVMF UEFI firmware (no -kernel / -initrd flags needed!).

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
ISO_ROOT="${BUILD_DIR}/iso-root"
EFI_WORK="${BUILD_DIR}/efi-work"
EFI_BIN="${BUILD_DIR}/BOOTX64.EFI"
EFI_IMG="${BUILD_DIR}/efi.img"
ISO_VER="${WILI_VERSION:-0.5}"
OUT_ISO="${BUILD_DIR}/wili-os-${ISO_VER}-x86_64.iso"

KERNEL="${BUILD_DIR}/vmlinuz-winos"
INITRAMFS="${BUILD_DIR}/winos-initramfs.cpio.gz"
ROOTFS="${BUILD_DIR}/winos-rootfs.sqsh"

for f in "${KERNEL}" "${INITRAMFS}" "${ROOTFS}"; do
    if [[ ! -f "$f" ]]; then
        echo "Missing required artifact: $f"
        echo "Run ./os-builder/fetch-and-build-kernel.sh and ./os-builder/build-image.sh first."
        exit 1
    fi
done

echo "[1/4] Building standalone UEFI GRUB2 bootloader (BOOTX64.EFI)..."
rm -rf "${EFI_WORK}" "${ISO_ROOT}" "${EFI_IMG}" "${OUT_ISO}"
mkdir -p "${EFI_WORK}" "${ISO_ROOT}"/{EFI/BOOT,boot/grub,live}

cat > "${EFI_WORK}/embedded-grub.cfg" <<'EOF'
insmod part_gpt
insmod part_msdos
insmod fat
insmod iso9660
insmod test
insmod regexp
insmod search_fs_file
insmod search_label
insmod all_video
insmod linux

# 1. If booted directly from an installed WiLi OS NVMe/SATA EFI System Partition,
#    boot straight from that partition's /EFI/WiLiOS/grub.cfg (even if Live USB is still plugged in!)
if regexp --set=1:bootdev '^\(([^)]+)\)' "$cmdpath"; then
    if [ -f "($bootdev)/EFI/WiLiOS/grub.cfg" ]; then
        set root="$bootdev"
        configfile "($bootdev)/EFI/WiLiOS/grub.cfg"
    elif [ -f "($bootdev)/EFI/WinOS/grub.cfg" ]; then
        set root="$bootdev"
        configfile "($bootdev)/EFI/WinOS/grub.cfg"
    fi
fi

# 2. Otherwise, if booting from WiLi OS Live USB / CD-ROM / Ventoy, load its GRUB menu
if search --no-floppy --label --set=root WILIOS_LIVE; then
    configfile "($root)/boot/grub/grub.cfg"
elif search --no-floppy --label --set=root WINOS_LIVE; then
    configfile "($root)/boot/grub/grub.cfg"
elif search --no-floppy --file --set=root /live/winos-rootfs.sqsh; then
    configfile "($root)/boot/grub/grub.cfg"
elif search --no-floppy --file --set=root /EFI/WiLiOS/grub.cfg; then
    configfile "($root)/EFI/WiLiOS/grub.cfg"
elif search --no-floppy --file --set=root /EFI/WinOS/grub.cfg; then
    configfile "($root)/EFI/WinOS/grub.cfg"
else
    echo "WiLi OS bootloader: config not found (cmdpath=$cmdpath)"
    sleep 5
fi
EOF

grub-mkstandalone \
    --format=x86_64-efi \
    --output="${EFI_BIN}" \
    --locales="" \
    --fonts="" \
    "boot/grub/grub.cfg=${EFI_WORK}/embedded-grub.cfg"

echo "[2/4] Assembling UEFI Live USB/ISO tree (${ISO_ROOT})..."
cp "${EFI_BIN}"   "${ISO_ROOT}/EFI/BOOT/BOOTX64.EFI"
cp "${KERNEL}"    "${ISO_ROOT}/boot/vmlinuz-winos"
cp "${INITRAMFS}" "${ISO_ROOT}/boot/winos-initramfs.cpio.gz"
cp "${ROOTFS}"    "${ISO_ROOT}/live/winos-rootfs.sqsh"

cat > "${ISO_ROOT}/boot/grub/grub.cfg" <<'EOF'
set default=0
set timeout=3

set winos_iso_arg=""
if [ -n "$iso_path" ]; then
    set winos_iso_arg="winos.iso=$iso_path"
fi

menuentry "Install WiLi OS 0.5 (Graphical Installer + NVMe RAID)" {
    linux /boot/vmlinuz-winos console=ttyS0 console=tty0 vt.global_cursor_default=0 quiet loglevel=3 rdinit=/init winos.live=1 winos.installer=1 $winos_iso_arg
    initrd /boot/winos-initramfs.cpio.gz
}

menuentry "Try WiLi OS 0.5 Live Desktop (Linux 7.3.8 + Wine 10/DXVK)" {
    linux /boot/vmlinuz-winos console=ttyS0 console=tty0 vt.global_cursor_default=0 quiet loglevel=3 rdinit=/init winos.live=1 $winos_iso_arg
    initrd /boot/winos-initramfs.cpio.gz
}

menuentry "WiLi OS 0.5 Recovery Console" {
    linux /boot/vmlinuz-winos console=ttyS0 console=tty0 loglevel=4 rdinit=/init winos.live=1 winos.nogui $winos_iso_arg
    initrd /boot/winos-initramfs.cpio.gz
}
EOF

echo "[3/4] Creating FAT32 El Torito + GPT UEFI System Partition image (${EFI_IMG})..."
# 36 MiB spec-compliant FAT32 ESP (>= 65,525 clusters so every UEFI FatDxe motherboard accepts it!)
truncate -s 36M "${EFI_IMG}"
PATH="${PATH}:/sbin:/usr/sbin" mkfs.vfat -F 32 -n WILIOS_EFI "${EFI_IMG}" >/dev/null
mmd -i "${EFI_IMG}" ::/EFI ::/EFI/BOOT
mcopy -i "${EFI_IMG}" "${EFI_BIN}" ::/EFI/BOOT/BOOTX64.EFI

echo "[4/4] Packing hybrid GPT/UEFI USB+ISO image -> ${OUT_ISO}..."
xorriso -as mkisofs \
    -quiet \
    -R -J \
    -V "WILIOS_LIVE" \
    -o "${OUT_ISO}" \
    -append_partition 2 0xef "${EFI_IMG}" \
    -appended_part_as_gpt \
    -iso_mbr_part_type a2a0d0ebe5b9334487c068b6b72699c7 \
    -e --interval:appended_partition_2:all:: \
    -no-emul-boot \
    "${ISO_ROOT}"

echo
echo "=== Hybrid UEFI Live USB/ISO Build Complete ==="
ls -lh "${EFI_BIN}" "${OUT_ISO}"
echo "Write to USB flash drive (example): sudo dd if=${OUT_ISO} of=/dev/sdX bs=4M status=progress oflag=sync"
echo "Test UEFI boot in QEMU/OVMF:        ./os-builder/run-qemu-uefi.sh"
