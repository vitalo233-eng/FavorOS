#!/usr/bin/env bash
# Android as it lies in the system image (usr/share/favoros/android): the images of
# build-android.sh as EROFS without compression, the quickest to start of those measured
# (tasks/59-android.md). On the media and in downloads the system image around it is compressed;
# an installed one is not.
# Needs root (owners, capabilities and labels of the files are kept):
#   sudo os-builder/pack-android.sh [x86_64|arm64]…
# Result: build/android-system/ARCH/{system.img,vendor.img,VERSION}. mkfs.erofs: package
# erofs-utils, or MKFS_EROFS=…
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${FAVOR_BUILD_DIR:-${ROOT_DIR}/build}"
MKFS="${MKFS_EROFS:-mkfs.erofs}"
[[ $# -gt 0 ]] || set -- x86_64 arm64
MNT="$(mktemp -d /run/pack-android.XXXX)"
trap 'umount "$MNT" 2>/dev/null; rmdir "$MNT"' EXIT
for arch in "$@"; do
    from="$(ls -d "${BUILD_DIR}"/android/android-*-"${arch}" 2>/dev/null | sort -V | tail -1)"
    [[ -f "${from}/system.img" ]] || { echo "ERROR: no Android image: os-builder/build-android.sh ${arch}" >&2; exit 1; }
    out="${BUILD_DIR}/android-system/${arch}"
    mkdir -p "$out"
    for name in system vendor; do
        mount -o loop,ro "${from}/${name}.img" "$MNT"
        # The same input gives the same image: updates bring only what has changed.
        "$MKFS" -T0 -U "$(blkid -o value -s UUID "${from}/${name}.img")" \
            -L "$name" --quiet "${out}/${name}.img.new" "$MNT"
        umount "$MNT"
        mv "${out}/${name}.img.new" "${out}/${name}.img"
    done
    cp "${from}/VERSION" "$out/"
    chown -R --reference="$from" "$out"
    echo "${arch}: $(cat "$out/VERSION"), $(du -ch --apparent-size "$out"/*.img | tail -1 | cut -f1)"
done
