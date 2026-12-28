#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Deploys unified FavorOS ARM64 (Option 1: immutable SquashFS + OverlayFS + atomic OTA + first-boot OOBE)
# onto a mounted TB323FU ext4 root partition (e.g. `/run/media/baldur-root-sd` or `PARTLABEL=tb323fu-favoros`).
#
# Preserves ONLY the tablet's extracted proprietary firmware (`/usr/lib/firmware`) and
# `/etc/tb323fu/{android-boot.sha256,bt-address,boot-menu}` already present on the target card
# (or supplied via FIRMWARE_FROM=/path CONFIG_FROM=/path), wipes the old OS cleanly, and installs
# FavorOS WITHOUT `system/favor-install.toml` so first boot launches the graphical OOBE setup
# wizard (`favor-install --oobe`) followed by the FavorOS login screen!
#
# Usage:
#   sudo ports/tb323fu/deploy-sd.sh /run/media/baldur-root-sd
set -euo pipefail

TARGET="${1:-}"
if [[ -z "${TARGET}" || ! -d "${TARGET}" ]]; then
    echo "Usage: sudo $0 <mounted-ext4-root>   (e.g. /run/media/baldur-root-sd)" >&2
    exit 1
fi
if [[ "$(id -u)" -ne 0 ]]; then
    echo "ERROR: run with sudo so root-owned firmware & permissions on ${TARGET} are preserved cleanly." >&2
    exit 1
fi
if ! mountpoint -q "${TARGET}"; then
    echo "ERROR: ${TARGET} is not a mounted filesystem (refusing to wipe a regular directory)." >&2
    exit 1
fi

PORT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${PORT_DIR}/../.." && pwd)"
SQSH="${FAVOROS_SQSH:-${ROOT_DIR}/build/favor-rootfs.sqsh}"
[[ -f "${SQSH}" ]] || { echo "ERROR: missing ${SQSH}. Run os-builder/arm64/build.sh first." >&2; exit 1; }
for tool in unsquashfs cpio; do
    command -v "${tool}" >/dev/null || { echo "ERROR: ${tool} is not installed" >&2; exit 1; }
done

TMP_SAVE="$(mktemp -d)"
trap 'rm -rf "${TMP_SAVE}"' EXIT

# The first stage (favor-init, BusyBox, their libraries) is the initramfs the image carries, so the
# two always match. Unpacked before anything on the target is touched.
STAGE1="${TMP_SAVE}/stage1"
mkdir -p "${STAGE1}"
unsquashfs -cat "${SQSH}" usr/share/favoros/boot/favor-initramfs.cpio.gz | gzip -dc | (cd "${STAGE1}" && cpio -id --quiet)
[[ -x "${STAGE1}/init" && -x "${STAGE1}/bin/busybox" && -e "${STAGE1}/lib/ld-linux-aarch64.so.1" ]] \
    || { echo "ERROR: ${SQSH} is not an arm64 FavorOS image" >&2; exit 1; }

echo "[1/5] Preserving tablet hardware firmware & /etc/tb323fu from ${TARGET}..."
FW_SRC="${FIRMWARE_FROM:-}"
if [[ -z "${FW_SRC}" ]]; then
    if [[ -d "${TARGET}/usr/lib/firmware" ]]; then
        FW_SRC="${TARGET}/usr/lib/firmware"
    elif [[ -d "${TARGET}/lib/firmware" ]]; then
        FW_SRC="${TARGET}/lib/firmware"
    fi
fi
if [[ -n "${FW_SRC}" && -d "${FW_SRC}" ]]; then
    mkdir -p "${TMP_SAVE}/firmware"
    cp -a "${FW_SRC}/." "${TMP_SAVE}/firmware/"
    echo "  + Saved firmware ($(du -sh "${TMP_SAVE}/firmware" | cut -f1)) from ${FW_SRC}"
else
    echo "  ! WARNING: No extracted tablet firmware found on ${TARGET} (pass FIRMWARE_FROM=/path/to/firmware if needed)."
fi

CFG_SRC="${CONFIG_FROM:-${TARGET}/etc/tb323fu}"
if [[ -d "${CFG_SRC}" ]]; then
    mkdir -p "${TMP_SAVE}/tb323fu"
    for f in android-boot.sha256 bt-address boot-menu boot-default; do
        [[ -e "${CFG_SRC}/${f}" ]] && cp -a "${CFG_SRC}/${f}" "${TMP_SAVE}/tb323fu/"
    done
    echo "  + Saved /etc/tb323fu files: $(ls "${TMP_SAVE}/tb323fu" 2>/dev/null | tr '\n' ' ')"
