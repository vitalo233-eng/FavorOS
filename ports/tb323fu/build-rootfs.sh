#!/bin/sh
# SPDX-License-Identifier: MIT
# build-rootfs.sh -- Deploys the unified FavorOS ARM64 image (`build/favor-rootfs.sqsh`)
# onto a mounted ext4 partition (`PARTLABEL=tb323fu-favoros`) for the Lenovo Legion Y700 Gen 5
# (TB323FU, SM8850 "kaanapali").
#
# Unlike a separate Ubuntu/systemd distro build, this unpacks the EXACT SAME unified FavorOS
# userspace built by `os-builder/arm64/build.sh`:
#   - PID 1: `/sbin/init` -> `/sbin/favor-init` (with native TB323FU DT detection, watchdog,
#     ADSP/CDSP start, aw882xx PipeWire LADSPA speaker protection guard, USB-C routing,
#     stable Wi-Fi/BT IDs, and Vol+/Vol- 10s emergency return to Android)
#   - Wayland compositor: `favor-comp` (native TB323FU DSI-1 270° landscape + 2.0x HiDPI default)
#   - All native FavorOS apps + `favor-svc` + `favor-droid` (native arm64 Android 17)
#   - Built-in TB323FU hardware configs (`os-builder/devices/tb323fu/`)
#
# Environment (matches tb323fu-linux rootfs/ builders):
#   FAVOROS_SQSH=                   path to build/favor-rootfs.sqsh (auto-detected)
#   ROOT_PARTLABEL=tb323fu-favoros  GPT partition label
#   FIRMWARE_FROM=/lib/firmware     copy qcom/ ath12k/ qca/ novatek/ aw882xx_acf.bin from tablet
#   CONFIG_FROM=/etc/tb323fu        copy bt-address, android-boot.sha256, audio.conf, emergency-key.conf
#   MODULES_FROM=                   optional local lib/modules/<release> (empty = shared modules from boot.img)
#   DEV_USER=user                   default FavorOS user name
#   DEV_ACCESS=0                    1 = keep serial/USB debug shell enabled
set -eu

T=${1:?usage: build-rootfs.sh TARGET_DIR}
PORT_DIR=$(cd "$(dirname "$0")" && pwd)
FAVOROS_REPO=${FAVOROS_REPO:-$(cd "$PORT_DIR/../.." && pwd)}
FAVOROS_SQSH=${FAVOROS_SQSH:-$FAVOROS_REPO/build/favor-rootfs.sqsh}
ROOT_PARTLABEL=${ROOT_PARTLABEL:-tb323fu-favoros}
FIRMWARE_FROM=${FIRMWARE_FROM:-/lib/firmware}
CONFIG_FROM=${CONFIG_FROM:-/etc/tb323fu}
MODULES_FROM=${MODULES_FROM:-}
DEV_USER=${DEV_USER:-user}
say() { printf '== [favoros-tb323fu] %s\n' "$*"; }

mountpoint -q "$T" || { echo "$T is not a mount point"; exit 1; }

if [ ! -f "$FAVOROS_SQSH" ]; then
	echo "ERROR: unified FavorOS ARM64 image not found at $FAVOROS_SQSH" >&2
	echo "Build it first with: $FAVOROS_REPO/os-builder/arm64/build.sh" >&2
	exit 1
fi
command -v unsquashfs >/dev/null 2>&1 || {
	echo "ERROR: unsquashfs not found (install squashfs-tools)" >&2
	exit 1
}

# 1. Unpack unified FavorOS ARM64 rootfs into target partition
say "unpacking unified FavorOS ARM64 rootfs ($FAVOROS_SQSH -> $T)"
unsquashfs -f -d "$T" "$FAVOROS_SQSH"

# Ensure /sbin/init -> favor-init is present for tb323fu-linux initramfs switch_root
[ -e "$T/sbin/init" ] || ln -sfn favor-init "$T/sbin/init"
# The image keeps modules and firmware in /lib; that initramfs, and the steps below, use /usr/lib.
for d in modules firmware; do
	mkdir -p "$T/lib/$d"
	[ -e "$T/usr/lib/$d" ] || ln -s "../../lib/$d" "$T/usr/lib/$d"
done

# 2. Inject device firmware extracted from the user's own tablet (never stored in git)
say "installing TB323FU firmware from $FIRMWARE_FROM"
for d in qcom ath12k qca novatek; do
	[ -d "$FIRMWARE_FROM/$d" ] || continue
	mkdir -p "$T/usr/lib/firmware/$d"
	cp -a "$FIRMWARE_FROM/$d/." "$T/usr/lib/firmware/$d/"
done
[ -e "$FIRMWARE_FROM/aw882xx_acf.bin" ] && cp -a "$FIRMWARE_FROM/aw882xx_acf.bin" "$T/usr/lib/firmware/"
[ -d "$T/usr/lib/firmware" ] && chown -R 0:0 "$T/usr/lib/firmware/"

# 3. Optional local kernel modules (default: shared modules mounted by TB323FU initramfs)
if [ -n "$MODULES_FROM" ] && [ -d "$MODULES_FROM" ]; then
	v=$(basename "$MODULES_FROM")
	say "installing local kernel modules $v"
	mkdir -p "$T/usr/lib/modules"
	rm -rf "$T/usr/lib/modules/$v"
	cp -a "$MODULES_FROM" "$T/usr/lib/modules/$v"
fi

# 4. Copy device-specific config (/etc/tb323fu: bt-address, android-boot.sha256, audio.conf)
mkdir -p "$T/etc/tb323fu"
for f in bt-address android-boot.sha256 audio.conf emergency-key.conf; do
	[ -e "$CONFIG_FROM/$f" ] && cp -a "$CONFIG_FROM/$f" "$T/etc/tb323fu/$f"
done
chown -R 0:0 "$T/etc/tb323fu"

# 5. Partition fstab & persistent Drive C:\ layout on the root partition
printf 'PARTLABEL=%s\t/\text4\tdefaults,noatime\t0\t1\n' "$ROOT_PARTLABEL" > "$T/etc/fstab"
mkdir -p "$T/var/lib/favoros/drive_c/Users/User" "$T/var/lib/favoros/system"
if [ -f "$PORT_DIR/favor.toml" ] && [ ! -e "$T/var/lib/favoros/favor.toml" ]; then
	cp "$PORT_DIR/favor.toml" "$T/var/lib/favoros/favor.toml"
fi

say "unified FavorOS ARM64 deployed to $T (PID 1: /sbin/init -> favor-init, PARTLABEL=$ROOT_PARTLABEL)"
