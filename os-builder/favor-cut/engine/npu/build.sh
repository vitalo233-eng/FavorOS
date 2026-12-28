#!/usr/bin/env bash
# build.sh OUT.so : the part for the neural module, by clang and lld alone. v68 runs on every later one as well.
set -euo pipefail
OUT="$(realpath -m "$1")"; cd "$(dirname "${BASH_SOURCE[0]}")"
CC="${HEXAGON_CC:-clang}" LD="${HEXAGON_LD:-ld.lld}" T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
F=(--target=hexagon -mcpu=hexagonv68 -mhvx -mhvx-length=128b -O3 -fPIC -G0 -ffreestanding -fno-builtin -fno-stack-protector -nostdlib
   -fvisibility=hidden -fno-strict-aliasing -Wall -Wextra -Wno-unused-function)
for f in net skel; do "$CC" "${F[@]}" -c $f.c -o "$T/$f.o"; done
# The module's loader wants every segment at a page of its own, in memory and in the file.
"$LD" -shared -soname "$(basename "$OUT")" --hash-style=sysv -z max-page-size=4096 -z norelro --no-rosegment -z separate-loadable-segments \
    -o "$OUT" "$T/net.o" "$T/skel.o"
