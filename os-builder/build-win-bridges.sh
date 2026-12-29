#!/usr/bin/env bash
# The Windows side of the driver bridges (serial ports, printers, network cards, sound cards of
# Windows drivers) into build/win-bridges. CC: the MinGW compiler for the image's architecture.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${BUILD_DIR:-${ROOT_DIR}/build}/win-bridges"
CC="${CC:-x86_64-w64-mingw32-gcc}"
command -v "${CC}" >/dev/null || { echo "ERROR: ${CC} is not installed (gcc-mingw-w64)" >&2; exit 1; }
mkdir -p "${OUT}"
bridge() { "${CC}" -municode -O2 -s -o "${OUT}/$1.exe" "${ROOT_DIR}/os-builder/windows-tools/$1.c" "${@:2}"; }
bridge favor-combridge
bridge favor-netbridge
bridge favor-printbridge -lwinspool -lgdiplus -lgdi32
bridge favor-audiobridge -lsetupapi -lntdll -lksguid
# Not a bridge: the menus of shell extensions, for Favor Files.
bridge favor-shellmenu -lole32 -lshell32 -luuid -lgdi32
