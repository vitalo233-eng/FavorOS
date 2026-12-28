#!/usr/bin/env bash
# What the image takes of a finished build: stage.sh <out dir> <dist dir> x64|arm64
# The dist folder mirrors the system: opt/favor-browser, usr/bin, usr/share.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="$(readlink -f "$1")" DIST="$2" ARCH="$3"
STRIP="${OUT}/../../third_party/llvm-build/Release+Asserts/bin/llvm-strip"
[[ -x "${OUT}/chrome" ]] || { echo "ERROR: no finished build in ${OUT}" >&2; exit 1; }
rm -rf "${DIST}.new"
APP="${DIST}.new/opt/favor-browser"
mkdir -p "${APP}/locales"

bin() { "$STRIP" -o "${APP}/$2" "${OUT}/$1"; chmod 0755 "${APP}/$2"; }
bin chrome favor-browser
bin chrome_crashpad_handler chrome_crashpad_handler
for f in libEGL.so libGLESv2.so libvulkan.so.1 libvk_swiftshader.so lib/libc++.so; do
    [[ ! -f "${OUT}/${f}" ]] || { mkdir -p "$(dirname "${APP}/${f}")"; bin "$f" "$f"; }
done
for f in vk_swiftshader_icd.json icudtl.dat resources.pak chrome_100_percent.pak chrome_200_percent.pak \
    v8_context_snapshot.bin snapshot_blob.bin; do
    [[ ! -f "${OUT}/${f}" ]] || install -m 0644 "${OUT}/${f}" "${APP}/${f}"
done
# The languages of FavorOS and the variants of English and Spanish people really choose.
langs="$(sed -n 's/^Name\[\(.*\)\]=.*//p; s/^GenericName\[\(.*\)\]=.*/\1/p' "${HERE}/favor-browser.desktop" | tr _ -)"
for l in en-US en-GB es-419 pt-PT ${langs}; do
    [[ ! -f "${OUT}/locales/${l}.pak" ]] || install -m 0644 "${OUT}/locales/${l}.pak" "${APP}/locales/"
done
cp "${HERE}/VERSION" "${APP}/VERSION"

# The Widevine module, keys and marks of Google never get into the image.
if find "${APP}" -iname '*widevine*' | grep -q .; then echo "ERROR: Widevine is in the build" >&2; exit 1; fi

install -D -m 0755 "${HERE}/favor-browser.sh" "${DIST}.new/usr/bin/favor-browser"
install -D -m 0644 "${HERE}/favor-browser.desktop" "${DIST}.new/usr/share/applications/favor-browser.desktop"
install -D -m 0644 "${HERE}/branding/favor-browser.svg" "${DIST}.new/usr/share/icons/hicolor/scalable/apps/favor-browser.svg"
for z in 16 24 48 64 128 256; do
    install -D -m 0644 "${OUT}/../../chrome/app/theme/chromium/product_logo_${z}.png" \
        "${DIST}.new/usr/share/icons/hicolor/${z}x${z}/apps/favor-browser.png"
done

want="$([[ "$ARCH" == arm64 ]] && echo AArch64 || echo X86-64)"
readelf -h "${APP}/favor-browser" | grep -q "$want" || { echo "ERROR: the browser is not for ${ARCH}" >&2; exit 1; }
rm -rf "$DIST"; mv "${DIST}.new" "$DIST"
echo "  ${DIST}: $(du -sh "$DIST" | cut -f1), $(ls "${DIST}/opt/favor-browser/locales" | wc -l) languages"
