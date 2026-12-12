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
# The kernel is built separately; rebuild it when its patches changed (0.6.22-0.6.24 shipped a
# kernel without kernel-patches/0001). A checksum, not mtimes: git archive resets those.
KERNEL="$ROOT_DIR/build/vmlinuz-favoros"
STAMP="$ROOT_DIR/build/.kernel-patches.sha256"
SUM="$(cat "$ROOT_DIR"/os-builder/kernel-patches/*.patch "$ROOT_DIR/os-builder/fetch-and-build-kernel.sh" | sha256sum | cut -d' ' -f1)"
if [[ ! -f "$KERNEL" || "$(cat "$STAMP" 2>/dev/null)" != "$SUM" ]]; then
    echo "== kernel patches changed: rebuilding the kernel"
    "$ROOT_DIR/os-builder/fetch-and-build-kernel.sh"
    echo "$SUM" > "$STAMP"
fi
"$ROOT_DIR/os-builder/build-image.sh"
"$ROOT_DIR/os-builder/build-iso.sh"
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
