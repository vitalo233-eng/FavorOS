#!/bin/bash
# Image + ISO with the version from release.env, then the build number moves on
# (RELEASE.FIXES.BUILD: the next build gets BUILD+1). The bump is committed in the git
# repository FAVOR_VERSION_REPO (default: this tree, when it is a git checkout); a build tree
# copied without .git (rsync) passes the checkout it came from.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO="${FAVOR_VERSION_REPO:-$ROOT_DIR}"
. <(grep -E '^FAVOR_(VERSION|RELEASE_NAME)=' "$ROOT_DIR/release.env")
export FAVOR_VERSION FAVOR_RELEASE_NAME
echo "== FavorOS ${FAVOR_VERSION} ${FAVOR_RELEASE_NAME}"
# The root the image is taken from, and the parts fetched with its apt: like arm64/build.sh.
enter() { "$ROOT_DIR/os-builder/enter-root.sh" amd64 "$@"; }
"$ROOT_DIR/os-builder/make-root.sh" amd64
PARTS="$ROOT_DIR/build/.parts.sha256"
SUM="$(cat "$ROOT_DIR"/os-builder/{packages.txt,lib.sh,fetch-drivers.sh,fetch-nvidia.sh,fetch-extras.sh,fetch-ubuntu-desktop-base.sh} "$ROOT_DIR/i18n/languages.tsv" | sha256sum | cut -d' ' -f1)"
if [[ "$(cat "$PARTS" 2>/dev/null)" != "$SUM" ]]; then
    echo "== drivers, components and the desktop layer"
    enter apt-get update -q
    # fetch-drivers empties extra-drivers: it goes first.
    enter os-builder/fetch-drivers.sh
    enter os-builder/fetch-extras.sh
    enter os-builder/fetch-ubuntu-desktop-base.sh
    echo "$SUM" > "$PARTS"
fi
# The kernel is built separately; rebuild it when its patches changed (0.6.22-0.6.24 shipped a
# kernel without kernel-patches/0001). A checksum, not mtimes: git archive resets those.
KERNEL="$ROOT_DIR/build/vmlinuz-favoros"
STAMP="$ROOT_DIR/build/.kernel-patches.sha256"
SUM="$(cat "$ROOT_DIR"/os-builder/kernel-patches/*.patch "$ROOT_DIR/os-builder/config/favor-kernel.fragment" "$ROOT_DIR/os-builder/config/favor-kernel-pc.fragment" "$ROOT_DIR/os-builder/fetch-and-build-kernel.sh" | sha256sum | cut -d' ' -f1)"
if [[ ! -f "$KERNEL" || "$(cat "$STAMP" 2>/dev/null)" != "$SUM" ]]; then
    echo "== kernel patches changed: rebuilding the kernel"
    "$ROOT_DIR/os-builder/fetch-and-build-kernel.sh"
    echo "$SUM" > "$STAMP"
fi
[[ -x "$ROOT_DIR/build/gpu-bridge/virgl_test_server" ]] || "$ROOT_DIR/os-builder/build-gpu-bridge.sh"
[[ -x "$ROOT_DIR/build/oo7/oo7-daemon" ]] || "$ROOT_DIR/os-builder/build-oo7.sh"
"$ROOT_DIR/os-builder/build-document-portal.sh"
"$ROOT_DIR/os-builder/build-image.sh"
enter os-builder/build-iso.sh
# Old images are not kept: the new one replaces them.
find "$ROOT_DIR/build/" -maxdepth 1 -type f -name 'favoros-*-x86_64.iso' \
    ! -name "favoros-${FAVOR_VERSION}-x86_64.iso" -print -delete
if git -C "$REPO" rev-parse --git-dir >/dev/null 2>&1; then
    NEXT="$("$REPO/tools/version.sh" build)"
    [[ "$REPO" != "$ROOT_DIR" ]] && cp "$REPO/release.env" "$ROOT_DIR/release.env"
    git -C "$REPO" add release.env
    git -C "$REPO" -c user.name="$(git -C "$REPO" log -1 --format=%an)" -c user.email="$(git -C "$REPO" log -1 --format=%ae)" \
        commit -qm "Built FavorOS ${FAVOR_VERSION} ${FAVOR_RELEASE_NAME}; next build ${NEXT%% *}" -- release.env
    echo "== built ${FAVOR_VERSION}; next build: ${NEXT}"
else
    echo "== built ${FAVOR_VERSION} (no git repository to record the next build number)" >&2
fi
