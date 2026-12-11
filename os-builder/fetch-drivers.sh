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
    libpipewire-0.3-modules-xrdp
    fonts-jetbrains-mono
    nvidia-kernel-source-620-open
    nvidia-firmware-620-620.73.04
    libnvidia-gl-620
    libnvidia-common-620
    libnvidia-compute-620
    nvidia-utils-620
    libnvidia-egl-wayland1
    libnvidia-egl-gbm1
)

echo "[1/2] Downloading NVIDIA 620-open, Fish shell, WezTerm & system packages (no sudo)..."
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
    WEZ_DEB="wezterm-nightly.Ubuntu26.04.deb"
    if [[ ! -f "${WEZ_DEB}" ]]; then
        echo "  + curl ${WEZ_DEB} (official WezTerm GitHub Release)"
        curl -fL --retry 3 \
            "https://github.com/wezterm/wezterm/releases/download/nightly/${WEZ_DEB}" \
            -o "${WEZ_DEB}.part" && mv "${WEZ_DEB}.part" "${WEZ_DEB}"
    else
        echo "  = cached: ${WEZ_DEB}"
    fi
    MC_APPIMAGE="MissionCenter-1.2.0-x86_64.AppImage"
    if [[ ! -f "${MC_APPIMAGE}" ]]; then
        echo "  + curl ${MC_APPIMAGE} (official Mission Center 1.2.0 GitLab Release)"
        curl -fL --retry 3 \
            "https://gitlab.com/mission-center-devs/mission-center/-/jobs/15536631699/artifacts/raw/${MC_APPIMAGE}" \
            -o "${MC_APPIMAGE}.part" && mv "${MC_APPIMAGE}.part" "${MC_APPIMAGE}"
        chmod +x "${MC_APPIMAGE}"
    else
        echo "  = cached: ${MC_APPIMAGE}"
    fi
)

echo "[2/2] Extracting packages into ${STAGE_DIR}..."
rm -rf "${STAGE_DIR}"
mkdir -p "${STAGE_DIR}"
for deb in "${DEB_DIR}"/*.deb; do
    dpkg-deb -x "${deb}" "${STAGE_DIR}"
done
if [[ -f "${DEB_DIR}/MissionCenter-1.2.0-x86_64.AppImage" ]]; then
    echo "  + Extracting Mission Center 1.2.0 AppImage -> ${STAGE_DIR}/opt/favoros/missioncenter..."
    chmod +x "${DEB_DIR}/MissionCenter-1.2.0-x86_64.AppImage"
    MC_TMP="$(mktemp -d)"
    (
        cd "${MC_TMP}"
        "${DEB_DIR}/MissionCenter-1.2.0-x86_64.AppImage" --appimage-extract >/dev/null 2>&1
    )
    mkdir -p "${STAGE_DIR}/opt/favoros"
    rm -rf "${STAGE_DIR}/opt/favoros/missioncenter"
    SRC_DIR="$(readlink -f "${MC_TMP}/squashfs-root")"
    mv "${SRC_DIR}" "${STAGE_DIR}/opt/favoros/missioncenter"
    rm -rf "${MC_TMP}"
fi

echo "=== Driver Staging Complete ==="
ls -lh "${STAGE_DIR}/usr/bin/dbus-daemon" "${STAGE_DIR}/usr/bin/nvidia-smi" 2>/dev/null || true
ls -d "${STAGE_DIR}/usr/src/nvidia-"* "${STAGE_DIR}/lib/firmware/nvidia/"* "${STAGE_DIR}/usr/lib/firmware/nvidia/"* 2>/dev/null || true
