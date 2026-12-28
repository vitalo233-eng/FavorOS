#!/usr/bin/env bash
# Puts Digitalis in place of AOSP's `frameworks/libs/binary_translation`: the same Berberis with an
# ARM64 guest, so that Android on x86_64 runs programs made only for ARM (`tasks/59-android.md` §59.10).
# Source: https://github.com/DigitalisX64/platform_frameworks_libs_binary_translation, Apache-2.0.
#
# Usage: os-builder/fetch-digitalis.sh [AOSP_DIR]

set -euo pipefail

AOSP_DIR="${1:-${AOSP_DIR:-$HOME/wili/aosp-favor/src}}"
URL="https://github.com/DigitalisX64/platform_frameworks_libs_binary_translation"
# Branch android17. The commit is pinned: another one gets in only after tests.
COMMIT="293807044be2ea9d714d6dd3a14dde50cddaf584"
DIR="${AOSP_DIR}/frameworks/libs/binary_translation"

if [[ "$(cat "${DIR}/.digitalis" 2>/dev/null)" == "${COMMIT}" ]]; then
    exit 0
fi
echo "==> Digitalis ${COMMIT:0:12}..."
tmp="$(mktemp -d "${AOSP_DIR}/../digitalis.XXXXXX")"
trap 'rm -rf "${tmp}"' EXIT
git init -q "${tmp}/src"
git -C "${tmp}/src" fetch -q --depth 1 "${URL}" "${COMMIT}"
git -C "${tmp}/src" checkout -q FETCH_HEAD
[[ "$(git -C "${tmp}/src" rev-parse HEAD)" == "${COMMIT}" ]]
echo "${COMMIT}" > "${tmp}/src/.digitalis"
# AOSP's own copy stays next to the tree, outside of what the build scans.
if [[ -d "${DIR}" && ! -f "${DIR}/.digitalis" ]]; then
    mv "${DIR}" "${AOSP_DIR}/../binary_translation.aosp"
else
    rm -rf "${DIR}"
fi
mv "${tmp}/src" "${DIR}"
