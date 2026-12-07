#!/usr/bin/env bash
set -euo pipefail

# Downloads & stages standalone hardware driver packages (NO sudo required!):
# - NVIDIA 620-open (620.73.04: kernel module sources + GSP firmware + Vulkan/EGL/GLX/CUDA libs + nvidia-smi)
# - dbus-daemon (standalone system D-Bus daemon for BlueZ Bluetooth without systemd)

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
DEB_DIR="${BUILD_DIR}/driver-debs"
STAGE_DIR="${BUILD_DIR}/extra-drivers"

mkdir -p "${DEB_DIR}" "${STAGE_DIR}"

# Remove any older NVIDIA branch debs (e.g., 580) so only NVIDIA 620 is staged
rm -f "${DEB_DIR}"/*nvidia*580*.deb

PKGS=(
    dbus-daemon
    dropbear-bin
    libtomcrypt1
    libtommath1
    xrdp
    nvidia-kernel-source-620-open
    nvidia-firmware-620-620.73.04
    libnvidia-gl-620
    libnvidia-common-620
    libnvidia-compute-620
    nvidia-utils-620
    libnvidia-egl-wayland1
    libnvidia-egl-gbm1
)

echo "[1/2] Downloading NVIDIA 620-open (620.73.04) + dbus-daemon packages (no sudo)..."
(
    cd "${DEB_DIR}"
    for pkg in "${PKGS[@]}"; do
        if ! ls "${pkg}"_*.deb >/dev/null 2>&1; then
            echo "  + apt-get download ${pkg}"
            apt-get download "${pkg}" || echo "  ! Optional package skipped: ${pkg}"
        else
            echo "  = cached: ${pkg}"
        fi
    done
)

echo "[2/2] Extracting packages into ${STAGE_DIR}..."
rm -rf "${STAGE_DIR}"
mkdir -p "${STAGE_DIR}"
for deb in "${DEB_DIR}"/*.deb; do
    dpkg-deb -x "${deb}" "${STAGE_DIR}"
done

echo "=== Driver Staging Complete ==="
ls -lh "${STAGE_DIR}/usr/bin/dbus-daemon" "${STAGE_DIR}/usr/bin/nvidia-smi" 2>/dev/null || true
ls -d "${STAGE_DIR}/usr/src/nvidia-"* "${STAGE_DIR}/lib/firmware/nvidia/"* "${STAGE_DIR}/usr/lib/firmware/nvidia/"* 2>/dev/null || true
