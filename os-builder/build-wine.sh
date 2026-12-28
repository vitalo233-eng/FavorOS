#!/usr/bin/env bash
set -euo pipefail

# FavorOS's own Wine: upstream Wine (pinned tag) + our patches + code taken from LiberNT/ReactOS
# (GPL-3.0-or-later / LGPL, see os-builder/wine/README.md), built with the new WoW64 (64- and
# 32-bit Windows code, one 64-bit Unix side) into build/wine-favor/opt/wine-stable — the same
# place WineHQ's package uses, so the rest of the image does not change.
# fetch-win32-runtime.sh takes this build instead of WineHQ's package when it is there.
#
# Build tools (once, on the build PC):
#   sudo apt install gcc-mingw-w64 flex bison libgnutls28-dev libgstreamer1.0-dev \
#     libgstreamer-plugins-base1.0-dev libpulse-dev libasound2-dev libdbus-1-dev libusb-1.0-0-dev \
#     libsdl2-dev libunwind-dev libxcomposite-dev libxrandr-dev libxi-dev libxcursor-dev \
#     libxinerama-dev libxfixes-dev libxxf86vm-dev libcups2-dev libkrb5-dev libudev-dev libv4l-dev \
#     libpcsclite-dev libavcodec-dev libavformat-dev libavutil-dev libswscale-dev \
#     libswresample-dev ocl-icd-opencl-dev libgl-dev libegl-dev

#
# For the arm64 image (os-builder/arm64/build.sh wine): WINE_HOST=aarch64. The Unix side is
# cross-compiled against build/arm64-root, the Windows side (arm64ec, aarch64, i386) with
# llvm-mingw (LLVM_MINGW); WINE_TOOLS is the build directory of an x86_64 build of the same tree.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WINE_HOST="${WINE_HOST:-x86_64}"
BUILD_DIR="${ROOT_DIR}/build"
WINE_TAG="${WINE_TAG:-wine-11.23}"
SRC_CACHE="${WINE_SRC_CACHE:-${BUILD_DIR}/wine-src}"
SRC="${SRC_CACHE}/${WINE_TAG}"
# WINE_NAME=wine-favor-…: another place for the result and its logs, beside the build that a release already uses
NAME="${WINE_NAME:-wine-favor}"
[[ "${NAME}" == wine-favor* ]] || { echo "ERROR: WINE_NAME must begin with wine-favor"; exit 1; }
WORK="${BUILD_DIR}/${NAME/#wine-favor/wine-work}"
OUT="${BUILD_DIR}/${NAME}"
CONFIGURE_LOG="${BUILD_DIR}/${NAME/#wine-favor/wine-configure}.log"
MAKE_LOG="${BUILD_DIR}/${NAME/#wine-favor/wine-make}.log"
JOBS="${JOBS:-$(nproc)}"

need() { command -v "$1" >/dev/null || { echo "ERROR: $1 is missing (see the apt line at the top of $0)"; exit 1; }; }
CONFIG_ARGS=()
CROSS_CFLAGS="-O2 -g0"
if [[ "${WINE_HOST}" == aarch64 ]]; then
    SYS="$(readlink -f "${BUILD_DIR}/arm64-root")"
    L="${SYS}/usr/lib/aarch64-linux-gnu"
    export PATH="${LLVM_MINGW:?path to llvm-mingw}/bin:${PATH}"
    need arm64ec-w64-mingw32-clang
    need aarch64-linux-gnu-gcc
    [[ -x "${WINE_TOOLS:?build directory of an x86_64 Wine build}/tools/winegcc/winegcc" || -x "${WINE_TOOLS}/tools/winebuild/winebuild" ]] \
        || { echo "ERROR: no Wine tools in ${WINE_TOOLS}"; exit 1; }
    export CC="aarch64-linux-gnu-gcc --sysroot=${SYS}" CXX="aarch64-linux-gnu-g++ --sysroot=${SYS}"
    export PKG_CONFIG=pkg-config PKG_CONFIG_SYSROOT_DIR="${SYS}" PKG_CONFIG_LIBDIR="${L}/pkgconfig:${SYS}/usr/share/pkgconfig"
    export LDFLAGS="-L${L} -Wl,-rpath-link,${L}"
    CONFIG_ARGS=(--host=aarch64-linux-gnu --with-wine-tools="${WINE_TOOLS}" --enable-archs=i386,arm64ec,aarch64)
    STRIP=aarch64-linux-gnu-strip
    SERVICE_CC=aarch64-w64-mingw32-clang
else
    need x86_64-w64-mingw32-gcc
    need i686-w64-mingw32-gcc
    CONFIG_ARGS=(--enable-archs=i386,x86_64)
    STRIP=strip
    SERVICE_CC=x86_64-w64-mingw32-gcc
fi
need flex
need bison

echo "[1/5] Wine sources (${WINE_TAG})"
mkdir -p "${SRC_CACHE}"
if [[ ! -d "${SRC}/.git" ]]; then
    git clone -q --depth 1 --branch "${WINE_TAG}" https://gitlab.winehq.org/wine/wine.git "${SRC}" \
        || git clone -q --depth 1 --branch "${WINE_TAG}" https://github.com/wine-mirror/wine.git "${SRC}"
fi

