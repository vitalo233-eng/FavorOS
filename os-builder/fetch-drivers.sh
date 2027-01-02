#!/usr/bin/env bash
set -euo pipefail

# Downloads & stages standalone hardware driver packages (NO sudo required!):
# - NVIDIA open driver from NVIDIA's own package (os-builder/fetch-nvidia.sh: kernel module
#   sources + GSP firmware + Vulkan/EGL/GLX/CUDA libs + nvidia-smi)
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
    openssh-sftp-server
    libnss-mdns
    xrdp
    libpipewire-0.3-modules-xrdp
    fonts-jetbrains-mono
)
ARCH="$(uname -m)"
# NVIDIA cards: PCs only.
[[ "${ARCH}" == x86_64 ]] && PKGS+=(
    libnvidia-egl-wayland1
    libnvidia-egl-gbm1
)

echo "[1/2] Downloading NVIDIA 620-open, Fish shell & system packages (no sudo)..."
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
    MC_APPIMAGE="MissionCenter-1.2.0-x86_64.AppImage"
    if [[ "${ARCH}" != x86_64 ]]; then
        :
    elif [[ ! -f "${MC_APPIMAGE}" ]]; then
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
. "${ROOT_DIR}/os-builder/lib.sh"
empty_case_dir "${STAGE_DIR}"
unpack_debs "${DEB_DIR}" "${STAGE_DIR}" "${PKGS[@]}"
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
# The NVIDIA driver itself, last: its files replace anything of another version staged above.
if [[ "${ARCH}" == x86_64 ]]; then
    rm -f "${DEB_DIR}"/*nvidia*-6[0-9][0-9]*.deb
    "${ROOT_DIR}/os-builder/fetch-nvidia.sh"
fi

ls -lh "${STAGE_DIR}/usr/bin/dbus-daemon" "${STAGE_DIR}/usr/bin/nvidia-smi" 2>/dev/null || true
ls -d "${STAGE_DIR}/usr/src/nvidia-"* "${STAGE_DIR}/lib/firmware/nvidia/"* "${STAGE_DIR}/usr/lib/firmware/nvidia/"* 2>/dev/null || true
