#!/usr/bin/env bash
# The arm64 image and ISO, built on the x86_64 PC: root → kernel → programs → components →
# image → ISO. Every step is skipped or incremental when its result is current.
# The browser takes hours and changes rarely: its step runs only by name, before the first image.
#   os-builder/arm64/build.sh [browser|kernel|apps|parts|win32|mesa|boards|image|iso]…   default: all
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
A="${ROOT_DIR}/os-builder/arm64"
B="$(readlink -f "${ROOT_DIR}/build")"
. "${ROOT_DIR}/os-builder/lib.sh"
enter() { "${ROOT_DIR}/os-builder/enter-root.sh" arm64 "$@"; }
STEPS=("$@"); (( $# )) || STEPS=(kernel apps parts win32 mesa boards image iso)
"${ROOT_DIR}/os-builder/make-root.sh" arm64
for s in "${STEPS[@]}"; do
    echo "== arm64: ${s}"
    case "$s" in
        kernel) "${A}/build-kernel.sh" ;;
        apps)   "${A}/build-apps.sh" ;;
        parts)
            enter apt-get update -q
            # fetch-drivers empties extra-drivers: it goes first.
            enter os-builder/fetch-drivers.sh
            enter os-builder/fetch-extras.sh
            enter os-builder/fetch-ubuntu-desktop-base.sh
            # What the TB323FU starts (devices/tb323fu/boot-kernel.sh) carries an initial system of its
            # own: a static BusyBox and the Wi-Fi rules for it.
            enter bash -c 'set -e; cd /tmp; apt-get download busybox-static; dpkg -x busybox-static_*.deb x
                rm -rf "$1"; install -D -m 0755 "$(find x -type f -name "busybox*" -path "*bin/*")" "$1/usr/bin/busybox"
                install -D -m 0644 -t "$1/lib/firmware" /lib/firmware/regulatory.db /lib/firmware/regulatory.db.p7s' \
                sh "${B}/arm64/runtime-stage"
            PORTAL_ARCH=aarch64 "${ROOT_DIR}/os-builder/build-document-portal.sh"
            OO7_ARCH=aarch64 "${ROOT_DIR}/os-builder/build-oo7.sh" ;;
        browser) ARCH=arm64 "${ROOT_DIR}/os-builder/browser/build.sh" ;;
        win32)  "${A}/build-win32.sh" ;;
        mesa)   "${A}/build-mesa.sh" ;;
        boards) # a board without its firmware at hand is left out
                case_dir "${B}/devices"
                if [[ -n "${PIANO_FIRMWARE:-}" && -n "${PIANO_PORT:-}" ]]; then "${A}/devices/piano/pack.sh"
                else echo "  - piano: PIANO_PORT and PIANO_FIRMWARE are not set"; fi
                if [[ -n "${CUPID_DUMP:-}" ]]; then "${A}/devices/cupid/pack.sh"
                else echo "  - cupid: CUPID_DUMP is not set"; fi
                if [[ -n "${TB323FU_FIRMWARE:-}" ]]; then "${A}/devices/tb323fu/pack.sh"
                else echo "  - tb323fu: TB323FU_FIRMWARE is not set"; fi
                if [[ -n "${TB321FU_FIRMWARE:-}" && -n "${TB321FU_GPU:-}" ]]; then "${A}/devices/tb321fu/pack.sh"
                else echo "  - tb321fu: TB321FU_FIRMWARE and TB321FU_GPU are not set"; fi ;;
        image)  FAVOR_PREBUILT="${B}/target-arm64/aarch64-unknown-linux-gnu/release" \
                    enter os-builder/build-image.sh ;;
        iso)    enter os-builder/build-iso.sh ;;
        *) echo "unknown step ${s}" >&2; exit 2 ;;
    esac
done
