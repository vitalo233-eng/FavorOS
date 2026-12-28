#!/usr/bin/env bash
# Runs a command inside a build root (make-root.sh) without root rights; programs of arm64 go
# through qemu-user. The source tree and build/ are visible at the same paths as outside, nothing
# else of the build machine is.
#   os-builder/enter-root.sh amd64|arm64 COMMAND [ARGS…]
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
ARCH="${1:-}"
shift || true
case "${ARCH}" in
    amd64) DEST="${AMD64_ROOT:-${BUILD_DIR}/amd64-root}" ;;
    arm64) DEST="${ARM64_ROOT:-${BUILD_DIR}/arm64-root}" ;;
    *) echo "usage: enter-root.sh amd64|arm64 COMMAND [ARGS…]" >&2; exit 2 ;;
esac
[[ -f "${DEST}/.favor-root" ]] || { echo "ERROR: run os-builder/make-root.sh ${ARCH} first" >&2; exit 1; }
RO=()
for d in "${FAVOR_PREBUILT:-}" "${FAVOR_BROWSER_DIST:-}"; do
    [[ -z "$d" ]] || RO+=(--ro-bind "$d" "$d")
done
# The sources of the Rust libraries: their licences go into the image.
CRATES="${CARGO_HOME:-$HOME/.cargo}/registry"
[[ -d "${CRATES}" ]] && RO+=(--ro-bind "${CRATES}" /root/.cargo/registry)
while IFS= read -r v; do RO+=(--setenv "${v%%=*}" "${v#*=}"); done < <(env | grep -E '^(FAVOR_|MEM=|ARCH_)' || true)
# Compression is the longest step and its result does not depend on the machine: use the PC's own
# mksquashfs (with its loader and libraries) instead of the emulated one.
if [[ "${ARCH}" == arm64 ]] && MK="$(type -P mksquashfs)"; then
    H="${BUILD_DIR}/host-tools"
    mkdir -p "${H}"
    cp -uL "${MK}" /lib64/ld-linux-x86-64.so.2 /usr/lib/x86_64-linux-gnu/libgcc_s.so.1 $(ldd "${MK}" | awk '$3 ~ /^\// {print $3}') "${H}/"
    printf '#!/bin/sh\nexec %s/ld-linux-x86-64.so.2 --library-path %s %s/mksquashfs "$@"\n' "${H}" "${H}" "${H}" > "${H}/mksquashfs-host"
    chmod +x "${H}/mksquashfs-host"
    RO+=(--setenv FAVOR_MKSQUASHFS "${H}/mksquashfs-host")
fi
# dtc and fdtoverlay come from the kernel build, for the PC as well.
D="${BUILD_DIR}/linux-arm64-out/scripts/dtc"
if [[ -x "$D/fdtoverlay" ]]; then
    H="${BUILD_DIR}/host-tools"
    mkdir -p "${H}/dtc"
    cp -uL /lib64/ld-linux-x86-64.so.2 $(ldd "$D/dtc" | awk '$3 ~ /^\// {print $3}') "${H}/"
    for t in dtc fdtoverlay; do
        cp -u "$D/$t" "${H}/dtc/$t.bin"
        printf '#!/bin/sh\nexec %s/ld-linux-x86-64.so.2 --library-path %s %s/dtc/%s.bin "$@"\n' "${H}" "${H}" "${H}" "$t" > "${H}/dtc/$t"
        chmod +x "${H}/dtc/$t"
    done
    RO+=(--setenv FAVOR_DTC "${H}/dtc/dtc")
fi
# TAR_OPTIONS: there is one user in here, and tar run by root fails to give files to another.
exec bwrap --bind "$DEST" / --dev /dev --proc /proc --tmpfs /run --tmpfs /tmp \
    --ro-bind /etc/resolv.conf /etc/resolv.conf \
    --bind "$ROOT_DIR" "$ROOT_DIR" --bind "$BUILD_DIR" "$BUILD_DIR" \
    --unshare-user --uid 0 --gid 0 --unshare-pid --die-with-parent \
    --clearenv --setenv HOME /root --setenv LC_ALL C.UTF-8 --setenv TERM dumb \
    --setenv TAR_OPTIONS --no-same-owner \
    --setenv PATH /usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    ${RO[@]+"${RO[@]}"} --chdir "$ROOT_DIR" "$@"
