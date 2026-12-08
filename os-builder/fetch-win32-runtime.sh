#!/usr/bin/env bash
set -euo pipefail

# Downloads and extracts a self-contained Win32 engine (Wine 10.0 + DXVK 2.6 + VKD3D)
# completely unprivileged (no sudo / no host system pollution) into build/win32-runtime.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
DEB_DIR="${BUILD_DIR}/deb-cache"
STAGE_DIR="${BUILD_DIR}/win32-runtime"

mkdir -p "${DEB_DIR}" "${STAGE_DIR}"

PACKAGES=(
    wine64
    wine64-preloader
    wine-common
    libwine
    libz-mingw-w64
    dxvk
    dxvk-wine64
    libvkd3d1
    libvkd3d-shader1
    libunwind8
    libxkbregistry0
)

echo "[1/3] Downloading Win32 runtime packages (Wine 10.0 + DXVK 2.6 + VKD3D)..."
(
    cd "${DEB_DIR}"
    for pkg in "${PACKAGES[@]}"; do
        if ! ls "${pkg}_"*.deb >/dev/null 2>&1; then
            echo "  -> apt-get download ${pkg}"
            apt-get download "${pkg}" || true
        fi
    done
)

echo "[2/3] Extracting packages into ${STAGE_DIR}..."
rm -rf "${STAGE_DIR}"
mkdir -p "${STAGE_DIR}"
for deb in "${DEB_DIR}"/*.deb; do
    dpkg-deb -x "${deb}" "${STAGE_DIR}"
done

echo "[3/3] Creating normalized /opt/favoros/runtime layout..."
RUNTIME_DIR="${STAGE_DIR}/opt/favoros/runtime"
mkdir -p "${RUNTIME_DIR}/bin" "${RUNTIME_DIR}/dxvk"

# Locate wine / wineserver binaries across Debian/Ubuntu Wine 10+ layouts
WINE_BIN="$(find "${STAGE_DIR}/usr" -type f \( -name 'wine' -o -name 'wine64' \) -executable 2>/dev/null | grep -E '/wine/(wine|wine64)$|/bin/(wine|wine64)$' | head -n 1 || true)"
WINESERVER_BIN="$(find "${STAGE_DIR}/usr" -type f -name 'wineserver' -executable 2>/dev/null | head -n 1 || true)"
PRELOADER_BIN="$(find "${STAGE_DIR}/usr" -type f \( -name 'wine-preloader' -o -name 'wine64-preloader' \) -executable 2>/dev/null | head -n 1 || true)"

if [[ -z "${WINE_BIN}" ]]; then
    echo "ERROR: Could not locate extracted wine binary inside ${STAGE_DIR}"
    find "${STAGE_DIR}" -maxdepth 4
    exit 1
fi

REL_WINE="/${WINE_BIN#${STAGE_DIR}/}"
echo "  Found wine binary      : ${REL_WINE}"
echo "  Found wineserver       : /${WINESERVER_BIN#${STAGE_DIR}/}"

# Create clean entrypoints in /opt/favoros/runtime/bin
cat > "${RUNTIME_DIR}/bin/wine" <<EOF
#!/bin/sh
export WINELOADER="${REL_WINE}"
export WINESERVER="/${WINESERVER_BIN#${STAGE_DIR}/}"
export LD_LIBRARY_PATH="/usr/lib/x86_64-linux-gnu:/usr/lib/x86_64-linux-gnu/wine:/lib/x86_64-linux-gnu:\${LD_LIBRARY_PATH:-}"
exec "${REL_WINE}" "\$@"
EOF
chmod 0755 "${RUNTIME_DIR}/bin/wine"
ln -sf wine "${RUNTIME_DIR}/bin/wine64"

if [[ -n "${WINESERVER_BIN}" ]]; then
    ln -sf "/${WINESERVER_BIN#${STAGE_DIR}/}" "${RUNTIME_DIR}/bin/wineserver"
fi
if [[ -n "${PRELOADER_BIN}" ]]; then
    ln -sf "/${PRELOADER_BIN#${STAGE_DIR}/}" "${RUNTIME_DIR}/bin/wine-preloader"
fi

# Ensure user32.dll can always find mingw zlib1.dll in both 64-bit & 32-bit WoW64 directories
if [[ -f "${STAGE_DIR}/usr/x86_64-w64-mingw32/lib/zlib1.dll" && -d "${STAGE_DIR}/usr/lib/x86_64-linux-gnu/wine/x86_64-windows" ]]; then
    cp -f "${STAGE_DIR}/usr/x86_64-w64-mingw32/lib/zlib1.dll" \
          "${STAGE_DIR}/usr/lib/x86_64-linux-gnu/wine/x86_64-windows/zlib1.dll"
fi
if [[ -f "${STAGE_DIR}/usr/i686-w64-mingw32/lib/zlib1.dll" && -d "${STAGE_DIR}/usr/lib/x86_64-linux-gnu/wine/i386-windows" ]]; then
    cp -f "${STAGE_DIR}/usr/i686-w64-mingw32/lib/zlib1.dll" \
          "${STAGE_DIR}/usr/lib/x86_64-linux-gnu/wine/i386-windows/zlib1.dll"
fi

# Collect DXVK x86_64 DLLs (.dll or .dll.so) into /opt/favoros/runtime/dxvk
find "${STAGE_DIR}/usr/lib/dxvk" -type f \( -name '*.dll' -o -name '*.dll.so' \) -exec cp -f {} "${RUNTIME_DIR}/dxvk/" \; 2>/dev/null || true

# Strip man/doc/lintian to keep FavorOS rootfs lean and fast
rm -rf "${STAGE_DIR}/usr/share/doc" "${STAGE_DIR}/usr/share/man" "${STAGE_DIR}/usr/share/bug" "${STAGE_DIR}/usr/share/lintian"

echo "=== Win32 Runtime staged ==="
du -sh "${STAGE_DIR}"
ls -lh "${RUNTIME_DIR}/bin" "${RUNTIME_DIR}/dxvk"
