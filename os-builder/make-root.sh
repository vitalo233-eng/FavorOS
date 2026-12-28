#!/usr/bin/env bash
# Ubuntu root an image is built in: build-image.sh takes programs and libraries from the system it
# runs in, and that system is this one (packages.txt), whatever the build machine has. For arm64 it
# is also the sysroot FavorOS programs are cross-compiled against.
# Runs on the x86_64 build PC without root rights: needs mmdebstrap, for arm64 qemu-user-binfmt too.
#   os-builder/make-root.sh amd64|arm64 [DIR]    default: build/<arch>-root
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
. "${ROOT_DIR}/os-builder/lib.sh"
ARCH="${1:-}"
case "${ARCH}" in
    amd64) DEFAULT_MIRROR=http://archive.ubuntu.com/ubuntu ;;
    arm64) DEFAULT_MIRROR=http://ports.ubuntu.com/ubuntu-ports ;;
    *) echo "usage: make-root.sh amd64|arm64 [DIR]" >&2; exit 2 ;;
esac
DEST="${2:-${ROOT_DIR}/build/${ARCH}-root}"
SUITE="${SUITE:-$(. /etc/os-release; echo "$VERSION_CODENAME")}"
MIRROR="${MIRROR:-${DEFAULT_MIRROR}}"
mapfile -t PKGS < <(root_packages "${ARCH}")
SUM="$(printf '%s\n' "$SUITE" "${PKGS[@]}" | sha256sum | cut -d' ' -f1)"
[[ "$(cat "${DEST}/.favor-root" 2>/dev/null)" == "$SUM" ]] && { require_case "${DEST}"; echo "${ARCH} root is up to date: ${DEST}"; exit 0; }
[[ "${ARCH}" == amd64 || -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ]] || { echo "ERROR: install qemu-user-binfmt" >&2; exit 1; }
command -v mmdebstrap >/dev/null || { echo "ERROR: install mmdebstrap" >&2; exit 1; }
TAR="${DEST}.tar"
mkdir -p "$(dirname "$DEST")"
mmdebstrap --mode="${MMDEBSTRAP_MODE:-unshare}" --arch="${ARCH}" --variant=minbase \
    --components="main,restricted,universe,multiverse" \
    --aptopt='Acquire::Retries "5"' --dpkgopt=force-unsafe-io \
    --include="$(IFS=,; echo "${PKGS[*]}")" \
    "$SUITE" "$TAR" \
    "deb ${MIRROR} ${SUITE} main restricted universe multiverse" \
    "deb ${MIRROR} ${SUITE}-updates main restricted universe multiverse" \
    "deb ${MIRROR} ${SUITE}-security main restricted universe multiverse"
[[ ! -d "${DEST}.tmp" ]] || chmod -R u+rwX "${DEST}.tmp"
empty_case_dir "${DEST}.tmp"
# Unpacked as the building user: device nodes are provided by bwrap (enter-root.sh).
tar -xf "$TAR" -C "${DEST}.tmp" --no-same-owner --exclude='./dev/*'
chmod -R u+rwX "${DEST}.tmp"
# apt runs in it as the building user, who cannot become another one.
echo 'APT::Sandbox::User "root";' > "${DEST}.tmp/etc/apt/apt.conf.d/99favor"
echo "$SUM" > "${DEST}.tmp/.favor-root"
[[ -d "$DEST" ]] && { chmod -R u+rwX "$DEST"; rm -rf "$DEST"; }
mv "${DEST}.tmp" "$DEST"; rm -f "$TAR"
echo "${ARCH} root ready: ${DEST} ($(du -sh "$DEST" | cut -f1))"
