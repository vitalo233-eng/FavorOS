#!/usr/bin/env bash
# Downloads ready-made Linux components FavorOS reuses and unpacks them into
# build/extra-drivers (no root needed: apt-get download + dpkg -x):
#   - wireguard-tools (wg) for VPN
#   - espeak-ng for the screen reader
#   - libmpv2 and its codec/filter libraries for FavorOS Media
#   - printer-driver-cups-pdf for the «Print to PDF» printer
#   - GStreamer with the plugins Wine plays video and audio through (Media Foundation,
#     DirectShow): demuxers (MP4, MKV, AVI, Ogg), parsers and FFmpeg decoders (gst-libav)
#   - util-linux-extra (hwclock: the hardware clock after network time sync)
#   - Cascadia Code/Mono (Microsoft, OFL): Consolas / console font replacement for Windows programs
#   - Inter, the interface font of FavorOS (Inter Display for large numbers such as clocks)
#   - metric-compatible fonts for Windows programs (Liberation = Arial/Times/Courier,
#     Carlito = Calibri, Caladea = Cambria, fonts-wine = Tahoma/Marlett …)
#   - wine-mono and wine-gecko (.NET Framework and the HTML engine for Windows programs) from
#     dl.winehq.org into build/win32-runtime/usr/share/wine, where Wine finds them itself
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
  fonts-liberation fonts-liberation2 fonts-crosextra-carlito fonts-crosextra-caladea fonts-wine
  fonts-inter fonts-cascadia-code
  util-linux-extra
  rclone
  zip 7zip
  desktop-file-utils
  xdg-desktop-portal-wlr libinih1
  libgstreamer1.0-0 libgstreamer-plugins-base1.0-0 libgstreamer-plugins-bad1.0-0
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav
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
# wine-mono / wine-gecko versions that match the packaged Wine (dlls/appwiz.cpl/addons.c).
WINE_SHARE="${ROOT_DIR}/build/win32-runtime/usr/share/wine"
MONO_VER=10.4.1
GECKO_VER=2.47.4
# FavorOS's own Wine (build-wine.sh) is newer: take the versions its sources ask for.
FAVOR_WINE_SRC="${ROOT_DIR}/build/wine-work/dlls/appwiz.cpl/addons.c"
if [[ -x "${ROOT_DIR}/build/wine-favor/opt/wine-stable/bin/wine" && -f "$FAVOR_WINE_SRC" ]]; then
  MONO_VER=$(sed -n 's/^#define MONO_VERSION "\(.*\)"/\1/p' "$FAVOR_WINE_SRC")
  GECKO_VER=$(sed -n 's/^#define GECKO_VERSION "\(.*\)"/\1/p' "$FAVOR_WINE_SRC")
fi
# Only the matching versions go into the image.
for d in "$WINE_SHARE"/mono/wine-mono-* "$WINE_SHARE"/gecko/wine-gecko-*; do
  [[ -e "$d" ]] || continue
  case "$(basename "$d")" in wine-mono-"$MONO_VER"*|wine-gecko-"$GECKO_VER"*) ;; *) rm -rf "$d" ;; esac
done
fetch_tar() { # url dest-dir
  local name; name="$(basename "$1")"
  [[ -d "$2/${name%.tar.xz}" ]] && return 0
  mkdir -p "$2"
  curl -fL --proto =https --tlsv1.2 --retry 3 -o "$WORK/$name" "$1" && tar -xJf "$WORK/$name" -C "$2" \
    || echo "  ! cannot fetch $1"
}
fetch_tar "https://dl.winehq.org/wine/wine-mono/${MONO_VER}/wine-mono-${MONO_VER}-x86.tar.xz" "$WINE_SHARE/mono"
fetch_tar "https://dl.winehq.org/wine/wine-gecko/${GECKO_VER}/wine-gecko-${GECKO_VER}-x86_64.tar.xz" "$WINE_SHARE/gecko"
fetch_tar "https://dl.winehq.org/wine/wine-gecko/${GECKO_VER}/wine-gecko-${GECKO_VER}-x86.tar.xz" "$WINE_SHARE/gecko"
# The installers too: Wine's add-on step (wineboot, mscoree) installs these silently; without
# them it opens a «download Wine Mono / Gecko» window — invisible during the background prefix
# set-up, where it then waits forever.
fetch_file() { # url dest-dir
  local name; name="$(basename "$1")"
  [[ -s "$2/$name" ]] && return 0
  mkdir -p "$2"
  curl -fL --proto =https --tlsv1.2 --retry 3 -o "$2/$name.part" "$1" && mv "$2/$name.part" "$2/$name" \
    || echo "  ! cannot fetch $1"
}
fetch_file "https://dl.winehq.org/wine/wine-mono/${MONO_VER}/wine-mono-${MONO_VER}-x86.msi" "$WINE_SHARE/mono"
fetch_file "https://dl.winehq.org/wine/wine-gecko/${GECKO_VER}/wine-gecko-${GECKO_VER}-x86_64.msi" "$WINE_SHARE/gecko"
fetch_file "https://dl.winehq.org/wine/wine-gecko/${GECKO_VER}/wine-gecko-${GECKO_VER}-x86.msi" "$WINE_SHARE/gecko"
echo "extras ready in $DEST"
