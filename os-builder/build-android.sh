#!/usr/bin/env bash
# Builds FavorOS AOSP images (`system.img` + `vendor.img`, uncompressed ext4) for x86_64 or arm64
# (`tasks/59-android.md` §59.2, §59.12).
#
# Usage:
#   os-builder/build-android.sh [x86_64|arm64]
#
# Environment variables:
#   AOSP_DIR            Path to synced AOSP tree (default: /home/Sotiomake/wili/aosp-favor/src)
#   AOSP_TAG            AOSP release tag (default: android-17.0.0_r2)
#   FAVOR_GAPPS_VARIANT gapps | microg | none (default: none; Google apps must not be redistributed)
#   AOSP_JOBS           Parallel build jobs (default: nproc)

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARCH="${1:-x86_64}"
AOSP_DIR="${AOSP_DIR:-$HOME/wili/aosp-favor/src}"
AOSP_TAG="${AOSP_TAG:-android-17.0.0_r2}"
FAVOR_GAPPS_VARIANT="${FAVOR_GAPPS_VARIANT:-none}"
AOSP_JOBS="${AOSP_JOBS:-$(nproc)}"

case "${ARCH}" in
    x86_64) PRODUCT="favor_x86_64" ;;
    arm64|aarch64) ARCH="arm64"; PRODUCT="favor_arm64" ;;
    *) echo "ERROR: unsupported ARCH '${ARCH}' (expected x86_64 or arm64)" >&2; exit 1 ;;
esac

OUT_STAGE="${ROOT_DIR}/build/android/android-${AOSP_TAG#android-}-${ARCH}"
mkdir -p "${OUT_STAGE}"

if [[ ! -f "${AOSP_DIR}/build/envsetup.sh" ]]; then
    echo "ERROR: AOSP tree not synced at ${AOSP_DIR} (missing build/envsetup.sh)" >&2
    echo "Sync with: repo init --depth=1 -u https://android.googlesource.com/platform/manifest -b ${AOSP_TAG} && repo sync -c -j4" >&2
    exit 1
fi

echo "==> Installing device/favor tree into ${AOSP_DIR}/device/favor..."
rm -rf "${AOSP_DIR}/device/favor"
mkdir -p "${AOSP_DIR}/device"
cp -a "${ROOT_DIR}/android/device/favor" "${AOSP_DIR}/device/favor"

# Signing keys live outside git; a build without them is signed with the public AOSP test keys.
KEYS="${FAVOR_ANDROID_KEYS:-$HOME/.config/favoros/android-keys}"
if [[ -f "${KEYS}/releasekey.pk8" ]]; then
    install -d -m700 "${AOSP_DIR}/vendor/favor/keys"
    cp -u "${KEYS}"/* "${AOSP_DIR}/vendor/favor/keys/"
elif [[ -z "${FAVOR_TEST_KEYS:-}" ]]; then
    echo "ERROR: no signing keys in ${KEYS} (FAVOR_TEST_KEYS=1 builds a test image)" >&2
    exit 1
fi

"${ROOT_DIR}/os-builder/fetch-digitalis.sh" "${AOSP_DIR}"

if [[ -d "${ROOT_DIR}/android/patches" ]]; then
    echo "==> Applying FavorOS AOSP container patches..."
    for patch_file in "${ROOT_DIR}/android/patches/"*.patch; do
        [[ -f "${patch_file}" ]] || continue
        target_rel="$(sed -n '1s/^# Target AOSP sub-repo: //p' "${patch_file}")"
        if [[ -z "${target_rel}" || ! -d "${AOSP_DIR}/${target_rel}" ]]; then
            echo "WARNING: skipping ${patch_file} (missing target ${target_rel})" >&2
            continue
        fi
        if git -C "${AOSP_DIR}/${target_rel}" apply --reverse --check "${patch_file}" 2>/dev/null; then
            echo "    [already applied] $(basename "${patch_file}") -> ${target_rel}"
        else
            git -C "${AOSP_DIR}/${target_rel}" apply "${patch_file}"
            echo "    [applied]         $(basename "${patch_file}") -> ${target_rel}"
        fi
    done
fi

echo "==> Building ${PRODUCT} (${AOSP_TAG}, gapps=${FAVOR_GAPPS_VARIANT}, jobs=${AOSP_JOBS})..."
export FAVOR_GAPPS_VARIANT
export ALLOW_MISSING_DEPENDENCIES=true
if [[ -d "${AOSP_DIR}/../bin" ]]; then
    export PATH="${AOSP_DIR}/../bin:${PATH}"
fi
(
    cd "${AOSP_DIR}"
    # Ensure out/ is case-sensitive on FavorOS ext4 casefold /home filesystems (`59.1`).
    if [[ ! -d out ]]; then
        mkdir out
        chattr -F out 2>/dev/null || true
    fi
    # Shell functions that wrap grep or find break `lunch`.
    unset -f grep find 2>/dev/null || true
    # shellcheck disable=SC1091
    source build/envsetup.sh
    lunch "${PRODUCT}" cp4a user
    # soong_build can take all the memory of a 64 GB machine within a minute, and the desktop falls
    # with it: Go collects sooner, and the build stops itself while an eighth is still free.
    total=$(awk '/MemTotal/{print $2}' /proc/meminfo)
    export GOGC=40 GOMEMLIMIT=$((total / 2))KiB
    set -m
    m -j"${AOSP_JOBS}" --force-low-j systemimage vendorimage &
    build=$!
    set +m
    while kill -0 "$build" 2>/dev/null; do
        if [ "$(awk '/MemAvailable/{print $2}' /proc/meminfo)" -lt $((total / 8)) ]; then
            echo "ERROR: memory is running out, the build is stopped" >&2
            kill -- -"$build"
        fi
        sleep 0.5
    done
    wait "$build"
)

PRODUCT_OUT="${AOSP_DIR}/out/target/product/${PRODUCT}"
for img in system.img vendor.img; do
    if [[ ! -f "${PRODUCT_OUT}/${img}" ]]; then
        echo "ERROR: expected output ${PRODUCT_OUT}/${img} not found" >&2
        exit 1
    fi
    # Ensure raw uncompressed ext4 (convert if sparse) for optimal FastCDC delta updates (`59.2`).
    if file "${PRODUCT_OUT}/${img}" | grep -qi "Android sparse"; then
        simg2img "${PRODUCT_OUT}/${img}" "${OUT_STAGE}/${img}"
    else
        cp -f "${PRODUCT_OUT}/${img}" "${OUT_STAGE}/${img}"
    fi
done

# `android/REVISION`: the number of this image of ours, and the oldest FavorOS it works with.
read -r REVISION _ < "${ROOT_DIR}/android/REVISION"
printf '%s\n' "${AOSP_TAG}.${REVISION}" > "${OUT_STAGE}/VERSION"
sha256sum "${OUT_STAGE}/system.img" "${OUT_STAGE}/vendor.img" > "${OUT_STAGE}/SHA256SUMS"

echo "==> Built FavorOS Android (${AOSP_TAG}, ${ARCH}):"
ls -lh "${OUT_STAGE}/system.img" "${OUT_STAGE}/vendor.img"
