#!/usr/bin/env bash
# Downloads ready-made Linux components FavorOS reuses and unpacks them into
# build/extra-drivers (no root needed: apt-get download + dpkg -x):
#   - wireguard-tools (wg) for VPN
#   - espeak-ng for the screen reader
#   - libmpv2 and its codec/filter libraries for FavorOS Media
#   - printer-driver-cups-pdf for the «Print to PDF» printer
# Re-run after a distribution upgrade; build-image.sh picks the files up from there.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${ROOT_DIR}/build/extra-drivers"
WORK="${ROOT_DIR}/build/debs"
mkdir -p "$DEST" "$WORK"
cd "$WORK"

PKGS=(
  wireguard-tools
  espeak-ng libespeak-ng1 espeak-ng-data libpcaudio0 libsonic0
  libmpv2 libass9 libavfilter11 libplacebo360 libswscale9 libmujs3 libavdevice62 liblua5.2-0
  librubberband3 libzimg2 libsndio7.0 libsixel1 libxpresent1 libva-wayland2 libunibreak7 libbs2b0
  liblilv-0-0 libserd-0-0 libsord-0-0 libsratom-0-0 libzix-0-0 libmysofa1 libflite1 libvidstab1.2
  libopenal1 libraw1394-11 libavc1394-0 libiec61883-0 libdc1394-25 libfftw3-double3
  printer-driver-cups-pdf
)
for p in "${PKGS[@]}"; do
  ls "${p}"_*.deb >/dev/null 2>&1 || apt-get download "$p" >/dev/null 2>&1 || echo "  ! cannot download $p"
done
for d in *.deb; do
  dpkg -x "$d" "$DEST"
done
L="$DEST/usr/lib/x86_64-linux-gnu"
missing=$(LD_LIBRARY_PATH="$L" ldd "$L/libmpv.so.2" 2>/dev/null | grep "not found" || true)
if [[ -n "$missing" ]]; then
  echo "libmpv still misses:"; echo "$missing"; exit 1
fi
echo "extras ready in $DEST"
