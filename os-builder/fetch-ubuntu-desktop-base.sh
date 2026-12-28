#!/usr/bin/env bash
# Builds a clean, ABI-matched Ubuntu Desktop runtime layer into build/ubuntu-desktop-base
# using `apt-cache depends` + `apt-get download` + `dpkg -x` (no root required).
#
# Provides standard Ubuntu desktop shared libraries (Qt5/Qt6 + Wayland/XCB, GTK3/GTK4/Adwaita,
# Electron/Chromium deps, FUSE2, OpenCL/GLU/VA-API/VDPAU, SDL2, image/audio codecs, icon themes,
# GSettings schemas) without GNOME Shell, Snap, systemd, or docs/manpages.
#
# Cached in build/ubuntu-base-debs/ so subsequent runs finish in a few seconds.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
DEBS_DIR="${ROOT_DIR}/build/ubuntu-base-debs"
DEST="${ROOT_DIR}/build/ubuntu-desktop-base"
STAMP="${DEST}/.ubuntu-base-version"
mkdir -p "${DEBS_DIR}"

# Core desktop runtime meta-set covering GTK3/4, Qt5/6, Electron/CEF, AppImages, games & pro apps.
SEED_PKGS=(
  # Qt 5 & Qt 6 (Telegram, OBS, Blender/Kdenlive helpers, qBittorrent, AppImages)
  libqt5core5t64 libqt5gui5t64 libqt5widgets5t64 libqt5svg5 libqt5network5t64
  libqt5dbus5t64 libqt5opengl5t64 libqt5x11extras5 libqt5waylandclient5 qtwayland5 qt5-gtk-platformtheme
  libqt6core6t64 libqt6gui6 libqt6widgets6 libqt6svg6 libqt6network6
  libqt6dbus6 libqt6opengl6 libqt6waylandclient6 qt6-wayland qt6-qpa-plugins qt6-gtk-platformtheme

  # GTK 3 / GTK 4 / Adwaita / GNOME desktop integration
  libgtk-3-0t64 libgtk-4-1 libadwaita-1-0 libsecret-1-0 libnotify4
  libcanberra0 libcanberra-gtk3-0 libcanberra-gtk3-module
  libayatana-appindicator3-1 libdbusmenu-glib4 libdbusmenu-gtk3-4
  gsettings-desktop-schemas hicolor-icon-theme adwaita-icon-theme adwaita-icon-theme-legacy

  # Electron / Chromium / CEF / Steam runtime deps
  libnss3 libnspr4 libgbm1 libatk1.0-0t64 libatk-bridge2.0-0t64 libatspi2.0-0t64
  libxss1 libxtst6 libxcomposite1 libxdamage1 libxrandr2 libxshmfence1
  libxkbcommon-x11-0 libxcb-cursor0 libxcb-icccm4 libxcb-image0 libxcb-keysyms1
  libxcb-render-util0 libxcb-xinerama0 libxcb-xkb1 libxcb-shape0 libxcb-randr0
  libasound2t64 libcups2t64 libpci3

  # AppImages, creative/pro apps (DaVinci Resolve, Blender, GIMP, OBS), games & codecs
  libfuse2t64 libglu1-mesa ocl-icd-libopencl1 libapr1t64 libaprutil1t64
  libtbb12 libva2 libva-drm2 libva-x11-2 libvdpau1
  libsdl2-2.0-0 libsdl3-0 libsdl2-image-2.0-0 libsdl2-mixer-2.0-0 libsdl2-ttf-2.0-0
  libportaudio2 libopenal1
  libarchive13t64 libxslt1.1 libwebp7 libwebpmux3 libwebpdemux2
  libtiff6 liblcms2-2 libraw23t64 libheif1 libavif16 libmagic1t64
  libyaml-0-2 libjson-c5 libunwind8 xdg-utils
)

# Resolve only packages that exist in the current Ubuntu release, plus their library dependencies.
echo "==> Resolving Ubuntu desktop runtime dependency graph..."
RESOLVED_LIST="$(mktemp)"
trap 'rm -f "${RESOLVED_LIST}"' EXIT

EXISTING_SEEDS=()
for p in "${SEED_PKGS[@]}"; do
  if apt-cache show "$p" >/dev/null 2>&1; then
    EXISTING_SEEDS+=("$p")
  else
    echo "  (skip unavailable package: $p)"
  fi
done

apt-cache depends --recurse --no-recommends --no-suggests --no-conflicts \
  --no-breaks --no-replaces --no-enhances "${EXISTING_SEEDS[@]}" 2>/dev/null \
  | awk '
      /^[A-Za-z0-9][A-Za-z0-9+.-]*$/ { print $1; next }
      /^[[:space:]]*(\|)?(Pre)?Depends:[[:space:]]+/ {
        pkg=$NF
        if (pkg !~ /^</) print pkg
      }
    ' \
  | sort -u \
  | grep -Ev '^(systemd|libsystemd-shared|snapd|linux-|initramfs|grub|dpkg|apt|perl$|perl-modules|gcc-|g\+\+-|cpp-|clang|llvm|mesa-vulkan|mesa-va|libllvm|libgl1-mesa-dri|libgallium|python3|tzdata|locales$|libc-bin|libc6$|libc-gconv|libjack|base-files|coreutils|bash|dash|util-linux|mount|login|passwd|adduser|debconf|ucf|sensible-utils|whiptail|dialog|dbus$|dbus-user-session|dbus-daemon|pipewire|wireplumber|pulseaudio|xdg-desktop-portal|cups-daemon|cups-core|avahi|network-manager|wpasupplicant|bluez|polkit|udisks|upower|colord|gnome-|xfconf|libxfconf|libxfce4util|turnstile|dbus-broker|kio|kinit|plasma-|firefox|thunderbird|libreoffice|fonts-noto-cjk|fonts-noto-color-emoji)' \
  > "${RESOLVED_LIST}"

