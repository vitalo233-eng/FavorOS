#!/usr/bin/env bash
# Builds favor-selftest and favor-selftest-win11 (64 and 32 bit) into $1 (default build/selftest).
# Needs gcc-mingw-w64 and g++-mingw-w64, or LLVM_MINGW=<folder of llvm-mingw>.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${1:-${here}/../../build/selftest}"
mkdir -p "${out}"
[[ -z "${LLVM_MINGW:-}" ]] || export PATH="${LLVM_MINGW}/bin:${PATH}"
common=(-O2 -w -municode -mconsole -static -D__USE_MINGW_ANSI_STDIO=0)
for a in x86_64:64 i686:32; do
    cc="${a%%:*}-w64-mingw32"; n="${a##*:}"
    "${cc}-gcc" "${common[@]}" -o "${out}/favor-selftest${n}.exe" "${here}/favor-selftest.c" \
        -ld3d11 -ld3d9 -ldxgi -ldsound -lwinmm -lmfplat -lmf -lmfuuid -ldwrite -ldxguid -luuid -lole32 -loleaut32 \
        -lws2_32 -lwinhttp -lgdi32 -luser32 -ladvapi32 -lbcrypt -lcrypt32 -lwbemuuid -lpsapi -lshell32 -liphlpapi
    "${cc}-g++" "${common[@]}" -std=c++20 -o "${out}/favor-selftest-win11-${n}.exe" "${here}/favor-selftest-win11.cpp" \
        -lmfreadwrite -lmfplat -lmf -lmfuuid -lole32 -loleaut32 -luuid -lwindowscodecs -lwinspool -ltaskschd -lwbemuuid \
        -lws2_32 -lshlwapi -lshell32 -ldwmapi -lwevtapi -lversion -lruntimeobject -ladvapi32 -luser32 -lgdi32 -lsapi 2>&1
done
ls -l "${out}"
