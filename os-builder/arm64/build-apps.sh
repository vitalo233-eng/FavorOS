#!/usr/bin/env bash
# FavorOS programs for arm64, cross-compiled on the x86_64 build PC against the arm64 build
# root: the same packages build-image.sh builds. Result: build/target-arm64/aarch64-…/release.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
SYS="${ARM64_ROOT:-${BUILD_DIR}/arm64-root}"
. "${ROOT_DIR}/os-builder/arm64/cross-env.sh"
export CARGO_TARGET_DIR="${BUILD_DIR}/target-arm64"
mapfile -t APPS < <(sed -n 's/^FAVOR_APPS=(\(.*\))$/\1/p' "${ROOT_DIR}/os-builder/build-image.sh" | tr ' ' '\n')
PK=(); for a in favor-exec favor-init favor-fwcore favor-comp "${APPS[@]}"; do PK+=(-p "$a"); done
cargo build --release --target "$T" --manifest-path "${ROOT_DIR}/Cargo.toml" "${PK[@]}" "$@"
# "Run as administrator" and "not responding" windows: programs of the shell crate.
cargo build --release --target "$T" --manifest-path "${ROOT_DIR}/Cargo.toml" -p favor-shell --bin favor-admin --bin favor-notresponding "$@"
ls "${CARGO_TARGET_DIR}/${T}/release" | grep -E '^favor' | grep -v '\.d$' | tr '\n' ' '; echo
