#!/usr/bin/env bash
# check.sh : the module's vector code gives to the last bit what plain C gives. Needs clang with the Hexagon target and qemu-hexagon.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"; T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
gcc -O3 -o "$T/c" net.c test.c
for v in 68 73; do
    clang --target=hexagon-unknown-linux-musl -mcpu=hexagonv$v -mhvx -mhvx-length=128b -O3 -ffreestanding -fno-builtin -nostdlib -static -fuse-ld=lld -o "$T/v$v" net.c test.c
    for s in "64 32" "70 34" "130 66" "320 180"; do
        a="$("$T/c" ../models/upscale-live.npu $s)" b="$(qemu-hexagon "$T/v$v" ../models/upscale-live.npu $s)"
        [[ -n "$a" && "$a" == "$b" ]] || { echo "FAIL v$v $s: $a, $b" >&2; exit 1; }
    done
    echo "ok v$v"
done