fi

echo "[2/5] Clearing previous OS on ${TARGET} (keeping lost+found)..."
chmod 0755 "${TARGET}"
find "${TARGET}" -mindepth 1 -maxdepth 1 ! -name 'lost+found' -exec rm -rf {} +

echo "[3/5] Installing FavorOS Option 1 Stage-1 bootstrap + immutable SquashFS..."
mkdir -p "${TARGET}"/{proc,sys,dev,run,tmp,system,etc/tb323fu,usr/bin,usr/sbin,usr/lib/aarch64-linux-gnu,usr/lib/modules,usr/lib/firmware}
chmod 1777 "${TARGET}/tmp"
# Merged-/usr symlinks (required by tb323fu initramfs `modmove` & `/sbin/init`)
ln -sfn usr/bin "${TARGET}/bin"
ln -sfn usr/sbin "${TARGET}/sbin"
ln -sfn usr/lib "${TARGET}/lib"

# Stage-1 PID 1 (`favor-init` -> runs atomic OTA swap + mounts SquashFS/OverlayFS + pivot_root!)
install -m 0755 "${STAGE1}/init" "${TARGET}/usr/sbin/favor-init"
ln -sfn favor-init "${TARGET}/usr/sbin/init"

# Dynamic loader and libraries of favor-init and BusyBox
install -m 0755 "${STAGE1}/lib/ld-linux-aarch64.so.1" "${TARGET}/usr/lib/ld-linux-aarch64.so.1"
for lib in "${STAGE1}"/{usr/lib,lib}/aarch64-linux-gnu/*.so*; do
    [[ -f "${lib}" ]] && install -m 0755 "${lib}" "${TARGET}/usr/lib/aarch64-linux-gnu/"
done

# BusyBox (Stage-1 favor-init loop-mounts SquashFS with it before pivot_root)
install -m 0755 "${STAGE1}/bin/busybox" "${TARGET}/usr/bin/busybox"
for applet in sh mount umount losetup; do
    ln -sf busybox "${TARGET}/usr/bin/${applet}"
done

# Unified immutable ARM64 FavorOS RootFS (no system/favor-install.toml -> triggers first-boot OOBE!)
install -m 0644 "${SQSH}" "${TARGET}/system/favor-rootfs.sqsh"

echo "[4/5] Restoring tablet firmware & /etc/tb323fu onto ${TARGET}..."
if [[ -d "${TMP_SAVE}/firmware" ]]; then
    cp -a "${TMP_SAVE}/firmware/." "${TARGET}/usr/lib/firmware/"
    # Ensure world-readable permissions so udev/kernel/audio daemons never hit permission issues
    chmod -R a+rX "${TARGET}/usr/lib/firmware"
fi
# Always ensure open-source LENOVO-TB323FU DSP topology is present
if [[ -f "${ROOT_DIR}/os-builder/devices/tb323fu/firmware/audio/LENOVO-TB323FU-tplg.bin" ]]; then
    install -D -m 0644 \
        "${ROOT_DIR}/os-builder/devices/tb323fu/firmware/audio/LENOVO-TB323FU-tplg.bin" \
        "${TARGET}/usr/lib/firmware/qcom/kaanapali/LENOVO-TB323FU-tplg.bin"
fi
# Install default TB323FU audio/emergency-key configs, then overlay preserved device-specific files
cp -a "${ROOT_DIR}/os-builder/devices/tb323fu/etc/tb323fu/." "${TARGET}/etc/tb323fu/"
if [[ -d "${TMP_SAVE}/tb323fu" ]]; then
    cp -a "${TMP_SAVE}/tb323fu/." "${TARGET}/etc/tb323fu/"
fi

echo "[5/5] Syncing filesystem..."
sync
echo
echo "=== FavorOS ARM64 (Option 1: SquashFS + OverlayFS + OOBE) deployed to ${TARGET} ==="
ls -lh "${TARGET}/system/favor-rootfs.sqsh" "${TARGET}/usr/sbin/favor-init"
ls -la "${TARGET}/sbin/init" "${TARGET}/etc/tb323fu/"
echo "First boot will launch FavorOS OOBE (language, user, password, theme) -> Login screen."