PKG_COUNT="$(wc -l < "${RESOLVED_LIST}")"
SEED_HASH="$(cat "${RESOLVED_LIST}" "${BASH_SOURCE[0]}" | sha256sum | awk '{print $1}')"

if [[ -f "${STAMP}" && "$(cat "${STAMP}")" == "${SEED_HASH}" && -d "${DEST}/usr/lib/$(uname -m)-linux-gnu" ]]; then
  echo "==> Ubuntu desktop base already up to date (${PKG_COUNT} packages, $(du -sh "${DEST}" | awk '{print $1}'))."
  exit 0
fi

echo "==> Downloading ${PKG_COUNT} Ubuntu desktop runtime packages into ${DEBS_DIR}..."
cd "${DEBS_DIR}"
TO_FETCH=()
while IFS= read -r pkg; do
  [[ -n "${pkg}" ]] || continue
  # Skip already cached .deb for this package name (exact prefix `pkg_`).
  if ! compgen -G "${pkg}_*.deb" >/dev/null 2>&1; then
    TO_FETCH+=("${pkg}")
  fi
done < "${RESOLVED_LIST}"

if [[ "${#TO_FETCH[@]}" -gt 0 ]]; then
  echo "  -> Fetching ${#TO_FETCH[@]} new .deb package(s)..."
  # Download in batches of 40 so one missing virtual package never aborts the rest.
  i=0
  while [[ $i -lt ${#TO_FETCH[@]} ]]; do
    batch=("${TO_FETCH[@]:$i:40}")
    apt-get download "${batch[@]}" >/dev/null 2>&1 || {
      for single in "${batch[@]}"; do
        apt-get download "${single}" >/dev/null 2>&1 || echo "  ! cannot download ${single}"
      done
    }
    i=$((i + 40))
  done
fi

echo "==> Extracting runtime files into ${DEST}..."
. "${ROOT_DIR}/os-builder/lib.sh"
empty_case_dir "${DEST}.tmp"

while IFS= read -r pkg; do
  [[ -n "${pkg}" ]] || continue
  for deb in "${DEBS_DIR}/${pkg}"_*.deb; do
    [[ -f "${deb}" ]] || continue
    dpkg -x "${deb}" "${DEST}.tmp" || echo "  ! cannot unpack ${deb##*/}" >&2
    break
  done
done < "${RESOLVED_LIST}"

# Keep runtime libraries, Qt/GTK plugins, schemas, MIME, icons, and xdg helpers;
# strip docs, manpages, static libs, headers, systemd units, and bloated locales.
find "${DEST}.tmp/usr/share/doc" ! -type d ! -name copyright -delete  # the licences go into the image
rm -rf \
  "${DEST}.tmp/usr/share/man" \
  "${DEST}.tmp/usr/share/info" \
  "${DEST}.tmp/usr/share/lintian" \
  "${DEST}.tmp/usr/share/bug" \
  "${DEST}.tmp/usr/share/gtk-doc" \
  "${DEST}.tmp/usr/share/texmf" \
  "${DEST}.tmp/usr/libexec/libselinux" \
  "${DEST}.tmp/usr/include" \
  "${DEST}.tmp/lib/systemd" \
  "${DEST}.tmp/usr/lib/systemd" \
  "${DEST}.tmp/etc/systemd" \
  "${DEST}.tmp/var"

find "${DEST}.tmp" -type f \( -name '*.a' -o -name '*.la' \) -delete 2>/dev/null || true

# Retain only core FavorOS locale catalogs (en, ru, uk, de, fr, es, pl, zh, ja, ko) to keep ISO lean.
if [[ -d "${DEST}.tmp/usr/share/locale" ]]; then
  find "${DEST}.tmp/usr/share/locale" -mindepth 1 -maxdepth 1 -type d \
    ! -regex '.*/\(en.*\|ru.*\|uk.*\|de.*\|fr.*\|es.*\|pl.*\|zh.*\|ja.*\|ko.*\)' \
    -exec rm -rf {} + 2>/dev/null || true
fi

# Never ship raw binaries that conflict with FavorOS's own init/shell/portal/dbus/mount stack.
rm -rf "${DEST}.tmp/sbin" "${DEST}.tmp/usr/sbin" "${DEST}.tmp/etc/init.d" "${DEST}.tmp/etc/cron"*
rm -f "${DEST}.tmp/usr/bin/dbus-broker"* "${DEST}.tmp/usr/bin/user-session-migration"

echo "${SEED_HASH}" > "${DEST}.tmp/.ubuntu-base-version"
rm -rf "${DEST}"
mv "${DEST}.tmp" "${DEST}"

echo "==> Ubuntu desktop runtime base ready in ${DEST} ($(du -sh "${DEST}" | awk '{print $1}'), ${PKG_COUNT} packages)."
