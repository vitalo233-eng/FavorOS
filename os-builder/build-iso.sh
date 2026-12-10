#!/usr/bin/env bash
set -euo pipefail

# Builds a real UEFI-bootable hybrid USB/ISO image (`build/favoros-<version>-x86_64.iso`)
# ready to write directly onto a USB flash drive (`dd`, Rufus, BalenaEtcher, Ventoy)
# or boot in QEMU/KVM with OVMF UEFI firmware (no -kernel / -initrd flags needed!).

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
ISO_ROOT="${BUILD_DIR}/iso-root"
EFI_WORK="${BUILD_DIR}/efi-work"
EFI_BIN="${BUILD_DIR}/BOOTX64.EFI"
EFI_IMG="${BUILD_DIR}/efi.img"
[[ -f "${ROOT_DIR}/release.env" ]] && . <(grep -E '^FAVOR_VERSION=' "${ROOT_DIR}/release.env" | sed 's/^/: ${/; s/=/:=/; s/$/}/')
ISO_VER="${FAVOR_VERSION:-0.6.0}"
OUT_ISO="${BUILD_DIR}/favoros-${ISO_VER}-x86_64.iso"

KERNEL="${BUILD_DIR}/vmlinuz-favoros"
INITRAMFS="${BUILD_DIR}/favor-initramfs.cpio.gz"
ROOTFS="${BUILD_DIR}/favor-rootfs.sqsh"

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

# 1. If booted directly from an installed FavorOS NVMe/SATA EFI System Partition,
#    boot straight from that partition's /EFI/FavorOS/grub.cfg (even if Live USB is still plugged in!)
if regexp --set=1:bootdev '^\(([^)]+)\)' "$cmdpath"; then
    if [ -f "($bootdev)/EFI/FavorOS/grub.cfg" ]; then
        set root="$bootdev"
        configfile "($bootdev)/EFI/FavorOS/grub.cfg"
    elif [ -f "($bootdev)/EFI/WiLiOS/grub.cfg" ]; then
        # Installed before the FavorOS rename.
        set root="$bootdev"
        configfile "($bootdev)/EFI/WiLiOS/grub.cfg"
    elif [ -f "($bootdev)/EFI/WinOS/grub.cfg" ]; then
        set root="$bootdev"
        configfile "($bootdev)/EFI/WinOS/grub.cfg"
    fi
fi

# 2. Otherwise, if booting from FavorOS Live USB / CD-ROM / Ventoy, load its GRUB menu
if search --no-floppy --label --set=root FAVOROS_LIVE; then
    configfile "($root)/boot/grub/grub.cfg"
elif search --no-floppy --label --set=root WILIOS_LIVE; then
    configfile "($root)/boot/grub/grub.cfg"
elif search --no-floppy --file --set=root /live/favor-rootfs.sqsh; then
    configfile "($root)/boot/grub/grub.cfg"
elif search --no-floppy --file --set=root /EFI/FavorOS/grub.cfg; then
    configfile "($root)/EFI/FavorOS/grub.cfg"
elif search --no-floppy --file --set=root /EFI/WiLiOS/grub.cfg; then
    configfile "($root)/EFI/WiLiOS/grub.cfg"
else
    echo "FavorOS bootloader: config not found (cmdpath=$cmdpath)"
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
cp "${KERNEL}"    "${ISO_ROOT}/boot/vmlinuz-favoros"
cp "${INITRAMFS}" "${ISO_ROOT}/boot/favor-initramfs.cpio.gz"
cp "${ROOTFS}"    "${ISO_ROOT}/live/favor-rootfs.sqsh"

cat > "${ISO_ROOT}/boot/grub/grub.cfg" <<'EOF'
# console=tty0 goes last (it becomes /dev/console): laptops often have a ttyS0 with no wired UART,
# whose never-draining buffer blocks the first console write and hangs boot after «Booting».
# No visible menu: the live session starts with the installer (which also offers «Try FavorOS»).
# Hold Shift for the menu with the recovery console.
insmod all_video
insmod keystatus
set gfxpayload=keep
set default=0
set timeout_style=hidden
set timeout=0
if keystatus --shift; then
    set timeout_style=menu
    set timeout=-1
fi

set favor_iso_arg=""
if [ -n "$iso_path" ]; then
    set favor_iso_arg="favoros.iso=$iso_path"
