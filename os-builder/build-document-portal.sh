#!/usr/bin/env bash
set -euo pipefail

# Builds xdg-document-portal from the distribution's own source package (its patches included)
# with os-builder/portal/*.patch on top: a program started in a folder that came through the file
# dialog keeps its working directory and the paths of its open files. PORTAL_ARCH=aarch64: cross-compiled for the arm64 image
# (os-builder/arm64/build.sh parts).
# Result: build/document-portal/<arch>/xdg-document-portal

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
PATCHES="${ROOT_DIR}/os-builder/portal"
ARCH=amd64; TRIPLET=x86_64-linux-gnu; CC=(gcc); STRIP=strip; SYS=""; ADMIN=/var/lib/dpkg
# The version of the root the image is taken from (make-root.sh).
[[ ! -d "${BUILD_DIR}/amd64-root" ]] || ADMIN="${BUILD_DIR}/amd64-root/var/lib/dpkg"
if [[ "${PORTAL_ARCH:-}" == aarch64 ]]; then
    SYS="$(readlink -f "${ARM64_ROOT:-${BUILD_DIR}/arm64-root}")"
    ARCH=arm64; TRIPLET=aarch64-linux-gnu; STRIP=aarch64-linux-gnu-strip; ADMIN="${SYS}/var/lib/dpkg"
    CC=(aarch64-linux-gnu-gcc "--sysroot=${SYS}" "-L${SYS}/usr/lib/${TRIPLET}" "-Wl,-rpath-link,${SYS}/usr/lib/${TRIPLET}")
    export PKG_CONFIG_SYSROOT_DIR="${SYS}" PKG_CONFIG_LIBDIR="${SYS}/usr/lib/${TRIPLET}/pkgconfig:${SYS}/usr/share/pkgconfig"
fi
VERSION="$(dpkg-query --admindir="${ADMIN}" -W -f '${Version}' xdg-desktop-portal)"
OUT="${BUILD_DIR}/document-portal/${ARCH}"
STAMP="${VERSION} $(cat "${PATCHES}"/*.patch "${BASH_SOURCE[0]}" | sha256sum | cut -d' ' -f1)"
[[ -x "${OUT}/xdg-document-portal" && "$(cat "${OUT}/stamp" 2>/dev/null)" == "${STAMP}" ]] && exit 0

W="${OUT}/work"
rm -rf "${W}"; mkdir -p "${W}/src" "${W}/gen" "${W}/dev"
cd "${W}"

# Source, checked against the .dsc, which is checked against the version here.
UPSTREAM="${VERSION%-*}"
POOL="${UBUNTU_POOL:-http://archive.ubuntu.com/ubuntu/pool}/main/x/xdg-desktop-portal"
DSC="xdg-desktop-portal_${VERSION}.dsc"
for f in "${DSC}" "xdg-desktop-portal_${UPSTREAM}.orig.tar.xz" "xdg-desktop-portal_${VERSION}.debian.tar.xz"; do
    curl -fsSL --retry 3 -o "$f" "${POOL}/${f}"
