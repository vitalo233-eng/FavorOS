#!/usr/bin/env bash
# curl.exe and tar.exe of Windows 10 and later (scripts and installers rely on them) from the same
# sources Microsoft takes: curl (its own licence, MIT-like) with the TLS of Windows, and bsdtar of
# libarchive (BSD) with zlib from Wine's tree. Static, 64- and 32-bit, into build/win-tools.
# Needs: gcc-mingw-w64 cmake ninja-build, and the Wine sources (os-builder/build-wine.sh).
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
BUILD_DIR="${BUILD_DIR:-${ROOT_DIR}/build}"
WINE_SRC="${WINE_SRC_CACHE:-${BUILD_DIR}/wine-src}/${WINE_TAG:-wine-11.23}"
DEST="${BUILD_DIR}/win-tools"
WORK="${BUILD_DIR}/win-tools-work"
CURL=8.24.0 CURL_SUM=fc2186817a3966cc99567da5d7284bcd5ed0538d654a634f666ebeeeebe4b174
ARCHIVE=3.8.12 ARCHIVE_SUM=eee4c0cd98fd69ca77fa1d8aaca8fc5ecbb93551f3f577ab4fa81cee86faa950
STAMP="${CURL_SUM} ${ARCHIVE_SUM} $(sha256sum < "$0")"
[[ "$(cat "$DEST/.version" 2>/dev/null)" != "$STAMP" ]] || { echo "Windows tools ready in $DEST"; exit 0; }

fetch() { # URL SUM
    local file="${BUILD_DIR}/cache/${1##*/}"
    if ! echo "$2  $file" | sha256sum -c --status 2>/dev/null; then
        mkdir -p "${file%/*}"
        curl -fL --proto =https --tlsv1.2 --retry 3 -o "$file.part" "$1"
        echo "$2  $file.part" | sha256sum -c --status || { echo "ERROR: ${file##*/} is not the expected file" >&2; exit 1; }
        mv "$file.part" "$file"
    fi
}
fetch "https://github.com/curl/curl/releases/download/curl-${CURL//./_}/curl-${CURL}.tar.xz" "$CURL_SUM"
fetch "https://github.com/libarchive/libarchive/releases/download/v${ARCHIVE}/libarchive-${ARCHIVE}.tar.xz" "$ARCHIVE_SUM"
[[ -d "${WINE_SRC}/.git" ]] || { echo "ERROR: no Wine sources in ${WINE_SRC}" >&2; exit 1; }

rm -rf "$WORK" "$DEST.new"
mkdir -p "$WORK"
tar -C "$WORK" -xf "${BUILD_DIR}/cache/curl-${CURL}.tar.xz"
tar -C "$WORK" -xf "${BUILD_DIR}/cache/libarchive-${ARCHIVE}.tar.xz"
git -C "$WINE_SRC" archive HEAD libs/zlib | tar -x -C "$WORK"
Z="$WORK/libs/zlib"
echo '#include <stdlib.h>' > "$Z/gzguts.h"   # Wine leaves the .gz file functions out, nobody needs them here

for arch in x86_64:x64 i686:x32; do
    host="${arch%%:*}-w64-mingw32" out="$DEST.new/${arch##*:}" w="$WORK/${arch##*:}"
    mkdir -p "$out" "$w/zlib"
    (cd "$w/zlib" && "$host-gcc" -O2 -w -c "$Z"/*.c && "$host-ar" rcs libz.a ./*.o)
    common=(-G Ninja -DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR="${arch%%:*}" -DCMAKE_C_COMPILER="$host-gcc"
        -DCMAKE_RC_COMPILER="$host-windres" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF
        -DCMAKE_EXE_LINKER_FLAGS=-static -DZLIB_INCLUDE_DIR="$Z" -DZLIB_LIBRARY="$w/zlib/libz.a"
        -DCMAKE_FIND_ROOT_PATH="/usr/$host" -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY)
    cmake -S "$WORK/curl-${CURL}" -B "$w/curl" "${common[@]}" -DCURL_USE_SCHANNEL=ON -DCURL_USE_LIBPSL=OFF \
        -DCURL_USE_LIBSSH2=OFF -DUSE_NGHTTP2=OFF -DUSE_LIBIDN2=OFF -DUSE_WIN32_IDN=ON -DCURL_BROTLI=OFF -DCURL_ZSTD=OFF \
        -DCURL_ZLIB=ON -DCURL_WINDOWS_SSPI=ON -DENABLE_UNICODE=ON -DBUILD_TESTING=OFF -DBUILD_LIBCURL_DOCS=OFF \
        -DBUILD_MISC_DOCS=OFF -DENABLE_CURL_MANUAL=OFF > "$w/curl.log"
    ninja -C "$w/curl" curl >> "$w/curl.log"
    cmake -S "$WORK/libarchive-${ARCHIVE}" -B "$w/tar" "${common[@]}" -DENABLE_TEST=OFF -DENABLE_CPIO=OFF -DENABLE_CAT=OFF \
        -DENABLE_UNZIP=OFF -DENABLE_OPENSSL=OFF -DENABLE_CNG=ON -DENABLE_LIBXML2=OFF -DENABLE_EXPAT=OFF \
        -DENABLE_WIN32_XMLLITE=ON -DENABLE_WERROR=OFF > "$w/tar.log"
    ninja -C "$w/tar" bsdtar >> "$w/tar.log"
    install -m 0755 "$w/curl/src/curl.exe" "$out/curl.exe"
    install -m 0755 "$w/tar/bin/bsdtar.exe" "$out/tar.exe"
    "$host-strip" "$out"/*.exe
done
install -m 0644 "$WORK/curl-${CURL}/COPYING" "$DEST.new/LICENSE.curl"
install -m 0644 "$WORK/libarchive-${ARCHIVE}/COPYING" "$DEST.new/LICENSE.libarchive"
install -m 0644 "$Z/LICENSE" "$DEST.new/LICENSE.zlib"
echo "$STAMP" > "$DEST.new/.version"
rm -rf "$DEST" "$WORK"
mv "$DEST.new" "$DEST"
echo "Windows tools ready in $DEST"