fi

menuentry "FavorOS" {
    linux /boot/vmlinuz-favoros console=ttyS0 console=tty0 quiet loglevel=0 rd.udev.log_level=0 vt.global_cursor_default=0 fbcon=vc:2-6 udev.log_priority=3 rdinit=/init favoros.live=1 favoros.installer=1 $favor_iso_arg
    initrd /boot/favor-initramfs.cpio.gz
}

menuentry "FavorOS — Live (без установщика)" {
    linux /boot/vmlinuz-favoros console=ttyS0 console=tty0 quiet loglevel=0 vt.global_cursor_default=0 fbcon=vc:2-6 rdinit=/init favoros.live=1 $favor_iso_arg
    initrd /boot/favor-initramfs.cpio.gz
}

menuentry "FavorOS — восстановление" {
    linux /boot/vmlinuz-favoros console=ttyS0 console=tty0 loglevel=4 rdinit=/init favoros.live=1 favoros.nogui $favor_iso_arg
    initrd /boot/favor-initramfs.cpio.gz
}
EOF

echo "[3/4] Creating FAT32 El Torito + GPT UEFI System Partition image (${EFI_IMG})..."
# 36 MiB spec-compliant FAT32 ESP (>= 65,525 clusters so every UEFI FatDxe motherboard accepts it!)
truncate -s 36M "${EFI_IMG}"
PATH="${PATH}:/sbin:/usr/sbin" mkfs.vfat -F 32 -n FAVOROS_EFI "${EFI_IMG}" >/dev/null
mmd -i "${EFI_IMG}" ::/EFI ::/EFI/BOOT
mcopy -i "${EFI_IMG}" "${EFI_BIN}" ::/EFI/BOOT/BOOTX64.EFI

# Separate small El Torito image for CD/DVD boot (VMware, VirtualBox, real optical drives).
# The El Torito load size is a 16-bit count of 512-byte sectors (< 32 MiB): for the 36 MiB ESP
# above xorriso records 0, and firmwares that honour the field (VMware EFI) report «No Media».
# The GPT partition used for USB boot keeps the large FAT32 ESP.
ELTORITO_IMG="${ISO_ROOT}/boot/efiboot.img"
ELTORITO_KB=$(( $(stat -c %s "${EFI_BIN}") / 1024 + 1024 ))
PATH="${PATH}:/sbin:/usr/sbin" mkfs.vfat -C -n FAVOROS_EFI "${ELTORITO_IMG}" "${ELTORITO_KB}" >/dev/null
mmd -i "${ELTORITO_IMG}" ::/EFI ::/EFI/BOOT
mcopy -i "${ELTORITO_IMG}" "${EFI_BIN}" ::/EFI/BOOT/BOOTX64.EFI
if (( ELTORITO_KB * 2 > 65535 )); then
    echo "ERROR: El Torito EFI image is ${ELTORITO_KB} KiB; must be under 32 MiB." >&2
    exit 1
fi

echo "[4/4] Packing hybrid GPT/UEFI USB+ISO image -> ${OUT_ISO}..."
xorriso -as mkisofs \
    -quiet \
    -R -J \
    -V "FAVOROS_LIVE" \
    -o "${OUT_ISO}" \
    -append_partition 2 0xef "${EFI_IMG}" \
    -appended_part_as_gpt \
    -iso_mbr_part_type a2a0d0ebe5b9334487c068b6b72699c7 \
    -e boot/efiboot.img \
    -no-emul-boot \
    "${ISO_ROOT}"

ISO_BYTES=$(stat -c %s "${OUT_ISO}")
if (( ISO_BYTES >= 2147483648 )); then
    echo "ERROR: ${OUT_ISO} is $((ISO_BYTES / 1048576)) MiB; GitHub release files must be under 2 GiB." >&2
    exit 1
fi
echo
echo "=== Hybrid UEFI Live USB/ISO Build Complete ==="
ls -lh "${EFI_BIN}" "${OUT_ISO}"
echo "Write to USB flash drive (example): sudo dd if=${OUT_ISO} of=/dev/sdX bs=4M status=progress oflag=sync"
echo "Test UEFI boot in QEMU/OVMF:        ./os-builder/run-qemu-uefi.sh"
