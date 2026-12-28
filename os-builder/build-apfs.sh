#!/usr/bin/env bash
# fsapfsmount and fsapfsinfo of libfsapfs (LGPL 3 or later): open disks of Mac computers (APFS), reading only.
#   build-apfs.sh [x86_64|aarch64]   -> build/apfs-<arch>/
# The package of Ubuntu is built without FUSE and cannot mount; versions before 2025 do not know FUSE 3.
# Another compiler for aarch64: CROSS=<prefix>; the system it is linked against is
# build/arm64-root (os-builder/make-root.sh arm64).
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="${1:-$(uname -m)}"
VERSION=20261030
SHA256=c727d23197af3f2c9e39618545c4719366633a666725b83be2a3214a48a11df5
URL="https://github.com/libyal/libfsapfs/releases/download/${VERSION}/libfsapfs-experimental-${VERSION}.tar.gz"
WORK="${ROOT_DIR}/build/apfs-work-${ARCH}"
DEST="${ROOT_DIR}/build/apfs-${ARCH}"
TAR="${ROOT_DIR}/build/libfsapfs-${VERSION}.tar.gz"

mkdir -p "${ROOT_DIR}/build"
[[ -f "$TAR" ]] || curl -sSfL --retry 3 -o "$TAR" "$URL"
echo "$SHA256  $TAR" | sha256sum -c --quiet
rm -rf "$WORK"; mkdir -p "$WORK/src" "$DEST"
tar xf "$TAR" -C "$WORK/src" --strip-components=1

STRIP=strip; host=()
if [[ "$ARCH" != "$(uname -m)" ]]; then
    CROSS="${CROSS:-${ARCH}-linux-gnu-}"
    SYSROOT="${SYSROOT-${ROOT_DIR}/build/arm64-root}"
    export CC="${CROSS}gcc${SYSROOT:+ --sysroot=${SYSROOT}}"
    host=(--host="${ARCH}-linux-gnu")
    command -v "${CROSS}strip" >/dev/null && STRIP="${CROSS}strip" || STRIP=true
    export PKG_CONFIG_LIBDIR="${SYSROOT}/usr/lib/${ARCH}-linux-gnu/pkgconfig:${SYSROOT}/usr/share/pkgconfig" PKG_CONFIG_SYSROOT_DIR="$SYSROOT"
fi
# FUSE headers of this machine, or unpacked from the package when they are not installed.
if ! pkg-config --exists fuse3; then
    # The headers are the same for every machine.
    ( cd "$WORK" && apt-get download libfuse3-dev >/dev/null && dpkg -x libfuse3-dev*.deb fuse )
    inc="$WORK/fuse/usr/include/fuse3"
    lib=""
    for r in "${SYSROOT:-}" ""; do
        [[ -z "$lib" && -e "$r/usr/lib/${ARCH}-linux-gnu/libfuse3.so.4" ]] && lib="$r/usr/lib/${ARCH}-linux-gnu/libfuse3.so.4"
    done
    [[ -n "$lib" ]] || { echo "libfuse3.so.4 is needed"; exit 1; }
    export fuse3_CFLAGS="-I$inc -I$WORK/fuse/usr/include" CPPFLAGS="-I$inc -I$WORK/fuse/usr/include" fuse3_LIBS="$lib"
fi
cd "$WORK/src"
# "-p -" takes the password from the standard input: arguments are seen by everyone on the computer.
python3 - fsapfstools/fsapfsmount.c <<'PY'
import sys
p = sys.argv[1]
t = open(p).read()
at = "\tif( optind == argc )\n"
assert at in t
t = t.replace(at, """\tif( option_password != NULL && option_password[ 0 ] == '-' && option_password[ 1 ] == 0 )
\t{
\t\tstatic char password_line[ 1024 ];

\t\tif( fgets( password_line, sizeof( password_line ), stdin ) == NULL )
\t\t{
\t\t\treturn( EXIT_FAILURE );
\t\t}
\t\tpassword_line[ strcspn( password_line, "\\n" ) ] = 0;
\t\toption_password = password_line;
\t}
""" + at, 1)
if "#include <string.h>" not in t:
    t = t.replace("#include <common.h>", "#include <common.h>\n#include <string.h>", 1)
open(p, "w").write(t)
PY
# For another machine its configure does not ask pkg-config and then knows only the old FUSE.
python3 - configure <<'PY'
import sys
t = open(sys.argv[1]).read()
at = t.index("checking for fuse3 >= 3.0")
cond = 'test "x$cross_compiling" != "xyes" && '
i = t.rindex(cond, 0, at)
assert at - i < 400
open(sys.argv[1], "w").write(t[:i] + t[i + len(cond):])
PY
./configure "${host[@]}" --disable-shared --enable-static --enable-static-executables=no --without-openssl >"${WORK}.log" 2>&1 \
    || { tail -30 "${WORK}.log"; exit 1; }
grep -q "FUSE support: .*fuse3" "${WORK}.log" || { grep -i "fuse" "${WORK}.log" | tail; echo "no FUSE"; exit 1; }
make -j"$(nproc)" >>"${WORK}.log" 2>&1 || { grep -m20 -E "error:|undefined reference" "${WORK}.log" || tail -30 "${WORK}.log"; exit 1; }
cp fsapfstools/fsapfsmount fsapfstools/fsapfsinfo "$DEST/"
"$STRIP" "$DEST/fsapfsmount" "$DEST/fsapfsinfo"
cp COPYING.LESSER "$DEST/LICENSE"
echo "fsapfsmount for $ARCH is ready"
