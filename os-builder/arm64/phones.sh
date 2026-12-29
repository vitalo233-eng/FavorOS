#!/usr/bin/env bash
# Boot images of phones, with the recovery in them, into a finished root (before it is packed):
#   usr/share/favoros/boot/boards/NAME/{boot.img,board.toml}, the other images of a set
#   (`with` in board.toml), and PARTITION.avb for a boot
#   loader that verifies them (devices/NAME/avb)
# The recovery writes that image to the boot partition when it installs the system, the first stage
# after an update. A phone whose files are not at hand (devices/NAME/pack.sh) is left out.
#   os-builder/arm64/phones.sh ROOTFS INITRAMFS_ROOT [--ssh-key FILE]
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
A="${ROOT_DIR}/os-builder/arm64"
B="$(readlink -f "${ROOT_DIR}/build")"
ROOTFS="$1"; INITRAMFS="$2"; shift 2
DTC="${FAVOR_DTC:-${B}/linux-arm64-out/scripts/dtc/dtc}"
OUT="${ROOTFS}/usr/share/favoros/boot/boards"
for d in "${A}"/devices/*/; do
    n="$(basename "$d")"  # other boards have files of their own there (devices/tb323fu/pack.sh)
    [[ -f "${d}board.toml" && -f "${d}rescue-modules" ]] || continue
    rm -rf "${OUT:?}/$n"
    if [[ ! -d "${B}/phones/$n" ]]; then
        echo "  - phone $n: run devices/$n/pack.sh first"
        [[ ! -f "${d}systems.json" ]] || { mkdir -p "${OUT}/$n"; cp "${d}systems.json" "${OUT}/$n/"; }
        continue
    fi
    echo "  + phone $n"
    P="${B}/phones/$n"; mkdir -p "${OUT}/$n"
    python3 "${A}/rescue.py" --root "${ROOTFS}" --board "${d%/}" --busybox "${INITRAMFS}/bin/busybox" --output "$P/rescue.sqsh" "$@"
    if [[ -f "${d}favor-boot-image.py" ]]; then
        # A boot loader that takes no ramdisk (TB323FU): the board's own kernel, the rest after it in the image.
        python3 "${d}favor-boot-image.py" --kernel "$P/Image.gz" --initramfs "${ROOTFS}/usr/share/favoros/boot/favor-initramfs.cpio.gz" \
            --rescue "$P/rescue.sqsh" --firmware "$P/firmware" --output "${OUT}/$n/boot.img"
    else
        DTBO=(); for f in "$P"/dtbo*.img; do [[ -f "$f" ]] && DTBO+=(--dtbo "$f"); done
        SET=(); grep -q '^with *=' "${d}board.toml" && SET=(--set)
        python3 "${A}/trial-image.py" --board "$n" ${SET[@]+"${SET[@]}"} --dtb "${B}/dtb/$(cat "$P/dtb")" ${DTBO[@]+"${DTBO[@]}"} --dtc "${DTC}" \
            --kernel "${ROOTFS}/usr/share/favoros/boot/vmlinuz-favoros" --initramfs "${ROOTFS}/usr/share/favoros/boot/favor-initramfs.cpio.gz" \
            --firmware "${ROOTFS}" --installed "$(sed -n 's/^system *= *"\(.*\)"/\1/p' "${d}board.toml")" --rescue "$P/rescue.sqsh" --output "${OUT}/$n/boot.img"
    fi
    cp "${d}board.toml" "${OUT}/$n/"
    # Which partitions may hold a system (favor-sys, systems.rs): it lives in this folder too.
    [[ ! -f "${d}systems.json" ]] || cp "${d}systems.json" "${OUT}/$n/"
    # Such a boot loader also wants a record of the image: without one it refuses the slot, though it
    # starts the same image from a cable.
    [[ -f "${d}avb" || ! -f "${d}favor-boot-image.py" ]] || { echo "ERROR: ${n} has no avb: its boot loader would not start the image" >&2; exit 1; }
    [[ -f "${d}avb" ]] || continue
    while read -r part index props; do
        PROPS=(); for q in $props; do PROPS+=(--prop "$q"); done
        img="${OUT}/$n/$part.img"; [[ "$part" != recovery ]] || img="${OUT}/$n/boot.img"
        python3 "${A}/avb.py" --image "$img" --partition "$part" --rollback "$index" ${PROPS[@]+"${PROPS[@]}"} \
            --word "$([[ "$part" != recovery ]] || echo favoros.recovery)" --output "${OUT}/$n/${part}.avb"
    done < <(grep -v '^#' "${d}avb")
done
