#!/usr/bin/env bash
# Downloads ready-made Linux components FavorOS reuses and unpacks them into
# build/extra-drivers (no root needed: apt-get download + dpkg -x):
#   - wireguard-tools (wg) for VPN
#   - espeak-ng for the screen reader
#   - libmpv2 and its codec/filter libraries for FavorOS Media
#   - printer-driver-cups-pdf for the «Print to PDF» printer
#   - GStreamer with the plugins Wine plays video and audio through (Media Foundation,
#     DirectShow): demuxers (MP4, MKV, AVI, Ogg), parsers and FFmpeg decoders (gst-libav)
#   - 7-Zip with its RAR decoder (7zip-rar, unRAR licence: free to use and pass on, unpacks only)
#   - translations of GTK, libadwaita and GLib for every interface language (i18n/languages.tsv)
#   - fprintd and libfprint for fingerprint readers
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
. "${ROOT_DIR}/os-builder/lib.sh"
mkdir -p "$WORK"; case_dir "$DEST"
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
  go-mtpfs
  zip 7zip 7zip-rar
  desktop-file-utils
  wl-clipboard
  fprintd libfprint-2-2 libfprint-2-tod1 libgusb2a
  xdg-desktop-portal-wlr libinih1
  libgstreamer1.0-0 libgstreamer-plugins-base1.0-0 libgstreamer-plugins-bad1.0-0
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav
  liba52-0.7.4 libmpeg2-4 libfaad2 libopenh264-8 libnice10 libvo-aacenc0
  libv4l-0t64 libv4lconvert0t64
  libsane1 libsane-hpaio libgphoto2-6t64 libgphoto2-port12t64
  pipewire-jack libspa-0.2-jack
  smartmontools e2fsprogs dosfstools ntfs-3g libntfs-3g90 exfatprogs btrfs-progs xfsprogs liburcu8t64 libdevmapper1.02.1 f2fs-tools jfsutils nilfs-tools udftools hfsprogs
  libheif-plugin-dav1d libheif-plugin-libde265 libde265-0
)
# Hardware video of browsers (VA-API) for NVIDIA; the drivers for AMD come with Mesa. Not here:
# intel-media-va-driver, the graphics process of Favor Browser crashes with it (tasks/91).
[[ "$(uname -m)" != x86_64 ]] || PKGS+=(nvidia-vaapi-driver)
for p in "${PKGS[@]}"; do
  ls "${p}"_*.deb >/dev/null 2>&1 || apt-get download "$p" >/dev/null 2>&1 || echo "  ! cannot download $p"
done
unpack_debs "$WORK" "$DEST" "${PKGS[@]}"
# Translations: the four catalogues out of each language pack (there is none for some languages).
while IFS=$'\t' read -r code _; do
  [[ -z "$code" || "$code" == \#* || "$code" == en ]] && continue
  case "$code" in zh_CN) p=zh-hans ;; zh_TW) p=zh-hant ;; *) p="${code%%_*}" ;; esac
  p="language-pack-gnome-${p}-base"
  ls "${p}"_*.deb >/dev/null 2>&1 || apt-get download "$p" >/dev/null 2>&1 || { echo "  ! no translations of GTK for ${code}"; continue; }
  dpkg-deb --fsys-tarfile "$(ls "${p}"_*.deb | sort -V | tail -1)" | tar -x -C "$DEST" --no-same-owner --wildcards --no-anchored \
    'LC_MESSAGES/gtk30.mo' 'LC_MESSAGES/gtk40.mo' 'LC_MESSAGES/libadwaita.mo' 'LC_MESSAGES/glib20.mo' 2>/dev/null \
    || true  # not every pack has all four
done < "${ROOT_DIR}/i18n/languages.tsv"
L="$DEST/usr/lib/$(uname -m)-linux-gnu"
missing=$(LD_LIBRARY_PATH="$L" ldd "$L/libmpv.so.2" 2>/dev/null | grep "not found" || true)
if [[ -n "$missing" ]]; then
  echo "libmpv still misses:"; echo "$missing"; exit 1
fi
# wine-mono / wine-gecko: the versions the packaged Wine itself asks for, else those of 11.x.
WINE_SHARE="${ROOT_DIR}/build/win32-runtime/usr/share/wine"
MONO_VER=11.3.0
GECKO_VER=2.47.4
CPL="$(find "${ROOT_DIR}"/build/{wine-favor,win32-runtime}/opt/wine-stable/lib/wine/*-windows -name appwiz.cpl 2>/dev/null | head -1 || true)"
if [[ -n "$CPL" ]]; then
  asked() { tr -d '\0' < "$CPL" | grep -aoE "wine-$1-[0-9]+(\.[0-9]+)+" | head -1 | sed "s/^wine-$1-//"; }
  MONO_VER="$(asked mono)"; GECKO_VER="$(asked gecko)"
  [[ -n "$MONO_VER" && -n "$GECKO_VER" ]] || { echo "ERROR: $CPL names no wine-mono or wine-gecko" >&2; exit 1; }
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
# On arm64 build-win32.sh puts the archive with the arm64 half; the x86 one would stand in its way.
[[ "$(dpkg --print-architecture)" == arm64 ]] || \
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
[[ "$(dpkg --print-architecture)" == arm64 ]] || \
  fetch_file "https://dl.winehq.org/wine/wine-mono/${MONO_VER}/wine-mono-${MONO_VER}-x86.msi" "$WINE_SHARE/mono"
fetch_file "https://dl.winehq.org/wine/wine-gecko/${GECKO_VER}/wine-gecko-${GECKO_VER}-x86_64.msi" "$WINE_SHARE/gecko"
fetch_file "https://dl.winehq.org/wine/wine-gecko/${GECKO_VER}/wine-gecko-${GECKO_VER}-x86.msi" "$WINE_SHARE/gecko"
echo "extras ready in $DEST"
