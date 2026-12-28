#!/usr/bin/env bash
# Favor Browser: Chromium at a pinned version with FavorOS patches, for x64 and arm64.
#   os-builder/browser/build.sh [fetch|patch|build|stage|export]…   default: fetch patch build stage
#   ARCH=x64|arm64   KIND=release|dev   FAVOR_BROWSER_DIR=…   JOBS=…
# Sources (about 40 GB) and results stay outside the repository. No root is needed.
#   fetch   sources and Google's pinned compilers of this version, without history
#   patch   branch "favor-browser" = the version's tag + overlay/ (our own files) + patches/
#   build   out/<kind>-<arch>
#   stage   build/favor-browser/<x86_64|aarch64> (or FAVOR_BROWSER_DIST), what the image takes
#   export  writes the branch back to patches/ and overlay/ (after work in the source tree)
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${HERE}/../.." && pwd)"
VER="$(cat "${HERE}/VERSION")"
ARCH="${ARCH:-x64}"
KIND="${KIND:-release}"
W="${FAVOR_BROWSER_DIR:-${HOME}/wili/browser}"
SRC="${W}/src"
OUT="out/${KIND}-${ARCH}"
DIST="${FAVOR_BROWSER_DIST:-${ROOT_DIR}/build/favor-browser/$([[ "$ARCH" == arm64 ]] && echo aarch64 || echo x86_64)}"
export PATH="${W}/depot_tools:${PATH}" DEPOT_TOOLS_METRICS=0 DEPOT_TOOLS_UPDATE=0
STEPS=("$@"); (( $# )) || STEPS=(fetch patch build stage)
# Commits of the source tree are local and carry no person.
G=(git -C "${SRC}" -c user.name=favoros -c user.email=build@favoros -c core.autocrlf=false)

fetch() {
    mkdir -p "$W"
    local free; free="$(df --output=avail -BG "$W" | tail -1 | tr -dc 0-9)"
    if [[ ! -d "${SRC}/.git" ]] && (( free < 100 )); then
        echo "ERROR: ${W} needs 100 GB, ${free} are free" >&2; exit 1
    fi
    [[ -d "${W}/depot_tools" ]] || git clone -q --depth 1 https://chromium.googlesource.com/chromium/tools/depot_tools.git "${W}/depot_tools"
    [[ -f "${W}/depot_tools/python3_bin_reldir.txt" ]] || "${W}/depot_tools/ensure_bootstrap"
    if [[ -d "${SRC}/.git" ]]; then "${G[@]}" am --abort 2>/dev/null || true; "${G[@]}" checkout -qf --detach; fi
    cat > "${W}/.gclient" <<GC
solutions = [
  {
    "name": "src",
    "url": "https://chromium.googlesource.com/chromium/src.git@refs/tags/${VER}",
    "managed": False,
    "custom_deps": {},
    "custom_vars": { "checkout_pgo_profiles": True },
  },
]
target_cpu = ["x64", "arm64"]
GC
    (cd "$W" && gclient sync --no-history --shallow --nohooks -D -f -j "${JOBS:-16}")
    (cd "$W" && gclient runhooks)
    [[ "$(. <(tr -d '\r' < "${SRC}/chrome/VERSION"); echo "${MAJOR}.${MINOR}.${BUILD}.${PATCH}")" == "$VER" ]] ||
        { echo "ERROR: the sources are not ${VER}" >&2; exit 1; }
    "${G[@]}" tag -f favor-base HEAD >/dev/null
}

patch_tree() {
    "${G[@]}" am --abort 2>/dev/null || true
    "${G[@]}" checkout -qfB favor-browser favor-base
    rm -rf "${SRC}/favor"
    cp -a "${HERE}/overlay/favor" "${SRC}/favor"
    "${G[@]}" add -f favor
    "${G[@]}" commit -qm "overlay"
    shopt -s nullglob
    local p=("${HERE}"/patches/*.patch)
    (( ${#p[@]} == 0 )) || "${G[@]}" am -q --3way --keep-non-patch "${p[@]}"
}

export_tree() {
    [[ -z "$("${G[@]}" status --porcelain --untracked-files=no)" ]] || { echo "ERROR: commit the source tree first" >&2; exit 1; }
    rm -rf "${HERE}/overlay/favor"; mkdir -p "${HERE}/overlay"
    cp -a "${SRC}/favor" "${HERE}/overlay/favor"
    rm -f "${HERE}"/patches/*.patch
    # Our own files live in overlay/, a patch holds only changes of Chromium's.
    "${G[@]}" format-patch -q --zero-commit --no-signature --no-numbered --no-stat -o "${HERE}/patches" favor-base..favor-browser -- . ':!favor'
}

build() {
    mkdir -p "${SRC}/${OUT}"
    { echo "target_cpu = \"${ARCH}\""; cat "${HERE}/args/common.gn" "${HERE}/args/${KIND}.gn"; } > "${SRC}/${OUT}/args.gn"
    (cd "$SRC" && gn gen "$OUT" --fail-on-unused-args)
    (cd "$SRC" && nice -n 10 autoninja ${JOBS:+-j "$JOBS"} -C "$OUT" favor:favor_browser ${TARGETS:-})
}

for s in "${STEPS[@]}"; do
    echo "== Favor Browser ${VER} ${ARCH} ${KIND}: ${s}"
    case "$s" in
        fetch) fetch ;;
        patch) patch_tree ;;
        build) build ;;
        stage) "${HERE}/stage.sh" "${SRC}/${OUT}" "$DIST" "$ARCH" ;;
        export) export_tree ;;
        *) echo "unknown step ${s}" >&2; exit 2 ;;
    esac
done