echo "[2/5] Clean tree + FavorOS patches and overlay"
rm -rf "${WORK}"
mkdir -p "${WORK}"
git -C "${SRC}" archive --format=tar HEAD | tar -x -C "${WORK}"
cp -a "${ROOT_DIR}/os-builder/wine/overlay/." "${WORK}/"
for p in "${ROOT_DIR}"/os-builder/wine/patches/*.patch; do
    [[ -f "$p" ]] || continue
    echo "  + $(basename "$p")"
    patch -d "${WORK}" -p1 --forward --quiet < "$p"
done
# Server requests are generated from protocol.def (a patch may add some); makefiles are read at
# build time by makedep, so new or changed Makefile.in files need nothing more.
(cd "${WORK}" && tools/make_requests)

# Development files missing on the build PC are unpacked here without installing (no sudo):
# headers + pkg-config files of a package whose runtime library is already there.
DEVROOT="${BUILD_DIR}/wine-devroot"
[[ "${WINE_HOST}" == aarch64 ]] || for pair in libxkbregistry-dev:xkbregistry libsane-dev:sane-backends libexif-dev:libexif libgphoto2-dev:libgphoto2 opencl-c-headers:OpenCL-Headers ocl-icd-opencl-dev:OpenCL; do
    pkg="${pair%%:*}"
    pc_name="${pair##*:}"
    pkg-config --exists "${pc_name}" 2>/dev/null && continue
    if [[ ! -d "${DEVROOT}/.${pkg}" ]]; then
        mkdir -p "${DEVROOT}/debs"
        (cd "${DEVROOT}/debs" && apt-get download "${pkg}" >/dev/null 2>&1) || { echo "  ! ${pkg} unavailable, skipping"; continue; }
        dpkg-deb -x "${DEVROOT}"/debs/"${pkg}"_*.deb "${DEVROOT}"
        mkdir -p "${DEVROOT}/.${pkg}"
    fi
done
if [[ "${WINE_HOST}" != aarch64 && -d "${DEVROOT}/usr" ]]; then
    for pc in "${DEVROOT}"/usr/lib/x86_64-linux-gnu/pkgconfig/*.pc; do
        [[ -f "$pc" ]] && sed -i "s|^prefix=/usr|prefix=${DEVROOT}/usr|" "$pc"
    done
    # The unversioned .so symlink points at the system's runtime library when present.
    for l in "${DEVROOT}"/usr/lib/x86_64-linux-gnu/*.so; do
        [[ -L "$l" ]] || continue
        target="$(basename "$(readlink "$l")")"
        [[ -e "/usr/lib/x86_64-linux-gnu/${target}" ]] && ln -sfn "/usr/lib/x86_64-linux-gnu/${target}" "$l"
    done
    export PKG_CONFIG_PATH="${DEVROOT}/usr/lib/x86_64-linux-gnu/pkgconfig${PKG_CONFIG_PATH:+:${PKG_CONFIG_PATH}}"
    export CPPFLAGS="-I${DEVROOT}/usr/include ${CPPFLAGS:-}"
    export LDFLAGS="-L${DEVROOT}/usr/lib/x86_64-linux-gnu -Wl,-rpath-link,${DEVROOT}/usr/lib/x86_64-linux-gnu ${LDFLAGS:-}"
    # Its .pc requires libxml-2.0's dev files only for static linking: hand configure the flags.
    [[ -f "${DEVROOT}/usr/include/xkbcommon/xkbregistry.h" ]] && export \
        XKBREGISTRY_CFLAGS="-I${DEVROOT}/usr/include" \
        XKBREGISTRY_LIBS="-L${DEVROOT}/usr/lib/x86_64-linux-gnu -lxkbregistry"
fi

echo "[3/5] Configure"
mkdir -p "${WORK}/build"
cd "${WORK}/build"
../configure -q --prefix=/opt/wine-stable "${CONFIG_ARGS[@]}" --disable-tests \
    --with-wayland --with-vulkan --with-gstreamer --with-ffmpeg --with-pulse --with-alsa \
    --with-dbus --with-gnutls --with-usb --with-sdl --with-opencl --with-sane --with-gphoto \
    --without-oss --without-capi --without-netapi --without-pcap \
    CFLAGS="-O2 -g0" CROSSCFLAGS="${CROSS_CFLAGS}" > "${CONFIGURE_LOG}" 2>&1 \
    || { tail -30 "${CONFIGURE_LOG}"; exit 1; }
grep -E "^configure: (WARNING|OPTIONAL)" "${CONFIGURE_LOG}" | sed 's/^/  /' || true

echo "[4/5] Build (${JOBS} jobs)"
make -s -j"${JOBS}" > "${MAKE_LOG}" 2>&1 || { grep -E "error" "${MAKE_LOG}" | head -30; exit 1; }

echo "[5/5] Install into ${OUT}"
rm -rf "${OUT}"
make -s install DESTDIR="${OUT}" > /dev/null
if [[ -f "${ROOT_DIR}/os-builder/wine/gamingservices/gs_svc.c" ]]; then
    mkdir -p "${OUT}/opt/wine-stable/share/favoros"
    "${SERVICE_CC}" -O2 -municode -mwindows \
        -o "${OUT}/opt/wine-stable/share/favoros/gamingservices.exe" \
        "${ROOT_DIR}/os-builder/wine/gamingservices/gs_svc.c" -ladvapi32
fi
"${STRIP}" --strip-unneeded "${OUT}"/opt/wine-stable/lib/wine/${WINE_HOST}-unix/*.so "${OUT}"/opt/wine-stable/bin/wine* 2>/dev/null || true
echo "${WINE_TAG}+favoros $(git -C "${ROOT_DIR}" rev-parse --short HEAD 2>/dev/null)" > "${OUT}/opt/wine-stable/FAVOROS-BUILD"
"${OUT}/opt/wine-stable/bin/wine" --version 2>/dev/null || true
du -sh "${OUT}"
