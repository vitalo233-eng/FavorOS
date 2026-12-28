#!/usr/bin/env bash
# The installer of Favor Boot for people's computers, one file for each system:
#   OUT/favor-boot-installer.exe   Windows 10 and later, x86_64 (needs mingw-w64)
#   OUT/favor-boot-installer       Linux with glibc 2.28 or later, x86_64 (needs zig and cargo-zigbuild)
#   os-builder/boot-installer.sh OUT
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
OUT="$1"; mkdir -p "$OUT"
P=favor-boot-installer
export CARGO_PROFILE_RELEASE_STRIP=symbols CARGO_PROFILE_RELEASE_LTO=thin
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/installer"
cargo build --release --target x86_64-pc-windows-gnu -p $P
cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.28 -p $P
cp "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/$P.exe" "$CARGO_TARGET_DIR/x86_64-unknown-linux-gnu/release/$P" "$OUT/"
# Nothing of the system but what every Linux has.
if readelf -d "$OUT/$P" | grep NEEDED | grep -vE 'lib(c|m|dl|pthread|gcc_s|rt)\.so|ld-linux'; then echo "a library that people may not have" >&2; exit 1; fi
(cd "$OUT" && sha256sum $P $P.exe > $P.sha256)
ls -l "$OUT"