done
awk '/^Checksums-Sha256:/{s=1;next} /^[^ ]/{s=0} s{print $1"  "$3}' "${DSC}" | grep -E '\.tar\.xz$' | sha256sum -c --quiet
tar xJf "xdg-desktop-portal_${UPSTREAM}.orig.tar.xz" -C src --strip-components=1
tar xJf "xdg-desktop-portal_${VERSION}.debian.tar.xz" -C src
while read -r p; do [[ -z "$p" || "$p" == \#* ]] || patch -s -d src -p1 < "src/debian/patches/${p}"; done < src/debian/patches/series
for p in "${PATCHES}"/*.patch; do patch -s -d src -p1 < "$p"; done

# Headers the build machine may not have (the same for every processor).
(cd dev && apt-get download libfuse3-dev libjson-glib-dev >/dev/null && for d in *.deb; do dpkg -x "$d" .; done)

S="${W}/src"; G="${W}/gen"
cat > "${G}/config.h" <<C
#ifndef _GNU_SOURCE
#define _GNU_SOURCE 1
#endif
#define G_LOG_DOMAIN "xdg-desktop-portal"
#define DATADIR "/usr/share"
#define LIBEXECDIR "/usr/libexec"
#define LOCALEDIR "/usr/share/locale"
#define SYSCONFDIR "/etc"
#define GETTEXT_PACKAGE "xdg-desktop-portal"
#define PACKAGE_STRING "xdg-desktop-portal ${UPSTREAM%%+*}"
#define HAVE_RENAMEAT2 1
#define HAVE_SPLICE 1
#define HAVE_PIDFD_OPEN 1
#define HAVE_SYS_VFS_H 1
#define HAVE_SYS_MOUNT_H 1
#define HAVE_SYS_STATFS_H 1
#define HAVE_SYS_XATTR_H 1
#define HAVE_SYS_EXTATTR_H 0
#define HAVE_GEOCLUE 0
#define HAVE_LIBSYSTEMD 1
#define HAVE_GUDEV 0
C
printf '#define %s 1\n' HAVE_DECL_RENAMEAT2 HAVE_DECL_MEMFD_CREATE HAVE_DECL_COPY_FILE_RANGE HAVE_CLOSE_RANGE > "${G}/libglnx-config.h"
codegen() { # NAME PREFIX NAMESPACE XML…
    local n="$1" p="$2" ns="$3"; shift 3
    gdbus-codegen --interface-prefix "$p." --c-namespace "$ns" --generate-c-code "${G}/$n" "$@"
}
codegen permission-store-dbus org.freedesktop.impl.portal Xdg "${S}/data/org.freedesktop.impl.portal.PermissionStore.xml"
codegen document-portal-dbus org.freedesktop.portal XdpDbus \
    "${S}/data/org.freedesktop.portal.Documents.xml" "${S}/data/org.freedesktop.portal.FileTransfer.xml"
glib-mkenums --template /dev/stdin "${S}/src/xdp-app-info-private.h" > "${G}/xdp-enum-types.h" <<'T'
/*** BEGIN file-header ***/
#pragma once
#include <glib-object.h>
G_BEGIN_DECLS
/*** END file-header ***/
/*** BEGIN value-header ***/
GType @enum_name@_get_type (void);
#define @ENUMPREFIX@_TYPE_@ENUMSHORT@ (@enum_name@_get_type ())
/*** END value-header ***/
/*** BEGIN file-tail ***/
G_END_DECLS
/*** END file-tail ***/
T
glib-mkenums --template /dev/stdin "${S}/src/xdp-app-info-private.h" > "${G}/xdp-enum-types.c" <<'T'
/*** BEGIN file-header ***/
#include "config.h"
#include "xdp-enum-types.h"
#include "xdp-app-info-private.h"
/*** END file-header ***/
/*** BEGIN value-header ***/
GType @enum_name@_get_type (void)
{
  static gsize id = 0;
  if (g_once_init_enter (&id)) {
    static const G@Type@Value values[] = {
/*** END value-header ***/
/*** BEGIN value-production ***/
      { @VALUENAME@, "@VALUENAME@", "@valuenick@" },
/*** END value-production ***/
/*** BEGIN value-tail ***/
      { 0, NULL, NULL }
    };
    g_once_init_leave (&id, g_@type@_register_static ("@EnumName@", values));
  }
  return id;
}
/*** END value-tail ***/
T

D="${S}/document-portal"
"${CC[@]}" -std=gnu11 -D_GNU_SOURCE -O2 -g0 -fstack-protector-strong -D_FORTIFY_SOURCE=3 -ffunction-sections -fdata-sections -fPIE -pie -Wl,--gc-sections,-z,relro,-z,now \
    -DGLIB_VERSION_MIN_REQUIRED=GLIB_VERSION_2_72 -Wno-deprecated-declarations \
    -I"${G}" -I"${S}" -I"${D}" -I"${S}/src" -I"${S}/subprojects/libglnx" \
    -I"${W}/dev/usr/include/fuse3" -I"${W}/dev/usr/include/json-glib-1.0" \
    $(pkg-config --cflags gio-unix-2.0 libsystemd) \
    "${D}"/{document-portal,file-transfer,document-store,document-portal-fuse,permission-db}.c \
    "${D}"/gvdb/gvdb-{reader,builder}.c \
    "${S}"/src/xdp-app-info{,-flatpak,-host,-registry,-snap,-linyaps}.c \
    "${S}"/src/xdp-{sealed-fd,usb-query,utils}.c "${S}/src/sd-escape.c" \
    "${S}"/subprojects/libglnx/glnx-*.c "${G}"/*.c \
    -o "${W}/xdg-document-portal" \
    $(pkg-config --libs gio-unix-2.0 libsystemd) \
    "$(ls "${SYS}/usr/lib/${TRIPLET}"/libfuse3.so.[0-9]* | head -1)" "${SYS}/usr/lib/${TRIPLET}/libjson-glib-1.0.so.0"

[[ -n "${SYS}" ]] || "${W}/xdg-document-portal" --version | grep -q "${UPSTREAM%%+*}"
install -m 0755 "${W}/xdg-document-portal" "${OUT}/xdg-document-portal"
"${STRIP}" "${OUT}/xdg-document-portal"
echo "${STAMP}" > "${OUT}/stamp"
cd "${ROOT_DIR}"; rm -rf "${W}"
echo "[build-document-portal] ${OUT}/xdg-document-portal (${VERSION} + $(ls "${PATCHES}"/*.patch | wc -l) patch)"
