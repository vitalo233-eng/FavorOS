#!/usr/bin/env bash
set -euo pipefail

# Builds complete standalone FavorOS images (version: release.env):
#   1. build/favor-initramfs.cpio.gz  — Tiny Stage-1 boot initramfs (switch_root -> SquashFS+OverlayFS)
#   2. build/favor-rootfs.sqsh        — Complete immutable OS userspace (favor-init, favoros, favor-comp,
#                                       FavorOS apps, favor_nt.ko, binfmt_pe.ko, Wine 10.0, DXVK 2.6,
#                                       VKD3D, Vulkan ICDs, fonts, bash + GNU command line, dhcpcd)
#   3. build/drive_c.img              — Persistent 512M ext4 Drive C:\ with kernel casefold

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
INITRAMFS_DIR="${BUILD_DIR}/initramfs-root"
ROOTFS_DIR="${BUILD_DIR}/rootfs-staging"
WIN32_STAGE="${BUILD_DIR}/win32-runtime"
EXTRA_DRIVERS="${BUILD_DIR}/extra-drivers"
INITRAMFS_IMG="${BUILD_DIR}/favor-initramfs.cpio.gz"
ROOTFS_SQSH="${BUILD_DIR}/favor-rootfs.sqsh"
DRIVE_C_IMG="${BUILD_DIR}/drive_c.img"

export PATH="${HOME}/.cargo/bin:${PATH}"

copy_deps() {
    local dest_root="$1"
    shift
    for bin in "$@"; do
        [[ -f "$bin" ]] || continue
        # Scripts (CUPS filters, …) are not ELF: ldd fails on them, which must not stop the build.
        { ldd "$bin" 2>/dev/null || true; } | awk '{
            for (i=1; i<=NF; i++) {
                if ($i ~ /^\//) print $i;
            }
        }' | sort -u | while read -r lib; do
            if [[ -f "$lib" ]]; then
                local dest_dir="${dest_root}$(dirname "$lib")"
                mkdir -p "$dest_dir"
                if [[ ! -f "${dest_root}${lib}" ]]; then
                    cp -L "$lib" "${dest_root}${lib}"
                fi
            fi
        done
    done
}

echo "[1/5] Building FavorOS Rust binaries (release)..."
cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" \
    -p favor-exec -p favor-init -p favor-fwcore -p favor-comp
COMP_BIN="${ROOT_DIR}/target/release/favor-comp"
# New FavorOS apps (Slint): Settings, Firewall, App Store, installer.
FAVOR_APPS=(favor-svc favor-box favor-pkg favor-tray favor-splash favor-settings favor-osk favor-clip favor-media favor-pdf favor-print favor-monitor favor-firewall favor-store favor-files favor-viewer favor-text favor-calc favor-help favor-portal favor-notifyd favor-install favor-terminal favor-remote)
cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" $(printf -- '-p %s ' "${FAVOR_APPS[@]}") \
    || echo "  ! some FavorOS apps did not build"
FAVOR_APP_BINS=()
for app in "${FAVOR_APPS[@]}" favor-picker favor-remoted; do
    [[ -f "${ROOT_DIR}/target/release/${app}" ]] && FAVOR_APP_BINS+=("${ROOT_DIR}/target/release/${app}")
done
SEATD_BIN="$(which seatd 2>/dev/null || true)"

FAVOR_BIN="${ROOT_DIR}/target/release/favor-win"
INIT_BIN="${ROOT_DIR}/target/release/favor-init"
FIREWALL_BIN="${ROOT_DIR}/target/release/favor-fwcore"
BUSYBOX_BIN="$(which busybox)"
MDADM_BIN="$(which mdadm)"
SFDISK_BIN="$(which sfdisk)"
MKFS_VFAT_BIN="$(which mkfs.vfat)"
MKFS_EXT4_BIN="$(which mkfs.ext4)"
BLKID_BIN="$(which blkid)"
EFIBOOTMGR_BIN="$(which efibootmgr 2>/dev/null || true)"

echo "[2/5] Assembling Stage-1 early-boot initramfs (with mdadm RAID auto-assembly + Live USB/ISO)..."
rm -rf "${INITRAMFS_DIR}"
mkdir -p "${INITRAMFS_DIR}"/{bin,sbin,etc,proc,sys,dev,run,tmp,mnt/ro,mnt/rw,mnt/installed,mnt/live,newroot,lib,lib64}

cp "${INIT_BIN}" "${INITRAMFS_DIR}/init"
chmod 0755 "${INITRAMFS_DIR}/init"
cp "${BUSYBOX_BIN}" "${INITRAMFS_DIR}/bin/busybox"
chmod 0755 "${INITRAMFS_DIR}/bin/busybox"
for applet in sh switch_root mount umount losetup ls cat mkdir mdev insmod poweroff reboot; do
    ln -sf busybox "${INITRAMFS_DIR}/bin/${applet}"
done
if [[ -f "${MDADM_BIN}" ]]; then
    cp "${MDADM_BIN}" "${INITRAMFS_DIR}/sbin/mdadm"
    chmod 0755 "${INITRAMFS_DIR}/sbin/mdadm"
fi
copy_deps "${INITRAMFS_DIR}" "${INIT_BIN}" "${BUSYBOX_BIN}" "${MDADM_BIN}"

(
    cd "${INITRAMFS_DIR}"
    find . -print0 | cpio --null -ov --format=newc 2>/dev/null | gzip -9 > "${INITRAMFS_IMG}"
)

echo "[3/5] Assembling Stage-2 standalone FavorOS RootFS..."
rm -rf "${ROOTFS_DIR}"
mkdir -p "${ROOTFS_DIR}"/{bin,sbin,root,boot/live,usr/bin,usr/sbin,usr/lib/x86_64-linux-gnu,usr/share/favoros/demos,usr/share/fonts/truetype/dejavu,usr/share/vulkan/icd.d,usr/share/vulkan/implicit_layer.d,usr/share/glvnd/egl_vendor.d,usr/share/egl/egl_external_platform.d,usr/share/dbus-1/system.d,usr/share/misc,etc/fonts/conf.d,etc/dbus-1/system.d,etc/modprobe.d,proc,sys,dev/pts,dev/shm,run,tmp,var/lib/favoros,var/lib/dbus,var/lib/bluetooth,lib,lib64,lib/modules/favoros,opt/favoros/runtime}

# Stage-2 marker & OS metadata
touch "${ROOTFS_DIR}/etc/favor-stage2"
echo "57696e4f533035303030303030303031" > "${ROOTFS_DIR}/etc/machine-id"
ln -sf /etc/machine-id "${ROOTFS_DIR}/var/lib/dbus/machine-id"
# Version and release name: release.env (RELEASE.FIXES.BUILD), overridable from the environment.
[[ -f "${ROOT_DIR}/release.env" ]] && . <(grep -E '^FAVOR_(VERSION|RELEASE_NAME)=' "${ROOT_DIR}/release.env" | sed 's/^/: ${/; s/=/:=/; s/$/}/')
FAVOR_VER="${FAVOR_VERSION:-0.6.0}"
FAVOR_NAME="${FAVOR_RELEASE_NAME:-Uno}"
cat > "${ROOTFS_DIR}/etc/favor-release" <<EOF
NAME="FavorOS"
VERSION="${FAVOR_VER} (${FAVOR_NAME})"
VERSION_ID="${FAVOR_VER}"
VERSION_CODENAME="${FAVOR_NAME,,}"
FAVOR_RELEASE_NAME="${FAVOR_NAME}"
ID=favoros
PRETTY_NAME="FavorOS ${FAVOR_VER} ${FAVOR_NAME}"
HOME_URL="https://github.com/vitalo233-eng/FavorOS"
UPDATE_REPO="vitalo233-eng/FavorOS"
EOF
cp "${ROOTFS_DIR}/etc/favor-release" "${ROOTFS_DIR}/etc/os-release"

cat > "${ROOTFS_DIR}/etc/passwd" <<'EOF'
root:x:0:0:FavorOS Administrator:/root:/usr/bin/bash
messagebus:x:100:100:D-Bus System Bus:/nonexistent:/bin/false
lp:x:7:7:Printing:/var/spool/lpd:/bin/false
avahi:x:102:104:Avahi mDNS daemon:/run/avahi-daemon:/bin/false
dhcpcd:x:103:65534:DHCP client:/var/lib/dhcpcd:/bin/false
user:x:1000:1000:FavorOS User:/var/lib/favoros/drive_c/Users/User:/usr/bin/bash
EOF
cat > "${ROOTFS_DIR}/etc/group" <<'EOF'
root:x:0:
wheel:x:10:
sudo:x:27:
render:x:992:
video:x:44:
audio:x:29:
messagebus:x:100:
input:x:104:
bluetooth:x:111:
lp:x:7:
lpadmin:x:120:
avahi:x:104:
user:x:1000:
EOF
cat > "${ROOTFS_DIR}/etc/hosts" <<'EOF'
127.0.0.1 localhost FavorOS-PC
::1       localhost FavorOS-PC
EOF
cat > "${ROOTFS_DIR}/etc/resolv.conf" <<'EOF'
nameserver 10.0.2.3
nameserver 1.1.1.1
EOF
cat > "${ROOTFS_DIR}/etc/nsswitch.conf" <<'EOF'
passwd: files
shadow: files
group: files
hosts: files dns
EOF
cat > "${ROOTFS_DIR}/etc/shells" <<'EOF'
/bin/sh
/bin/bash
/usr/bin/bash
EOF
cat > "${ROOTFS_DIR}/etc/shadow" <<'EOF'
root:*:19000:0:99999:7:::
messagebus:*:19000:0:99999:7:::
user:*:19000:0:99999:7:::
EOF
chmod 0640 "${ROOTFS_DIR}/etc/shadow"

# DHCP: dhcpcd sets addresses and routes itself; this hook only writes DNS. Own DNS servers
# (Settings → Network) win over DHCP; while a VPN is connected its DNS stays in
# /etc/resolv.conf and the backup it restores is updated instead.
cat > "${ROOTFS_DIR}/etc/dhcpcd.conf" <<'DHCPCONF'
# FavorOS: addresses and routes by dhcpcd, DNS by /etc/favor-dhcp.script.
clientid
persistent
option rapid_commit
option domain_name_servers, domain_name, domain_search, host_name
option classless_static_routes
option interface_mtu
require dhcp_server_identifier
slaac private
noipv4ll
DHCPCONF
cat > "${ROOTFS_DIR}/etc/favor-dhcp.script" <<'DHCPHOOK'
#!/bin/sh
case "$reason" in
    BOUND|RENEW|REBIND|REBOOT|INFORM|BOUND6|RENEW6|REBIND6|REBOOT6|INFORM6) ;;
    *) exit 0 ;;
esac
dns="${new_domain_name_servers:-} ${new_dhcp6_name_servers:-}"
target=/etc/resolv.conf
[ -f /run/favor-vpn/resolv.conf.orig ] && target=/run/favor-vpn/resolv.conf.orig
if [ -s /var/lib/favoros/system/dns.override ]; then
    cp /var/lib/favoros/system/dns.override "$target"
elif [ -n "${dns// /}" ]; then
    : > "$target"
    for d in $dns; do
        echo "nameserver $d" >> "$target"
    done
fi
exit 0
DHCPHOOK
chmod 0755 "${ROOTFS_DIR}/etc/favor-dhcp.script"

# Core FavorOS Rust binaries (including standalone Firewall GUI + graphical/CLI RAID installer!)
cp "${INIT_BIN}"      "${ROOTFS_DIR}/sbin/favor-init"
cp "${FAVOR_BIN}"     "${ROOTFS_DIR}/usr/bin/favor-win"
cp "${FIREWALL_BIN}"  "${ROOTFS_DIR}/usr/bin/favor-fwcore"
chmod 0755 "${ROOTFS_DIR}/sbin/favor-init" "${ROOTFS_DIR}/usr/bin/favor-win" \
           "${ROOTFS_DIR}/usr/bin/favor-fwcore"
ln -sf favor-win "${ROOTFS_DIR}/usr/bin/favor-exec"
if [[ -f "${COMP_BIN}" ]]; then
    install -m 0755 "${COMP_BIN}" "${ROOTFS_DIR}/usr/bin/favor-comp"
    install -m 0755 "${ROOT_DIR}/target/release/favor-ctl" "${ROOTFS_DIR}/usr/bin/favor-ctl"
fi
for bin in ${FAVOR_APP_BINS[@]+"${FAVOR_APP_BINS[@]}"}; do
    install -m 0755 "${bin}" "${ROOTFS_DIR}/usr/bin/$(basename "${bin}")"
done
# Time zones (clock, /etc/localtime set by favor-init from Settings).
if [[ -d /usr/share/zoneinfo ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share"
    cp -rL /usr/share/zoneinfo "${ROOTFS_DIR}/usr/share/zoneinfo"
    rm -rf "${ROOTFS_DIR}/usr/share/zoneinfo/right" "${ROOTFS_DIR}/usr/share/zoneinfo/posix"
fi
# Compose tables (dead keys, «compose» sequences) for the locales we ship.
if [[ -d /usr/share/X11/locale ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/X11/locale"
    for f in compose.dir locale.alias locale.dir; do
        cp -L "/usr/share/X11/locale/$f" "${ROOTFS_DIR}/usr/share/X11/locale/" 2>/dev/null || true
    done
    for l in en_US.UTF-8 ru_RU.UTF-8; do
        [[ -d "/usr/share/X11/locale/$l" ]] && cp -rL "/usr/share/X11/locale/$l" "${ROOTFS_DIR}/usr/share/X11/locale/"
    done
fi
# Static wallpapers (Settings → Appearance → Pictures).
mkdir -p "${ROOTFS_DIR}/usr/share/favor/wallpapers"
cp "${ROOT_DIR}"/crates/favor-wallpaper/images/*.jpg "${ROOTFS_DIR}/usr/share/favor/wallpapers/" 2>/dev/null || true

# Standard Windows drivers for USB devices in Windows mode (task 58.5 + KMDF).
if [[ ! -f "${BUILD_DIR}/windows-drivers/usbaudio.sys" ]] && command -v x86_64-w64-mingw32-gcc >/dev/null; then
    BUILD_DIR="${BUILD_DIR}" "${ROOT_DIR}/os-builder/build-std-drivers.sh" >/dev/null
fi
if [[ ! -f "${BUILD_DIR}/kmdf/wdf01000.sys" || ! -f "${BUILD_DIR}/kmdf/wpdmtp.sys" || ! -f "${BUILD_DIR}/kmdf/bthusb.sys" ]] && command -v x86_64-w64-mingw32-g++ >/dev/null; then
    BUILD_DIR="${BUILD_DIR}" "${ROOT_DIR}/os-builder/build-kmdf.sh" >/dev/null
fi
if [[ -f "${BUILD_DIR}/windows-drivers/winusb.sys" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/favor/windows-drivers"
    cp "${BUILD_DIR}"/windows-drivers/*.{sys,inf} "${ROOTFS_DIR}/usr/share/favor/windows-drivers/"
    cp "${ROOT_DIR}"/os-builder/windows-drivers/*.inf "${ROOTFS_DIR}/usr/share/favor/windows-drivers/" 2>/dev/null || true
    cp "${BUILD_DIR}"/kmdf/*.sys "${ROOTFS_DIR}/usr/share/favor/windows-drivers/" 2>/dev/null || true
else
    echo "  ! standard Windows drivers not built (gcc-mingw-w64 missing)"
fi
# COM ports of Windows drivers as Linux terminals (favor-win serial-bridge, task 58.6).
if command -v x86_64-w64-mingw32-gcc >/dev/null; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/favoros"
    x86_64-w64-mingw32-gcc -municode -O2 -s -o "${ROOTFS_DIR}/usr/lib/favoros/favor-combridge.exe" \
        "${ROOT_DIR}/os-builder/windows-tools/favor-combridge.c"
    x86_64-w64-mingw32-gcc -municode -O2 -s -o "${ROOTFS_DIR}/usr/lib/favoros/favor-printbridge.exe" \
        "${ROOT_DIR}/os-builder/windows-tools/favor-printbridge.c" -lwinspool -lgdiplus -lgdi32
    x86_64-w64-mingw32-gcc -municode -O2 -s -o "${ROOTFS_DIR}/usr/lib/favoros/favor-netbridge.exe" \
        "${ROOT_DIR}/os-builder/windows-tools/favor-netbridge.c"
    x86_64-w64-mingw32-gcc -municode -O2 -s -o "${ROOTFS_DIR}/usr/lib/favoros/favor-audiobridge.exe" \
        "${ROOT_DIR}/os-builder/windows-tools/favor-audiobridge.c" -lsetupapi -lntdll -lksguid
fi
# Linux programs print through Windows printer drivers (CUPS backend, task 58.6).
if [[ -d "${ROOTFS_DIR}/usr/lib/cups/backend" ]]; then
    install -m 0700 "${ROOT_DIR}/os-builder/cups/favor-windows" "${ROOTFS_DIR}/usr/lib/cups/backend/favor-windows"
fi
# Desktop entries + app icons (from the FavorOS icon set) for the dock, overview and search.
mkdir -p "${ROOTFS_DIR}/usr/share/applications" "${ROOTFS_DIR}/usr/share/icons/hicolor/scalable/apps"
cp "${ROOT_DIR}"/config/applications/*.desktop "${ROOTFS_DIR}/usr/share/applications/"
for pair in files:favor-files settings:favor-settings store:favor-store monitor:favor-monitor \
            firewall:favor-firewall installer:favor-installer terminal:favor-terminal \
            image-viewer:favor-viewer text-editor:favor-text calculator:favor-calc help:favor-help; do
    src="${ROOT_DIR}/crates/favor-ui/ui/apps/${pair%%:*}.svg"
    [[ -f "${src}" ]] && cp "${src}" "${ROOTFS_DIR}/usr/share/icons/hicolor/scalable/apps/${pair##*:}.svg"
done
if [[ -n "${SEATD_BIN}" && -f "${SEATD_BIN}" ]]; then
    install -m 0755 "${SEATD_BIN}" "${ROOTFS_DIR}/usr/sbin/seatd"
fi
# systemd-udevd (udevadm) + rules + hwdb: libinput needs initialised devices with ID_INPUT_*.
if [[ -x /usr/bin/udevadm ]]; then
    install -m 0755 /usr/bin/udevadm "${ROOTFS_DIR}/usr/bin/udevadm"
    mkdir -p "${ROOTFS_DIR}/usr/lib/systemd" "${ROOTFS_DIR}/usr/lib/udev" "${ROOTFS_DIR}/etc/udev"
    ln -sf ../../bin/udevadm "${ROOTFS_DIR}/usr/lib/systemd/systemd-udevd"
    cp -a /usr/lib/udev/rules.d /usr/lib/udev/hwdb.bin "${ROOTFS_DIR}/usr/lib/udev/"
    mkdir -p "${ROOTFS_DIR}/etc/udev/rules.d"
    cp -a "${ROOT_DIR}"/os-builder/config/udev/*.rules "${ROOTFS_DIR}/etc/udev/rules.d/" 2>/dev/null || true
    for helper in ata_id cdrom_id scsi_id mtd_probe libinput-device-group; do
        [[ -e /usr/lib/udev/$helper ]] && cp -a /usr/lib/udev/$helper "${ROOTFS_DIR}/usr/lib/udev/"
    done
    UDEV_BIN=/usr/bin/udevadm
fi
# Mesa GBM backend: without it GBM (and the GPU renderer of favor-comp) cannot initialise.
if [[ -d /usr/lib/x86_64-linux-gnu/gbm ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/gbm"
    # Only Mesa's backend: a build host with the proprietary NVIDIA driver also has
    # nvidia-drm_gbm.so of *its* driver version, which must not leak into the image.
    cp -L /usr/lib/x86_64-linux-gnu/gbm/dri_gbm.so "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/gbm/"
    GBM_LIB=/usr/lib/x86_64-linux-gnu/gbm/dri_gbm.so
fi
# Audio: PipeWire + WirePlumber + pipewire-pulse (volume in Settings/panel, sound for apps
# and Flatpaks via the Pulse socket, Bluetooth audio), with ALSA card profiles.
AUDIO_LIBS=()
for b in pipewire wireplumber pipewire-pulse wpctl pw-cli pw-dump pw-cat pw-play; do
    if [[ -x "/usr/bin/$b" ]]; then
        cp -L "/usr/bin/$b" "${ROOTFS_DIR}/usr/bin/$b"
        AUDIO_LIBS+=("/usr/bin/$b")
    fi
done
for d in pipewire-0.3 spa-0.2 wireplumber-0.5 alsa-lib; do
    if [[ -d "/usr/lib/x86_64-linux-gnu/$d" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/$d"
        cp -aL "/usr/lib/x86_64-linux-gnu/$d/." "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/$d/"
        while IFS= read -r so; do AUDIO_LIBS+=("$so"); done < <(find "/usr/lib/x86_64-linux-gnu/$d" -name '*.so' -type f)
    fi
done
for d in pipewire wireplumber alsa alsa-card-profile; do
    [[ -d "/usr/share/$d" ]] && mkdir -p "${ROOTFS_DIR}/usr/share/$d" && cp -aL "/usr/share/$d/." "${ROOTFS_DIR}/usr/share/$d/"
done
copy_deps "${ROOTFS_DIR}" ${AUDIO_LIBS[@]+"${AUDIO_LIBS[@]}"}
echo "  + Audio: PipeWire/WirePlumber (${#AUDIO_LIBS[@]} binaries and plugins)"
# FavorOS GTK theme helper (GTK/Flatpak apps) — generated from favor.toml at app start.
mkdir -p "${ROOTFS_DIR}/usr/lib/favor"
install -m 0644 "${ROOT_DIR}/config/gtk/favor-gtk-theme.sh" "${ROOTFS_DIR}/usr/lib/favor/gtk-theme.sh"
# Locales + GTK/GNOME translations for every interface language (i18n/languages.tsv), and the
# FavorOS catalogues for messages built in Rust (/usr/share/favoros/i18n).
mkdir -p "${ROOTFS_DIR}/usr/lib/locale" "${ROOTFS_DIR}/usr/share/favoros/i18n/cldr"
cp "${ROOT_DIR}"/i18n/*.tsv "${ROOTFS_DIR}/usr/share/favoros/i18n/"
cp "${ROOT_DIR}"/i18n/cldr/*.tsv "${ROOTFS_DIR}/usr/share/favoros/i18n/cldr/"
while IFS=$'\t' read -r code loc _rest; do
    [[ -z "$code" || "$code" == \#* ]] && continue
    localedef -i "$loc" -f UTF-8 --no-archive "${ROOTFS_DIR}/usr/lib/locale/${loc}.UTF-8" 2>/dev/null \
        || echo "  ! locale ${loc} not generated"
    [[ "$code" == "en" ]] && continue
    for lang in "$code" "${code%%_*}"; do
        for dom in gtk40 gtk40-properties libadwaita glib20; do
            for base in /usr/share/locale-langpack /usr/share/locale; do
                f="${base}/${lang}/LC_MESSAGES/${dom}.mo"
                if [[ -f "$f" ]]; then
                    mkdir -p "${ROOTFS_DIR}/usr/share/locale/${lang}/LC_MESSAGES"
                    cp -L "$f" "${ROOTFS_DIR}/usr/share/locale/${lang}/LC_MESSAGES/"
                    break
                fi
            done
        done
    done
done < "${ROOT_DIR}/i18n/languages.tsv"
# libinput device quirks and a cursor theme for favor-comp.
if [[ -d /usr/share/libinput ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/libinput"
    cp -a /usr/share/libinput/. "${ROOTFS_DIR}/usr/share/libinput/"
fi
if [[ -d /usr/share/icons/Adwaita/cursors ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/icons/Adwaita"
    cp -a /usr/share/icons/Adwaita/cursors "${ROOTFS_DIR}/usr/share/icons/Adwaita/"
    [[ -f /usr/share/icons/Adwaita/index.theme ]] && cp /usr/share/icons/Adwaita/index.theme "${ROOTFS_DIR}/usr/share/icons/Adwaita/"
    mkdir -p "${ROOTFS_DIR}/usr/share/icons/default"
    printf '[Icon Theme]\nInherits=Adwaita\n' > "${ROOTFS_DIR}/usr/share/icons/default/index.theme"
fi
# `favor` (update, doctor, drives, …) and the old name `favoros`: the favor-win binary.
ln -sf favor-win "${ROOTFS_DIR}/usr/bin/favor"
ln -sf favor-win "${ROOTFS_DIR}/usr/bin/favoros"

# Storage, GPT, UEFI & RAID system tools for real disk installation
for tool in "${MDADM_BIN}" "${SFDISK_BIN}" "${MKFS_VFAT_BIN}" "${MKFS_EXT4_BIN}" "${BLKID_BIN}" "${EFIBOOTMGR_BIN}"; do
    if [[ -n "$tool" && -f "$tool" ]]; then
        cp "$tool" "${ROOTFS_DIR}/sbin/$(basename "$tool")"
        chmod 0755 "${ROOTFS_DIR}/sbin/$(basename "$tool")"
    fi
done

# Pack FavorOS native Ring 0 kernel modules
for kmod in favor_nt.ko binfmt_pe.ko; do
    if [[ -f "${BUILD_DIR}/modules/${kmod}" ]]; then
        cp "${BUILD_DIR}/modules/${kmod}" "${ROOTFS_DIR}/lib/modules/favoros/${kmod}"
        echo "  + Packed Ring 0 kernel module: /lib/modules/favoros/${kmod}"
    fi
done

# Тестовые PE-заглушки в образ не кладём: они попадали в C:\Program Files пользователя.
rm -f "${ROOTFS_DIR}"/usr/share/favoros/demos/*.exe

# Full GNU/Linux command line (bash, coreutils, util-linux, procps, iproute2, kmod, dhcpcd …)
# from the build host, so scripts and Linux programs find the tools they expect. BusyBox stays
# only in the initramfs. Multi-call binaries (Ubuntu's Rust coreutils, kmod, vim.tiny) are
# copied once; every command name links to them. /bin/<name> links keep absolute paths working.
echo "  + Packing the GNU command line (bash, coreutils, util-linux, procps, iproute2, dhcpcd…)"
GNU_TOOLS=(
    bash
    ls cat cp mv rm mkdir rmdir dd df du uname sleep head tail env id tr cut wc chmod chown chgrp ln
    touch readlink realpath dirname basename sort uniq tee date seq stat sync timeout printf pwd
    whoami nproc echo true false test "[" expr yes mktemp nohup install mkfifo mknod paste nl fold
    split printenv tac base64 md5sum sha1sum sha256sum od comm join truncate shuf numfmt stty tty
    mount umount losetup lsblk blkid findmnt mountpoint dmesg agetty setsid flock logger su more rev
    chpasswd swapon swapoff mkswap nice renice ionice
    ps top free uptime watch pidof pgrep pkill kill vmstat killall fuser
    kmod insmod lsmod rmmod modinfo modprobe depmod
    ip ss ping dhcpcd
    grep egrep fgrep sed gawk find xargs diff cmp tar gzip gunzip zcat unzip
    # tar calls these by name: favor-box unpacks distro root filesystems (.tar.xz), packages use zstd/bzip2.
    xz unxz xzcat zstd unzstd zstdcat bzip2 bunzip2 bzcat
    less nano vim.tiny xxd hexdump clear tput reset which hostname nc wget ldd
)
declare -A GNU_COPIED=()
GNU_ELF=()
for t in "${GNU_TOOLS[@]}"; do
    # type -P: the file, also for names bash has built in (printf, echo, test, kill …).
    p=$(type -P "$t" 2>/dev/null || true)
    [[ -z "$p" && -x "/usr/sbin/$t" ]] && p="/usr/sbin/$t"
    [[ -n "$p" && "$p" == /* ]] || { echo "    ! $t not found on the build host" >&2; continue; }
    real=$(readlink -f "$p")
    if [[ -z "${GNU_COPIED[$real]:-}" ]]; then
        mkdir -p "${ROOTFS_DIR}$(dirname "$real")"
        cp -L "$real" "${ROOTFS_DIR}${real}"
        GNU_COPIED[$real]=1
        GNU_ELF+=("$real")
    fi
    mkdir -p "${ROOTFS_DIR}$(dirname "$p")"
    [[ "$p" != "$real" ]] && ln -sf "$real" "${ROOTFS_DIR}${p}"
    [[ -e "${ROOTFS_DIR}/bin/$t" || "$(dirname "$p")" == /bin ]] || ln -sf "$p" "${ROOTFS_DIR}/bin/$t"
done
# Names the scripts and the system call by other spellings.
ln -sf /usr/bin/bash "${ROOTFS_DIR}/bin/sh"
ln -sf /usr/bin/bash "${ROOTFS_DIR}/bin/bash"
ln -sf gawk "${ROOTFS_DIR}/usr/bin/awk"; ln -sf /usr/bin/gawk "${ROOTFS_DIR}/bin/awk"
ln -sf vim.tiny "${ROOTFS_DIR}/usr/bin/vi"; ln -sf /usr/bin/vim.tiny "${ROOTFS_DIR}/bin/vi"
# hwclock lives in util-linux-extra (build/extra-drivers, see fetch-extras.sh).
if [[ -x "${EXTRA_DRIVERS}/usr/sbin/hwclock" ]]; then
    install -m 0755 "${EXTRA_DRIVERS}/usr/sbin/hwclock" "${ROOTFS_DIR}/usr/sbin/hwclock"
    ln -sf /usr/sbin/hwclock "${ROOTFS_DIR}/bin/hwclock"
    GNU_ELF+=("${EXTRA_DRIVERS}/usr/sbin/hwclock")
fi
copy_deps "${ROOTFS_DIR}" "${GNU_ELF[@]}"
# dhcpcd hooks, its privilege-separation user and state directory.
for d in /usr/lib/dhcpcd /usr/libexec/dhcpcd-run-hooks /usr/lib/dhcpcd/dhcpcd-run-hooks; do
    [[ -e "$d" ]] && { mkdir -p "${ROOTFS_DIR}$(dirname "$d")"; cp -a "$d" "${ROOTFS_DIR}${d}"; }
done
mkdir -p "${ROOTFS_DIR}/var/lib/dhcpcd"
# terminfo for less/nano/clear (xterm, linux console, wezterm is packed with WezTerm).
for ti in /usr/share/terminfo /lib/terminfo; do
    [[ -d "$ti" ]] && { mkdir -p "${ROOTFS_DIR}$ti"; cp -an "$ti/." "${ROOTFS_DIR}$ti/" 2>/dev/null; }
done

# Metric-compatible fonts for Windows programs (from build/extra-drivers, see fetch-extras.sh).
for d in liberation liberation2 crosextra; do
    src="${BUILD_DIR}/extra-drivers/usr/share/fonts/truetype/${d}"
    [[ -d "$src" ]] && mkdir -p "${ROOTFS_DIR}/usr/share/fonts/truetype/${d}" && cp -a "$src/." "${ROOTFS_DIR}/usr/share/fonts/truetype/${d}/"
done
[[ -d "${BUILD_DIR}/extra-drivers/usr/share/fonts/truetype/wine" ]] && mkdir -p "${ROOTFS_DIR}/usr/share/fonts/truetype/wine" \
    && cp -a "${BUILD_DIR}/extra-drivers/usr/share/fonts/truetype/wine/." "${ROOTFS_DIR}/usr/share/fonts/truetype/wine/"

# Fonts, Fontconfig & XKB Compose locales (required by FavorOS apps, WezTerm & xkbcommon)
if [[ -d /usr/share/fonts/truetype/dejavu ]]; then
    cp -a /usr/share/fonts/truetype/dejavu/*.ttf "${ROOTFS_DIR}/usr/share/fonts/truetype/dejavu/"
fi
# Interface font: Inter (upright weights) + Inter Display for large numerals (lock screen and
# Settings clocks); Noto Sans covers scripts Inter lacks.
INTER_SRC="${EXTRA_DRIVERS}/usr/share/fonts/opentype/inter"
if [[ -d "$INTER_SRC" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/fonts/opentype/inter"
    for f in Inter-{Light,Regular,Medium,SemiBold,Bold,ExtraBold,Italic,MediumItalic,SemiBoldItalic,BoldItalic} \
             InterDisplay-{Light,Regular,Medium,SemiBold,Bold}; do
        [[ -f "$INTER_SRC/$f.otf" ]] && cp -a "$INTER_SRC/$f.otf" "${ROOTFS_DIR}/usr/share/fonts/opentype/inter/"
    done
else
    echo "WARNING: Inter font missing (run os-builder/fetch-extras.sh); the UI falls back to Noto/DejaVu" >&2
fi
mkdir -p "${ROOTFS_DIR}/usr/share/fonts/truetype/noto"
for f in /usr/share/fonts/truetype/noto/NotoSans-{Regular,Medium,SemiBold,Bold,Italic,BoldItalic}.ttf; do
    [[ -f "$f" ]] && cp -a "$f" "${ROOTFS_DIR}/usr/share/fonts/truetype/noto/"
done
# Every script of the interface languages: Arabic, Hebrew, Devanagari, Thai, Georgian, Armenian
# (+ neighbours) and Chinese/Japanese/Korean.
for s in Arabic Hebrew Devanagari Bengali Thai Lao Khmer Myanmar Georgian Armenian Ethiopic Sinhala \
         Tamil Telugu Kannada Malayalam Gujarati Gurmukhi; do
    for w in Regular Bold; do
        f="/usr/share/fonts/truetype/noto/NotoSans${s}-${w}.ttf"
        [[ -f "$f" ]] && cp -a "$f" "${ROOTFS_DIR}/usr/share/fonts/truetype/noto/"
    done
done
if [[ -f /usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/fonts/opentype/noto"
    cp -a /usr/share/fonts/opentype/noto/NotoSansCJK-{Regular,Bold}.ttc "${ROOTFS_DIR}/usr/share/fonts/opentype/noto/"
else
    echo "WARNING: Noto Sans CJK missing (apt install fonts-noto-cjk): Chinese/Japanese/Korean will not render" >&2
fi
# Cascadia Mono (Microsoft, OFL, with Cyrillic): what Windows programs get for Consolas and
# other console fonts.
if compgen -G "${EXTRA_DRIVERS}/usr/share/fonts/truetype/cascadia-code/*.ttf" >/dev/null; then
    mkdir -p "${ROOTFS_DIR}/usr/share/fonts/truetype/cascadia-code"
    cp -a "${EXTRA_DRIVERS}/usr/share/fonts/truetype/cascadia-code/"*.ttf "${ROOTFS_DIR}/usr/share/fonts/truetype/cascadia-code/"
fi
# Colour emoji for apps and terminals (the emoji panel ships its own sprites).
if [[ -f /usr/share/fonts/truetype/noto/NotoColorEmoji.ttf ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/fonts/truetype/noto"
    cp -a /usr/share/fonts/truetype/noto/NotoColorEmoji.ttf "${ROOTFS_DIR}/usr/share/fonts/truetype/noto/"
fi
if [[ -d "${EXTRA_DRIVERS}/usr/share/fonts/truetype/jetbrains-mono" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/fonts/truetype/jetbrains-mono"
    cp -a "${EXTRA_DRIVERS}/usr/share/fonts/truetype/jetbrains-mono/"*.ttf \
          "${ROOTFS_DIR}/usr/share/fonts/truetype/jetbrains-mono/"
fi
if [[ -d /usr/share/X11/locale ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/X11/locale/C" "${ROOTFS_DIR}/usr/share/X11/locale/en_US.UTF-8"
    cp -f /usr/share/X11/locale/compose.dir "${ROOTFS_DIR}/usr/share/X11/locale/" 2>/dev/null || true
    cp -f /usr/share/X11/locale/C/Compose "${ROOTFS_DIR}/usr/share/X11/locale/C/" 2>/dev/null || true
    cp -f /usr/share/X11/locale/en_US.UTF-8/Compose "${ROOTFS_DIR}/usr/share/X11/locale/en_US.UTF-8/" 2>/dev/null || true
fi
if [[ -d /usr/share/X11/xkb ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/X11"
    cp -rL /usr/share/X11/xkb "${ROOTFS_DIR}/usr/share/X11/xkb"
fi
cat > "${ROOTFS_DIR}/etc/fonts/fonts.conf" <<'EOF'
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <dir>/usr/share/fonts</dir>
  <cachedir>/tmp/fontconfig</cachedir>
  <!-- A request without a generic family (Slint widgets, many apps) falls back to sans-serif,
       never to whatever matches the weight best (e.g. Liberation Serif Bold). -->
  <match target="pattern">
    <test qual="all" name="family" compare="not_eq"><string>sans-serif</string></test>
    <test qual="all" name="family" compare="not_eq"><string>serif</string></test>
    <test qual="all" name="family" compare="not_eq"><string>monospace</string></test>
    <edit name="family" mode="append_last"><string>sans-serif</string></edit>
  </match>
  <alias>
    <family>sans-serif</family>
    <prefer><family>Inter</family><family>Noto Sans</family><family>DejaVu Sans</family></prefer>
  </alias>
  <alias>
    <family>serif</family>
    <prefer><family>Noto Serif</family><family>Liberation Serif</family><family>DejaVu Serif</family></prefer>
  </alias>
  <alias>
    <family>monospace</family>
    <prefer><family>JetBrains Mono</family><family>DejaVu Sans Mono</family></prefer>
  </alias>
</fontconfig>
EOF

# Pack staged Win32 Runtime (Wine — FavorOS build or WineHQ — + DXVK + VKD3D) if fetched
if [[ -d "${WIN32_STAGE}/opt/favoros/runtime" ]]; then
    echo "  + Packing bundled Win32 Runtime ($(cat "${WIN32_STAGE}/opt/wine-stable/FAVOROS-BUILD" 2>/dev/null || echo "WineHQ Wine") + DXVK + VKD3D)..."
    cp -a "${WIN32_STAGE}/opt/favoros/runtime/." "${ROOTFS_DIR}/opt/favoros/runtime/"
    # FavorOS's own Wine (build-wine.sh) straight from its build: the copy in win32-runtime is
    # only refreshed by fetch-win32-runtime.sh, and 0.6.22/0.6.23 shipped a stale one.
    WINE_SRC="${WIN32_STAGE}/opt/wine-stable"
    [[ -x "${BUILD_DIR}/wine-favor/opt/wine-stable/bin/wine" ]] && WINE_SRC="${BUILD_DIR}/wine-favor/opt/wine-stable"
    if [[ -d "${WINE_SRC}" ]]; then
        echo "  + Wine: $(cat "${WINE_SRC}/FAVOROS-BUILD" 2>/dev/null || echo "WineHQ") from ${WINE_SRC}"
        mkdir -p "${ROOTFS_DIR}/opt/wine-stable"
        cp -a "${WINE_SRC}/." "${ROOTFS_DIR}/opt/wine-stable/"
        rm -f "${ROOTFS_DIR}"/opt/wine-stable/bin/{widl,winebuild,winedump,winegcc,wineg++,winecpp,winemaker,wmc,wrc,function_grep.pl}
        rm -rf "${ROOTFS_DIR}/opt/wine-stable/include" "${ROOTFS_DIR}/opt/wine-stable/share/man"
    fi
    if [[ -d "${WIN32_STAGE}/usr/lib" ]]; then
        cp -a "${WIN32_STAGE}/usr/lib/." "${ROOTFS_DIR}/usr/lib/"
    fi
    if [[ -d "${WIN32_STAGE}/usr/share/wine" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/share/wine"
        cp -a "${WIN32_STAGE}/usr/share/wine/." "${ROOTFS_DIR}/usr/share/wine/"
    fi
    # WineHQ's Wine looks for wine-mono / wine-gecko under its own data dir only: without these
    # links it offers to download them on the first start of a program.
    for addon in mono gecko; do
        if [[ -d "${ROOTFS_DIR}/usr/share/wine/${addon}" && -d "${ROOTFS_DIR}/opt/wine-stable/share/wine" ]]; then
            ln -sfn /usr/share/wine/${addon} "${ROOTFS_DIR}/opt/wine-stable/share/wine/${addon}"
        fi
    done
    # Third-party PE libraries Wine was linked against (zlib1.dll, libgnutls …): Ubuntu's Wine
    # looks in the *ucrt* trees too; without them user32.dll fails to load (zlib1.dll).
    for d in "${WIN32_STAGE}"/usr/*-w64-mingw32*; do
        [[ -d "$d" ]] && cp -a "$d" "${ROOTFS_DIR}/usr/"
    done
    # Our launcher (one-time prefix tuning: Windows font replacements, ClearType) and xdg-open.
    install -m 0755 "${ROOT_DIR}/os-builder/config/wine/wine" "${ROOTFS_DIR}/opt/favoros/runtime/bin/wine"
    install -m 0755 "${ROOT_DIR}/os-builder/config/xdg-open" "${ROOTFS_DIR}/usr/bin/xdg-open"
    ln -sf wine "${ROOTFS_DIR}/opt/favoros/runtime/bin/wine64"
    mkdir -p "${ROOTFS_DIR}/usr/share/favoros/wine"
    cp "${ROOT_DIR}/os-builder/config/wine/prefix-tuning.reg" "${ROOTFS_DIR}/usr/share/favoros/wine/"
    [[ -d "${WIN32_STAGE}/usr/share/wine/mono" ]] && echo "    wine-mono: $(ls "${WIN32_STAGE}/usr/share/wine/mono")"
    [[ -d "${WIN32_STAGE}/usr/share/wine/gecko" ]] && echo "    wine-gecko: $(ls "${WIN32_STAGE}/usr/share/wine/gecko" | tr '\n' ' ')"
    # Remove static developer import archives (*.a) not needed at runtime (keep both 64-bit & 32-bit WoW64 DLLs!)
    find "${ROOTFS_DIR}/usr/lib" -type f -name '*.a' -delete 2>/dev/null || true
fi

# Pack Ubuntu-grade real laptop/PC hardware kernel modules (NVIDIA 620-open + Intel i915/xe +
# AMD amdgpu/radeon + Nouveau + Wi-Fi PCIe/USB + Bluetooth + Audio/SOF + Ethernet/USB-LAN + WMI)
# and kmod `modprobe` + `/lib/firmware` (zstd-compressed, loaded natively by CONFIG_FW_LOADER_COMPRESS_ZSTD=y)
MODPROBE_BIN=""
for p in /sbin/modprobe /usr/sbin/modprobe; do
    if [[ -f "$p" ]]; then
        MODPROBE_BIN="$p"
        cp -L "$p" "${ROOTFS_DIR}/sbin/modprobe"
        chmod 0755 "${ROOTFS_DIR}/sbin/modprobe"
        break
    fi
done
if [[ -d "${BUILD_DIR}/kernel-modules/lib/modules" ]]; then
    echo "  + Packing Linux 7.3.8 Ubuntu-grade driver pack (NVIDIA 620-open + Intel/AMD/Wi-Fi/BT/Audio/LAN)..."
    cp -a "${BUILD_DIR}/kernel-modules/lib/modules/." "${ROOTFS_DIR}/lib/modules/"
    rm -f "${ROOTFS_DIR}/lib/modules"/*/build "${ROOTFS_DIR}/lib/modules"/*/source 2>/dev/null || true
fi

cat > "${ROOTFS_DIR}/etc/modprobe.d/favor-nvidia.conf" <<'EOF'
# Official NVIDIA 620-open KMS & DRM framebuffer scanout
options nvidia-drm modeset=1 fbdev=1
options nvidia NVreg_PreserveVideoMemoryAllocations=1
EOF

# The compositor draws into CPU-mapped dumb buffers. Panel Self Refresh (PSR / PSR-SU) on AMD
# laptop panels stalls or freezes such updates, so keep it off.
cat > "${ROOTFS_DIR}/etc/modprobe.d/favor-amdgpu.conf" <<'EOF'
options amdgpu dcdebugmask=0x10
EOF

mkdir -p "${ROOTFS_DIR}/lib/firmware/intel" "${ROOTFS_DIR}/lib/firmware/nvidia"
echo "  + Packing comprehensive laptop/PC firmware (/lib/firmware: GPU, Wi-Fi, Bluetooth, Audio SOF, regulatory.db)..."
for fw_dir in i915 xe amdgpu radeon nvidia rtl_nic rtw88 rtw89 rtlwifi mediatek \
              ath9k_htc ath10k ath11k ath12k brcm cypress rtl_bt qca; do
    if [[ -d "/lib/firmware/${fw_dir}" ]]; then
        cp -a "/lib/firmware/${fw_dir}" "${ROOTFS_DIR}/lib/firmware/"
    fi
done
# GSP firmware of the build host's own NVIDIA driver (e.g. 615.x) is useless with the image's
# 620-open module and costs >100 MB: keep only the version shipped in EXTRA_DRIVERS.
for host_nv in "${ROOTFS_DIR}"/lib/firmware/nvidia/[0-9]*.[0-9]*.[0-9]*; do
    [[ -d "${host_nv}" ]] || continue
    ver="$(basename "${host_nv}")"
    if [[ ! -d "${EXTRA_DRIVERS}/lib/firmware/nvidia/${ver}" && ! -d "${EXTRA_DRIVERS}/usr/lib/firmware/nvidia/${ver}" ]]; then
        rm -rf "${host_nv}"
    fi
done
# Official NVIDIA 620-open GSP firmware (required by nvidia.ko 620-open on Turing/Ampere/Ada/Blackwell)
for nv_fw_src in "${EXTRA_DRIVERS}/lib/firmware/nvidia" "${EXTRA_DRIVERS}/usr/lib/firmware/nvidia"; do
    if [[ -d "${nv_fw_src}" ]]; then
        cp -a "${nv_fw_src}/." "${ROOTFS_DIR}/lib/firmware/nvidia/"
    fi
done
# Intel Wi-Fi + Intel Bluetooth (ibt-*) + Intel SOF Audio firmware
if [[ -d /lib/firmware/intel/iwlwifi ]]; then
    cp -a /lib/firmware/intel/iwlwifi "${ROOTFS_DIR}/lib/firmware/intel/"
fi
cp -a /lib/firmware/intel/ibt-* "${ROOTFS_DIR}/lib/firmware/intel/" 2>/dev/null || true
cp -a /lib/firmware/intel/sof* "${ROOTFS_DIR}/lib/firmware/intel/" 2>/dev/null || true
cp -a /lib/firmware/iwlwifi-*.ucode* /lib/firmware/iwlwifi-*.pnvm* \
      /lib/firmware/mt7601u.bin* /lib/firmware/regulatory.db* \
      "${ROOTFS_DIR}/lib/firmware/" 2>/dev/null || true

# Pack Official NVIDIA 620-open userspace (Vulkan + EGL + GLX + GLES + Wayland/GBM + RT + DLSS/Wine + nvidia-smi)
NVIDIA_EXTRA_DEPS=()
if [[ -d "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu" ]]; then
    echo "  + Packing NVIDIA 620-open graphics userspace (Vulkan, EGL, GLX, Wayland/GBM, DLSS, nvidia-smi)..."
    for pat in \
        'libEGL_nvidia.so*' \
        'libGLX_nvidia.so*' \
        'libGLESv1_CM_nvidia.so*' \
        'libGLESv2_nvidia.so*' \
        'libnvidia-glcore.so*' \
        'libnvidia-eglcore.so*' \
        'libnvidia-gpucomp.so*' \
        'libnvidia-glvkspirv.so*' \
        'libnvidia-glsi.so*' \
        'libnvidia-tls.so*' \
        'libnvidia-present.so*' \
        'libnvidia-rtcore.so*' \
        'libnvidia-ml.so*' \
        'libnvidia-api.so*' \
        'libnvidia-ngx*.so*' \
        'libnvidia-egl-wayland.so*' \
        'libnvidia-egl-wayland2.so*' \
        'libnvidia-egl-gbm.so*' \
        'libnvidia-egl-xcb.so*' \
        'libnvidia-egl-xlib.so*'; do
        for f in "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu"/${pat}; do
            [[ -e "$f" ]] || continue
            cp -a "$f" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/"
        done
    done
    if [[ -d "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/nvidia/wine" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/nvidia"
        cp -a "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/nvidia/wine" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/nvidia/"
    fi
    if [[ -f "${EXTRA_DRIVERS}/usr/bin/nvidia-smi" ]]; then
        cp -L "${EXTRA_DRIVERS}/usr/bin/nvidia-smi" "${ROOTFS_DIR}/usr/bin/nvidia-smi"
        chmod 0755 "${ROOTFS_DIR}/usr/bin/nvidia-smi"
        NVIDIA_EXTRA_DEPS+=("${EXTRA_DRIVERS}/usr/bin/nvidia-smi")
    fi
    for nv_so in \
        "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/libGLX_nvidia.so.0" \
        "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/libEGL_nvidia.so.0" \
        "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/libnvidia-egl-wayland.so.1" \
        "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/libnvidia-egl-gbm.so.1"; do
        [[ -f "$nv_so" ]] && NVIDIA_EXTRA_DEPS+=("$nv_so")
    done
    cp -a "${EXTRA_DRIVERS}/usr/share/vulkan/icd.d/nvidia_icd.json" "${ROOTFS_DIR}/usr/share/vulkan/icd.d/" 2>/dev/null || true
    cp -a "${EXTRA_DRIVERS}/usr/share/vulkan/implicit_layer.d/nvidia_layers.json" "${ROOTFS_DIR}/usr/share/vulkan/implicit_layer.d/" 2>/dev/null || true
    cp -a "${EXTRA_DRIVERS}/usr/share/glvnd/egl_vendor.d/10_nvidia.json" "${ROOTFS_DIR}/usr/share/glvnd/egl_vendor.d/" 2>/dev/null || true
    cp -a "${EXTRA_DRIVERS}/usr/share/egl/egl_external_platform.d/"*.json "${ROOTFS_DIR}/usr/share/egl/egl_external_platform.d/" 2>/dev/null || true
    if [[ -d "${EXTRA_DRIVERS}/usr/share/nvidia" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/share/nvidia"
        cp -a "${EXTRA_DRIVERS}/usr/share/nvidia/nvidia-application-profiles-"* "${ROOTFS_DIR}/usr/share/nvidia/" 2>/dev/null || true
    fi
fi

# Pack Wayland, XKB, Fontconfig, ALSA, FULL Mesa 3D (EGL/GBM/GLX/DRI/Gallium) & ALL GPU Vulkan drivers
EXTRA_LIBS=(
    /usr/lib/x86_64-linux-gnu/libwayland-client.so.0
    /usr/lib/x86_64-linux-gnu/libwayland-cursor.so.0
    /usr/lib/x86_64-linux-gnu/libwayland-egl.so.1
    /usr/lib/x86_64-linux-gnu/libxkbcommon.so.0
    /usr/lib/x86_64-linux-gnu/libfontconfig.so.1
    /usr/lib/x86_64-linux-gnu/libfreetype.so.6
    /usr/lib/x86_64-linux-gnu/libasound.so.2
    /usr/lib/x86_64-linux-gnu/libEGL.so.1
    /usr/lib/x86_64-linux-gnu/libEGL_mesa.so.0
    /usr/lib/x86_64-linux-gnu/libgbm.so.1
    /usr/lib/x86_64-linux-gnu/libGL.so.1
    /usr/lib/x86_64-linux-gnu/libGLX.so.0
    /usr/lib/x86_64-linux-gnu/libGLX_mesa.so.0
    /usr/lib/x86_64-linux-gnu/libGLX_indirect.so.0
    /usr/lib/x86_64-linux-gnu/libGLESv2.so.2
    /usr/lib/x86_64-linux-gnu/libGLdispatch.so.0
    /usr/lib/x86_64-linux-gnu/libvulkan.so.1
    /usr/lib/x86_64-linux-gnu/libvulkan_intel.so
    /usr/lib/x86_64-linux-gnu/libvulkan_intel_hasvk.so
    /usr/lib/x86_64-linux-gnu/libvulkan_radeon.so
    /usr/lib/x86_64-linux-gnu/libvulkan_nouveau.so
    /usr/lib/x86_64-linux-gnu/libvulkan_virtio.so
    /usr/lib/x86_64-linux-gnu/libvulkan_lvp.so
    /usr/lib/x86_64-linux-gnu/libgnutls.so.30
    /usr/lib/x86_64-linux-gnu/libnss_dns.so.2
    /usr/lib/x86_64-linux-gnu/libnss_files.so.2
)
for lib in "${EXTRA_LIBS[@]}"; do
    if [[ -f "$lib" ]]; then
        cp -L "$lib" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/$(basename "$lib")"
    fi
done
# Mesa Gallium + DRI drivers (iris/crocus Intel, radeonsi AMD, nouveau, virtio_gpu, swrast)
for gal in /usr/lib/x86_64-linux-gnu/libgallium-*.so; do
    if [[ -f "$gal" ]]; then
        cp -L "$gal" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/$(basename "$gal")"
        EXTRA_LIBS+=("$gal")
    fi
done
if [[ -d /usr/lib/x86_64-linux-gnu/dri ]]; then
    cp -a /usr/lib/x86_64-linux-gnu/dri "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/"
    if [[ -f /usr/lib/x86_64-linux-gnu/dri/libdril_dri.so ]]; then
        EXTRA_LIBS+=(/usr/lib/x86_64-linux-gnu/dri/libdril_dri.so)
    fi
fi
if [[ -f /usr/share/glvnd/egl_vendor.d/50_mesa.json ]]; then
    cp /usr/share/glvnd/egl_vendor.d/50_mesa.json "${ROOTFS_DIR}/usr/share/glvnd/egl_vendor.d/"
fi

for icd in intel_icd.json intel_hasvk_icd.json radeon_icd.json nouveau_icd.json virtio_icd.json lvp_icd.json; do
    if [[ -f "/usr/share/vulkan/icd.d/${icd}" ]]; then
        cp "/usr/share/vulkan/icd.d/${icd}" "${ROOTFS_DIR}/usr/share/vulkan/icd.d/"
    fi
done

# Pack Wi-Fi (wpa_supplicant, wpa_cli, iw, rfkill), Bluetooth (dbus-daemon, bluetoothd, bluetoothctl) & HW CLI tools
echo "  + Packing Wi-Fi, Bluetooth (BlueZ + D-Bus) & hardware tools (lspci/lsusb)..."
NET_BT_BINS=()
for sbin_tool in /usr/sbin/wpa_supplicant /usr/sbin/wpa_cli /usr/sbin/iw /usr/sbin/rfkill /usr/sbin/bluetoothd; do
    if [[ -f "$sbin_tool" ]]; then
        cp -L "$sbin_tool" "${ROOTFS_DIR}/usr/sbin/$(basename "$sbin_tool")"
        chmod 0755 "${ROOTFS_DIR}/usr/sbin/$(basename "$sbin_tool")"
        NET_BT_BINS+=("$sbin_tool")
    fi
done
for bin_tool in /usr/bin/bluetoothctl /usr/bin/lspci /usr/bin/lsusb; do
    if [[ -f "$bin_tool" ]]; then
        cp -L "$bin_tool" "${ROOTFS_DIR}/usr/bin/$(basename "$bin_tool")"
        chmod 0755 "${ROOTFS_DIR}/usr/bin/$(basename "$bin_tool")"
        NET_BT_BINS+=("$bin_tool")
    fi
done
# VPN: iproute2 `ip` (WireGuard links), `wg` (wireguard-tools, from build/extra-drivers), OpenVPN,
# pppd + pptp-linux (PPTP with MPPE). Settings → Network → VPN drives them (favor-sys/src/vpn.rs).
echo "  + Packing VPN tools (ip, wg, openvpn, pppd, pptp)..."
for vpn_tool in /usr/bin/ip:/usr/sbin/ip "${EXTRA_DRIVERS}/usr/bin/wg:/usr/bin/wg" /usr/sbin/openvpn:/usr/sbin/openvpn \
                /usr/sbin/pppd:/usr/sbin/pppd /usr/sbin/pptp:/usr/sbin/pptp; do
    src="${vpn_tool%%:*}"
    dst="${vpn_tool#*:}"
    if [[ -f "$src" ]]; then
        # `ip` may already be a link to the same file (GNU command line above).
        cp -L --remove-destination "$src" "${ROOTFS_DIR}${dst}"
        chmod 0755 "${ROOTFS_DIR}${dst}"
        NET_BT_BINS+=("$src")
    else
        echo "    ! ${src} not found: that VPN type will be unavailable"
    fi
done
mkdir -p "${ROOTFS_DIR}/etc/ppp/peers" "${ROOTFS_DIR}/var/lock"
# pppd/openvpn keep pid files in /var/run; MS-CHAPv2 (PPTP) needs MD4/DES from OpenSSL's legacy provider.
[[ -e "${ROOTFS_DIR}/var/run" ]] || ln -s ../run "${ROOTFS_DIR}/var/run"
if [[ -f /usr/lib/x86_64-linux-gnu/ossl-modules/legacy.so ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/ossl-modules"
    cp -L /usr/lib/x86_64-linux-gnu/ossl-modules/legacy.so "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/ossl-modules/"
fi
: > "${ROOTFS_DIR}/etc/ppp/options"
install -m 0600 /dev/null "${ROOTFS_DIR}/etc/ppp/chap-secrets"
# FavorOS Media: libmpv (ffmpeg, libass, …) from build/extra-drivers (os-builder/fetch-extras.sh),
# with its whole dependency closure; libraries already in the image are kept.
MPV_LIB="${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/libmpv.so.2"
if [[ -f "$MPV_LIB" ]]; then
    echo "  + Packing libmpv for FavorOS Media..."
    EL="${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu"
    for lib in "$MPV_LIB" $(LD_LIBRARY_PATH="$EL" ldd "$MPV_LIB" | grep -oE '=> /[^ ]+' | cut -c4-); do
        dest="${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/$(basename "$lib")"
        [[ -e "$dest" || -e "${ROOTFS_DIR}/lib/x86_64-linux-gnu/$(basename "$lib")" ]] || cp -L "$lib" "$dest"
    done
else
    echo "  ! libmpv not found (run os-builder/fetch-extras.sh): FavorOS Media will not play"
fi
# PDF viewer backend: poppler-utils (pdfinfo, pdftocairo, pdftotext).
for pdf_tool in pdfinfo pdftocairo pdftotext; do
    if [[ -f "/usr/bin/${pdf_tool}" ]]; then
        cp -L "/usr/bin/${pdf_tool}" "${ROOTFS_DIR}/usr/bin/${pdf_tool}"
        chmod 0755 "${ROOTFS_DIR}/usr/bin/${pdf_tool}"
        NET_BT_BINS+=("/usr/bin/${pdf_tool}")
    else
        echo "  ! /usr/bin/${pdf_tool} missing (poppler-utils): PDF viewer will not open files"
    fi
done
# Printing: CUPS (cupsd, lp/lpstat/lpadmin, filters, backends, drivers), ghostscript for raster
# printers and avahi-daemon to discover network printers (IPP Everywhere / AirPrint).
if [[ -x /usr/sbin/cupsd ]]; then
    echo "  + Packing CUPS printing system (+ ghostscript, avahi)..."
    for b in /usr/sbin/cupsd /usr/sbin/lpadmin /usr/sbin/lpinfo /usr/sbin/cupsaccept /usr/sbin/cupsenable \
             /usr/sbin/cupsdisable /usr/sbin/cupsreject /usr/sbin/cupsctl /usr/sbin/avahi-daemon; do
        [[ -f "$b" ]] || continue
        cp -L "$b" "${ROOTFS_DIR}${b}"; chmod 0755 "${ROOTFS_DIR}${b}"; NET_BT_BINS+=("$b")
    done
    for b in /usr/bin/lp /usr/bin/lpr /usr/bin/lpq /usr/bin/lprm /usr/bin/lpstat /usr/bin/cancel /usr/bin/lpoptions \
             /usr/bin/ipptool /usr/bin/ippfind /usr/bin/driverless /usr/bin/gs; do
        [[ -f "$b" ]] || continue
        cp -L "$b" "${ROOTFS_DIR}${b}"; chmod 0755 "${ROOTFS_DIR}${b}"; NET_BT_BINS+=("$b")
    done
    mkdir -p "${ROOTFS_DIR}/usr/lib/cups" "${ROOTFS_DIR}/usr/share/cups" "${ROOTFS_DIR}/usr/share/ppd" "${ROOTFS_DIR}/etc/cups" "${ROOTFS_DIR}/etc/avahi"
    cp -aL /usr/lib/cups/. "${ROOTFS_DIR}/usr/lib/cups/" 2>/dev/null || true
    cp -aL /usr/share/cups/. "${ROOTFS_DIR}/usr/share/cups/" 2>/dev/null || true
    cp -aL /usr/share/ppd/. "${ROOTFS_DIR}/usr/share/ppd/" 2>/dev/null || true
    [[ -d /usr/share/ghostscript ]] && cp -aL /usr/share/ghostscript "${ROOTFS_DIR}/usr/share/"
    for f in cupsd.conf cups-files.conf snmp.conf raw.convs raw.types; do
        [[ -f "/etc/cups/$f" ]] && cp -L "/etc/cups/$f" "${ROOTFS_DIR}/etc/cups/"
    done
    # Logs and the spool live in RAM; the configuration (printers.conf, PPDs) is persistent,
    # see favor-init (ServerRoot under /var/lib/favoros/system/cups).
    sed -i 's/^LogFileGroup .*/LogFileGroup root/; s/^SystemGroup .*/SystemGroup root lpadmin/' "${ROOTFS_DIR}/etc/cups/cups-files.conf" 2>/dev/null || true
    # FavorOS test page (PostScript → PDF with ghostscript).
    mkdir -p "${ROOTFS_DIR}/usr/share/favor"
    gs -q -dBATCH -dNOPAUSE -dSAFER -sDEVICE=pdfwrite -sOutputFile="${ROOTFS_DIR}/usr/share/favor/testpage.pdf" \
        "${ROOT_DIR}/config/print/testpage.ps" 2>/dev/null || echo "    ! test page not generated"
    [[ -f /etc/avahi/avahi-daemon.conf ]] && cp -L /etc/avahi/avahi-daemon.conf "${ROOTFS_DIR}/etc/avahi/"
    [[ -f /usr/share/dbus-1/system.d/avahi-dbus.conf ]] && cp -L /usr/share/dbus-1/system.d/avahi-dbus.conf "${ROOTFS_DIR}/usr/share/dbus-1/system.d/"
    # «Print to PDF» (cups-pdf); the backend must be 0700 root to run as root.
    if [[ -f "${EXTRA_DRIVERS}/usr/lib/cups/backend/cups-pdf" ]]; then
        install -m 0700 "${EXTRA_DRIVERS}/usr/lib/cups/backend/cups-pdf" "${ROOTFS_DIR}/usr/lib/cups/backend/cups-pdf"
        mkdir -p "${ROOTFS_DIR}/usr/share/ppd/cups-pdf"
        cp -L "${EXTRA_DRIVERS}"/usr/share/ppd/cups-pdf/*.ppd "${ROOTFS_DIR}/usr/share/ppd/cups-pdf/"
        cp -L "${EXTRA_DRIVERS}/etc/cups/cups-pdf.conf" "${ROOTFS_DIR}/etc/cups/cups-pdf.conf"
        NET_BT_BINS+=("${EXTRA_DRIVERS}/usr/lib/cups/backend/cups-pdf")
    fi
    while IFS= read -r -d '' exe; do
        NET_BT_BINS+=("$exe")
    done < <(find /usr/lib/cups -type f -perm -u+x -print0 2>/dev/null)
    for so in /usr/lib/x86_64-linux-gnu/libgs.so.10 /usr/lib/x86_64-linux-gnu/libcupsfilters.so.2 /usr/lib/x86_64-linux-gnu/libppd.so.2; do
        [[ -e "$so" ]] && NET_BT_BINS+=("$so")
    done
else
    echo "  ! CUPS not installed on the build host: printing will be unavailable"
fi
# Brand assets (boot splash, login, About).
mkdir -p "${ROOTFS_DIR}/usr/share/favoros/brand"
cp "${ROOT_DIR}"/assets/brand/*.svg "${ROOTFS_DIR}/usr/share/favoros/brand/"
mkdir -p "${ROOTFS_DIR}/usr/share/favoros/avatars"
cp "${ROOT_DIR}"/assets/avatars/*.png "${ROOTFS_DIR}/usr/share/favoros/avatars/"
# System sounds (freedesktop sound theme, synthesized by tools/gen-sounds.py); GTK/canberra apps
# find it by name, favor_config::sound plays it.
mkdir -p "${ROOTFS_DIR}/usr/share/sounds" "${ROOTFS_DIR}/etc/gtk-3.0"
cp -r "${ROOT_DIR}/assets/sounds/favoros" "${ROOTFS_DIR}/usr/share/sounds/"
# Release intro soundtracks (tools/gen-intro-sound.py), played by favor-comp with the scene.
mkdir -p "${ROOTFS_DIR}/usr/share/favoros/sounds"
cp -r "${ROOT_DIR}/assets/sounds/release-intro" "${ROOTFS_DIR}/usr/share/favoros/sounds/"
grep -q gtk-sound-theme-name "${ROOTFS_DIR}/etc/gtk-3.0/settings.ini" 2>/dev/null || {
    [[ -s "${ROOTFS_DIR}/etc/gtk-3.0/settings.ini" ]] || echo "[Settings]" > "${ROOTFS_DIR}/etc/gtk-3.0/settings.ini"
    echo "gtk-sound-theme-name=favoros" >> "${ROOTFS_DIR}/etc/gtk-3.0/settings.ini"
}
# GTK apps that draw their own titlebar get minimize and maximize too (GTK's default is close only).
mkdir -p "${ROOTFS_DIR}/etc/gtk-4.0"
for v in 3.0 4.0; do
    ini="${ROOTFS_DIR}/etc/gtk-${v}/settings.ini"
    [[ -s "$ini" ]] || echo "[Settings]" > "$ini"
    grep -q gtk-decoration-layout "$ini" || echo "gtk-decoration-layout=:minimize,maximize,close" >> "$ini"
done
# Compatibility with WiLi OS names (old binfmt module parameter, old shortcuts).
ln -sf favor-win "${ROOTFS_DIR}/usr/bin/winos-exec"
ln -sf favor-win "${ROOTFS_DIR}/usr/bin/winos"
# Service manager: systemd-compatible commands (units from /usr/lib/systemd/system etc.).
for cmd in systemctl journalctl service; do
    ln -sf favor-svc "${ROOTFS_DIR}/usr/bin/${cmd}"
done
mkdir -p "${ROOTFS_DIR}/usr/sbin" "${ROOTFS_DIR}/usr/lib/systemd/system" "${ROOTFS_DIR}/etc/systemd/system"
ln -sf ../bin/favor-svc "${ROOTFS_DIR}/usr/sbin/service"
ln -sf ../bin/favor-svc "${ROOTFS_DIR}/usr/sbin/shutdown"
# reboot / poweroff / halt (BusyBox used to provide them): favor-svc signals PID 1 by its name.
for cmd in reboot poweroff halt; do
    ln -sf ../bin/favor-svc "${ROOTFS_DIR}/usr/sbin/${cmd}"
    ln -sf ../usr/bin/favor-svc "${ROOTFS_DIR}/bin/${cmd}"
done
# Distro containers: package managers of Ubuntu/Debian, Fedora and Arch (+AUR) on the host.
for cmd in apt apt-get apt-cache dpkg dnf yum rpm pacman yay paru; do
    ln -sf favor-box "${ROOTFS_DIR}/usr/bin/${cmd}"
done
# A WiLi OS stage 1 (initramfs still on the ESP) switch_roots into /sbin/winos-init.
ln -sf favor-init "${ROOTFS_DIR}/sbin/winos-init"
# X11 programs and AppImages: XWayland (started by favor-comp), xkbcomp, FUSE 2/3 for AppImages,
# curl (verified HTTPS downloads for favor-box)
# and the X11/GTK client libraries such programs expect from the system.
echo "  + Packing XWayland, FUSE and X11/GTK client libraries..."
for b in /usr/bin/Xwayland /usr/bin/xkbcomp /usr/bin/fusermount3 /usr/bin/curl /usr/bin/gdbus; do
    [[ -f "$b" ]] || { echo "    ! $b missing"; continue; }
    cp -L "$b" "${ROOTFS_DIR}${b}"; chmod 0755 "${ROOTFS_DIR}${b}"; NET_BT_BINS+=("$b")
done
ln -sf fusermount3 "${ROOTFS_DIR}/usr/bin/fusermount"
mkdir -p "${ROOTFS_DIR}/usr/share/X11"
[[ -d /usr/share/X11/xkb && ! -d "${ROOTFS_DIR}/usr/share/X11/xkb" ]] && cp -aL /usr/share/X11/xkb "${ROOTFS_DIR}/usr/share/X11/"
for lib in libfuse.so.2 libfuse3.so.4 libxcb-icccm.so.4 libxcb-keysyms.so.1 libxcb-render-util.so.0 libxcb-cursor.so.0 \
           libxcb-image.so.0 libxcb-util.so.1 libxcb-xinerama.so.0 libxcb-xinput.so.0 libXcursor.so.1 libXi.so.6 \
           libXdamage.so.1 libXcomposite.so.1 libXinerama.so.1 libXtst.so.6 libXss.so.1 libXrandr.so.2 \
           libgtk-3.so.0 libgdk-3.so.0 libnss3.so libnssutil3.so libsmime3.so libnspr4.so libsecret-1.so.0 \
           libnotify.so.4 libatk-bridge-2.0.so.0 libcups.so.2 libgbm.so.1 libdrm.so.2 libasound.so.2; do
    f="/usr/lib/x86_64-linux-gnu/${lib}"
    [[ -e "$f" ]] || continue
    cp -aL "$f" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/${lib}"
    NET_BT_BINS+=("$f")
done
# GTK3 runtime data (immodules, schemas) for GTK/Electron programs.
for d in /usr/lib/x86_64-linux-gnu/gtk-3.0 /usr/share/glib-2.0/schemas; do
    [[ -d "$d" ]] && mkdir -p "${ROOTFS_DIR}${d}" && cp -aL "$d/." "${ROOTFS_DIR}${d}/" 2>/dev/null
done
# Network places in Files (SFTP, FTP, SMB, WebDAV, later clouds): rclone mounts them through
# FUSE (fusermount3 is setuid below), so every program — Windows ones too — sees plain folders.
if [[ -f "${EXTRA_DRIVERS}/usr/bin/rclone" ]]; then
    echo "  + Packing rclone (network places)..."
    install -m 0755 "${EXTRA_DRIVERS}/usr/bin/rclone" "${ROOTFS_DIR}/usr/bin/rclone"
fi
# Archives in Files and on the desktop: zip (compress with deflate, large files) and 7-Zip
# (.7z and other formats; unzip and tar are there already).
if [[ -f "${EXTRA_DRIVERS}/usr/bin/zip" ]]; then
    install -m 0755 "${EXTRA_DRIVERS}/usr/bin/zip" "${ROOTFS_DIR}/usr/bin/zip"
    NET_BT_BINS+=("${EXTRA_DRIVERS}/usr/bin/zip")
fi
if [[ -f "${EXTRA_DRIVERS}/usr/lib/7zip/7z" ]]; then
    echo "  + Packing zip and 7-Zip..."
    mkdir -p "${ROOTFS_DIR}/usr/lib/7zip"
    cp -a "${EXTRA_DRIVERS}/usr/lib/7zip/7z" "${EXTRA_DRIVERS}/usr/lib/7zip/7z.so" "${ROOTFS_DIR}/usr/lib/7zip/"
    NET_BT_BINS+=("${EXTRA_DRIVERS}/usr/lib/7zip/7z" "${EXTRA_DRIVERS}/usr/lib/7zip/7z.so")
    printf '#!/bin/sh\nexec /usr/lib/7zip/7z "$@"\n' > "${ROOTFS_DIR}/usr/bin/7z"
    chmod 0755 "${ROOTFS_DIR}/usr/bin/7z"
fi
# GTK image loading (Firefox's own window buttons, GTK app icons). gdk-pixbuf 2.44 identifies
# formats through the shared MIME database and decodes through glycin's sandboxed loaders
# (/usr/libexec/glycin-loaders, run with bwrap). Without them GTK programs show empty circles
# instead of their icons.
if [[ -d /usr/share/mime && -d "/usr/libexec/glycin-loaders/2+" ]]; then
    echo "  + Packing shared MIME database and glycin image loaders..."
    mkdir -p "${ROOTFS_DIR}/usr/share/mime" "${ROOTFS_DIR}/usr/libexec/glycin-loaders/2+" \
        "${ROOTFS_DIR}/usr/share/glycin-loaders/2+/conf.d"
    cp -a /usr/share/mime/. "${ROOTFS_DIR}/usr/share/mime/"
    for loader in glycin-image-rs glycin-svg; do
        [[ -x "/usr/libexec/glycin-loaders/2+/${loader}" ]] || continue
        cp -L "/usr/libexec/glycin-loaders/2+/${loader}" "${ROOTFS_DIR}/usr/libexec/glycin-loaders/2+/"
        cp -L "/usr/share/glycin-loaders/2+/conf.d/${loader}.conf" "${ROOTFS_DIR}/usr/share/glycin-loaders/2+/conf.d/"
        NET_BT_BINS+=("/usr/libexec/glycin-loaders/2+/${loader}")
    done
else
    echo "ERROR: shared-mime-info or glycin-loaders missing on the build machine (GTK icons would be empty)" >&2
    exit 1
fi
# sudo for administrators (group `sudo`), with their own password: sudo-rs + a minimal PAM
# stack (pam_unix against /etc/shadow).
SUDO_SRC=/usr/lib/cargo/bin/sudo
[[ -x "$SUDO_SRC" ]] || SUDO_SRC=/usr/bin/sudo
if [[ -x "$SUDO_SRC" && -f /usr/lib/x86_64-linux-gnu/security/pam_unix.so ]]; then
    echo "  + Packing sudo (administrators, own password) + PAM..."
    install -m 4755 -o root -g root "$(readlink -f "$SUDO_SRC")" "${ROOTFS_DIR}/usr/bin/sudo" 2>/dev/null \
        || { cp -L "$SUDO_SRC" "${ROOTFS_DIR}/usr/bin/sudo"; chmod 4755 "${ROOTFS_DIR}/usr/bin/sudo"; }
    NET_BT_BINS+=("$(readlink -f "$SUDO_SRC")")
    SEC="${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/security"
    mkdir -p "$SEC" "${ROOTFS_DIR}/etc/pam.d" "${ROOTFS_DIR}/etc/sudoers.d"
    for m in pam_unix pam_deny pam_permit pam_env pam_rootok; do
        cp -L "/usr/lib/x86_64-linux-gnu/security/$m.so" "$SEC/"
        NET_BT_BINS+=("/usr/lib/x86_64-linux-gnu/security/$m.so")
    done
    [[ -x /usr/sbin/unix_chkpwd ]] && cp -L /usr/sbin/unix_chkpwd "${ROOTFS_DIR}/usr/sbin/" && NET_BT_BINS+=(/usr/sbin/unix_chkpwd)
    for svc in sudo sudo-i; do
        printf 'auth     required pam_unix.so\naccount  required pam_unix.so\nsession  required pam_permit.so\n' \
            > "${ROOTFS_DIR}/etc/pam.d/$svc"
    done
    printf 'auth     required pam_deny.so\naccount  required pam_deny.so\npassword required pam_deny.so\nsession  required pam_deny.so\n' \
        > "${ROOTFS_DIR}/etc/pam.d/other"
    # su (instructions use it too): root switches without a password, others type the target's.
    SU_SRC="$(dirname "$SUDO_SRC")/su"
    if [[ -x "$SU_SRC" ]]; then
        install -m 4755 -o root -g root "$(readlink -f "$SU_SRC")" "${ROOTFS_DIR}/usr/bin/su" 2>/dev/null \
            || { cp -L "$SU_SRC" "${ROOTFS_DIR}/usr/bin/su"; chmod 4755 "${ROOTFS_DIR}/usr/bin/su"; }
        NET_BT_BINS+=("$(readlink -f "$SU_SRC")")
    fi
    printf 'auth     sufficient pam_rootok.so\nauth     required pam_unix.so\naccount  required pam_unix.so\nsession  required pam_permit.so\n' \
        > "${ROOTFS_DIR}/etc/pam.d/su"
    cp "${ROOTFS_DIR}/etc/pam.d/su" "${ROOTFS_DIR}/etc/pam.d/su-l"
    cat > "${ROOTFS_DIR}/etc/sudoers" <<'SUDOERS'
# FavorOS: administrators (Settings → Users) run commands as root with their own password.
Defaults env_reset
Defaults pwfeedback
Defaults secure_path="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/var/lib/favoros/boxes/bin"
Defaults timestamp_timeout=5
root  ALL=(ALL:ALL) ALL
%sudo ALL=(ALL:ALL) ALL
@includedir /etc/sudoers.d
SUDOERS
    chmod 0440 "${ROOTFS_DIR}/etc/sudoers"
fi
# Screen reader voice: espeak-ng (from build/extra-drivers), Russian/Ukrainian/English only.
ESPEAK_LIB="${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu"
if [[ -f "${EXTRA_DRIVERS}/usr/bin/espeak-ng" && -d "${ESPEAK_LIB}/espeak-ng-data" ]]; then
    echo "  + Packing espeak-ng (ru, uk, en)..."
    cp -L "${EXTRA_DRIVERS}/usr/bin/espeak-ng" "${ROOTFS_DIR}/usr/bin/espeak-ng"
    chmod 0755 "${ROOTFS_DIR}/usr/bin/espeak-ng"
    for so in "${ESPEAK_LIB}"/libespeak-ng.so.1* "${ESPEAK_LIB}"/libpcaudio.so.0* "${ESPEAK_LIB}"/libsonic.so.0*; do
        [[ -e "$so" ]] && cp -a "$so" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/"
    done
    ED="${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/espeak-ng-data"
    mkdir -p "$ED"
    for f in "${ESPEAK_LIB}/espeak-ng-data"/*; do
        case "$(basename "$f")" in
            *_dict) ;;
            *) cp -a "$f" "$ED/" ;;
        esac
    done
    for d in ru en uk; do
        cp -a "${ESPEAK_LIB}/espeak-ng-data/${d}_dict" "$ED/" 2>/dev/null || true
    done
    NET_BT_BINS+=("${ROOTFS_DIR}/usr/bin/espeak-ng" "${ESPEAK_LIB}/libespeak-ng.so.1" "${ESPEAK_LIB}/libpcaudio.so.0" "${ESPEAK_LIB}/libsonic.so.0")
fi
if [[ -f "${EXTRA_DRIVERS}/usr/bin/dbus-daemon" ]]; then
    cp -L "${EXTRA_DRIVERS}/usr/bin/dbus-daemon" "${ROOTFS_DIR}/usr/bin/dbus-daemon"
    chmod 0755 "${ROOTFS_DIR}/usr/bin/dbus-daemon"
    NET_BT_BINS+=("${EXTRA_DRIVERS}/usr/bin/dbus-daemon")
fi
cp -L /usr/share/dbus-1/system.conf "${ROOTFS_DIR}/usr/share/dbus-1/system.conf" 2>/dev/null || true
cp -L /usr/share/dbus-1/session.conf "${ROOTFS_DIR}/usr/share/dbus-1/session.conf" 2>/dev/null || true
cp -L /usr/share/dbus-1/system.d/bluetooth.conf "${ROOTFS_DIR}/usr/share/dbus-1/system.d/bluetooth.conf" 2>/dev/null || true
cp -L /usr/share/misc/pci.ids "${ROOTFS_DIR}/usr/share/misc/pci.ids" 2>/dev/null || true
cp -L /usr/share/misc/usb.ids "${ROOTFS_DIR}/usr/share/misc/usb.ids" 2>/dev/null || true

# Pack Modern Firewall (nftables) + Remote Management Servers: SSH (Dropbear) & RDP (xrdp + libvnc.so)
echo "  + Packing nftables firewall + Remote Management servers (Dropbear SSH + xrdp RDP)..."
REMOTE_FW_BINS=()
if [[ -f /usr/sbin/nft ]]; then
    cp -L /usr/sbin/nft "${ROOTFS_DIR}/usr/sbin/nft"
    chmod 0755 "${ROOTFS_DIR}/usr/sbin/nft"
    REMOTE_FW_BINS+=(/usr/sbin/nft)
fi
if [[ -f "${EXTRA_DRIVERS}/usr/sbin/dropbear" ]]; then
    mkdir -p "${ROOTFS_DIR}/etc/dropbear" "${ROOTFS_DIR}/root/.ssh"
    chmod 0700 "${ROOTFS_DIR}/root/.ssh"
    # Optional maintainer keys for remote diagnostics (kept outside the repository).
    # SSH stays off until it is enabled in Settings -> Remote access.
    EXTRA_SSH_KEYS="${FAVOR_EXTRA_AUTHORIZED_KEYS:-$HOME/.ssh/favor_access.pub}"
    [[ -f "${EXTRA_SSH_KEYS}" ]] || EXTRA_SSH_KEYS="$HOME/.ssh/wili_access.pub"  # key created before the rename
    if [[ -f "${EXTRA_SSH_KEYS}" ]]; then
        cat "${EXTRA_SSH_KEYS}" >> "${ROOTFS_DIR}/root/.ssh/authorized_keys"
        chmod 0600 "${ROOTFS_DIR}/root/.ssh/authorized_keys"
        echo "    + authorized_keys: $(wc -l < "${EXTRA_SSH_KEYS}") key(s) from ${EXTRA_SSH_KEYS}"
    fi
    cp -L "${EXTRA_DRIVERS}/usr/sbin/dropbear" "${ROOTFS_DIR}/usr/sbin/dropbear"
    chmod 0755 "${ROOTFS_DIR}/usr/sbin/dropbear"
    REMOTE_FW_BINS+=("${EXTRA_DRIVERS}/usr/sbin/dropbear")
    for db_tool in dropbearkey dbclient dropbearconvert; do
        if [[ -f "${EXTRA_DRIVERS}/usr/bin/${db_tool}" ]]; then
            cp -L "${EXTRA_DRIVERS}/usr/bin/${db_tool}" "${ROOTFS_DIR}/usr/bin/${db_tool}"
            chmod 0755 "${ROOTFS_DIR}/usr/bin/${db_tool}"
            REMOTE_FW_BINS+=("${EXTRA_DRIVERS}/usr/bin/${db_tool}")
        fi
    done
    for tlib in libtomcrypt.so* libtommath.so*; do
        for f in "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu"/${tlib}; do
            [[ -e "$f" ]] || continue
            cp -a "$f" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/"
            [[ -f "$f" && ! -L "$f" ]] && REMOTE_FW_BINS+=("$f")
        done
    done
fi
if [[ -f "${EXTRA_DRIVERS}/usr/sbin/xrdp" ]]; then
    mkdir -p "${ROOTFS_DIR}/etc/xrdp" \
             "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/xrdp" \
             "${ROOTFS_DIR}/usr/share/xrdp" \
             "${ROOTFS_DIR}/run/xrdp"
    cp -L "${EXTRA_DRIVERS}/usr/sbin/xrdp" "${ROOTFS_DIR}/usr/sbin/xrdp"
    chmod 0755 "${ROOTFS_DIR}/usr/sbin/xrdp"
    REMOTE_FW_BINS+=("${EXTRA_DRIVERS}/usr/sbin/xrdp")
    if [[ -f "${EXTRA_DRIVERS}/usr/bin/xrdp-keygen" ]]; then
        cp -L "${EXTRA_DRIVERS}/usr/bin/xrdp-keygen" "${ROOTFS_DIR}/usr/bin/xrdp-keygen"
        chmod 0755 "${ROOTFS_DIR}/usr/bin/xrdp-keygen"
        REMOTE_FW_BINS+=("${EXTRA_DRIVERS}/usr/bin/xrdp-keygen")
    fi
    # Channel helper (sound, clipboard) and PipeWire's xrdp sound module: remote sessions
    # play into the RDP viewer.
    if [[ -f "${EXTRA_DRIVERS}/usr/sbin/xrdp-chansrv" ]]; then
        cp -L "${EXTRA_DRIVERS}/usr/sbin/xrdp-chansrv" "${ROOTFS_DIR}/usr/sbin/xrdp-chansrv"
        chmod 0755 "${ROOTFS_DIR}/usr/sbin/xrdp-chansrv"
        REMOTE_FW_BINS+=("${EXTRA_DRIVERS}/usr/sbin/xrdp-chansrv")
    fi
    PW_XRDP="${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/pipewire-0.3/libpipewire-module-xrdp.so"
    if [[ -f "$PW_XRDP" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/pipewire-0.3"
        cp -L "$PW_XRDP" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/pipewire-0.3/"
    fi
    for xso in "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/xrdp"/*.so*; do
        [[ -e "$xso" ]] || continue
        cp -a "$xso" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/xrdp/"
        [[ -f "$xso" && ! -L "$xso" ]] && REMOTE_FW_BINS+=("$xso")
    done
    cp -a "${EXTRA_DRIVERS}/etc/xrdp/." "${ROOTFS_DIR}/etc/xrdp/" 2>/dev/null || true
    cp -a "${EXTRA_DRIVERS}/usr/share/xrdp/." "${ROOTFS_DIR}/usr/share/xrdp/" 2>/dev/null || true
    # Generate self-signed TLS 1.2/1.3 certificate and RSA keypair for xrdp out of the box
    if command -v openssl >/dev/null 2>&1; then
        openssl req -x509 -newkey rsa:2048 -nodes \
            -keyout "${ROOTFS_DIR}/etc/xrdp/key.pem" \
            -out "${ROOTFS_DIR}/etc/xrdp/cert.pem" \
            -days 3650 -subj "/CN=FavorOS-PC/O=FavorOS" >/dev/null 2>&1 || true
        chmod 0600 "${ROOTFS_DIR}/etc/xrdp/key.pem" 2>/dev/null || true
    fi
    if [[ -f "${EXTRA_DRIVERS}/usr/bin/xrdp-keygen" ]]; then
        LD_LIBRARY_PATH="${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/xrdp" \
            "${EXTRA_DRIVERS}/usr/bin/xrdp-keygen" xrdp "${ROOTFS_DIR}/etc/xrdp/rsakeys.ini" 2048 >/dev/null 2>&1 || true
        chmod 0600 "${ROOTFS_DIR}/etc/xrdp/rsakeys.ini" 2>/dev/null || true
    fi
    # Default /etc/xrdp/xrdp.ini bridged directly to the favor-comp desktop (127.0.0.1:5901)
    cat > "${ROOTFS_DIR}/etc/xrdp/xrdp.ini" <<'EOF'
[Globals]
ini_version=1
fork=true
port=3389
tcp_nodelay=true
tcp_keepalive=true
security_layer=tls
crypt_level=high
certificate=/etc/xrdp/cert.pem
key_file=/etc/xrdp/key.pem
ssl_protocols=TLSv1.2, TLSv1.3
autorun=FavorOS
allow_channels=true
allow_multimon=false
bitmap_cache=true
bitmap_compression=true
bulk_compression=true
max_bpp=32
new_cursors=true
use_fastpath=both
ls_title=FavorOS Remote Desktop

[Logging]
LogFile=/run/favor-xrdp.log
LogLevel=INFO
EnableSyslog=false

[Channels]
rdpdr=false
rdpsnd=false
drdynvc=true
cliprdr=true
rail=false
xrdpvr=false

[FavorOS]
name=FavorOS Desktop
lib=libvnc.so
ip=127.0.0.1
port=5901
username=na
password=
EOF
fi

# Pack Fish 4.9 Interactive Shell + Styled WezTerm Aurora Terminal Emulator + Terminfo
echo "  + Packing Fish 4.9 shell + FavorOS Aurora WezTerm + terminfo..."
SHELL_TERM_BINS=()
if [[ -d /usr/share/terminfo ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/terminfo"
    for ti_sub in a d l r s t v w x; do
        if [[ -d "/usr/share/terminfo/${ti_sub}" ]]; then
            cp -a "/usr/share/terminfo/${ti_sub}" "${ROOTFS_DIR}/usr/share/terminfo/"
        fi
    done
fi
# bash: FavorOS prompt, colours, completion and history (config/bash).
install -D -m 0644 "${ROOT_DIR}/config/bash/favoros.bashrc" "${ROOTFS_DIR}/etc/bash.bashrc"
install -D -m 0644 "${ROOT_DIR}/config/bash/favoros.bashrc" "${ROOTFS_DIR}/etc/profile.d/favoros.sh"
install -D -m 0644 "${ROOT_DIR}/config/bash/inputrc" "${ROOTFS_DIR}/etc/inputrc"
cat > "${ROOTFS_DIR}/etc/profile" <<'PROFILE'
# Login shells (console, SSH): the same environment and prompt as the Terminal.
for f in /etc/profile.d/*.sh; do [ -r "$f" ] && . "$f"; done
PROFILE
if [[ -d /usr/share/bash-completion ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/bash-completion"
    cp -a /usr/share/bash-completion/. "${ROOTFS_DIR}/usr/share/bash-completion/"
fi
if [[ -f "${EXTRA_DRIVERS}/usr/bin/wezterm-gui" ]]; then
    mkdir -p "${ROOTFS_DIR}/etc/wezterm" \
             "${ROOTFS_DIR}/etc/xdg/wezterm" \
             "${ROOTFS_DIR}/root/.config/wezterm" \
             "${ROOTFS_DIR}/usr/share/wezterm"
    cp -L "${EXTRA_DRIVERS}/usr/bin/wezterm-gui" "${ROOTFS_DIR}/usr/bin/wezterm-gui"
    chmod 0755 "${ROOTFS_DIR}/usr/bin/wezterm-gui"
    SHELL_TERM_BINS+=("${EXTRA_DRIVERS}/usr/bin/wezterm-gui")
    if [[ -f "${EXTRA_DRIVERS}/usr/bin/wezterm" ]]; then
        cp -L "${EXTRA_DRIVERS}/usr/bin/wezterm" "${ROOTFS_DIR}/usr/bin/wezterm"
        chmod 0755 "${ROOTFS_DIR}/usr/bin/wezterm"
        SHELL_TERM_BINS+=("${EXTRA_DRIVERS}/usr/bin/wezterm")
    fi
    if [[ -f "${ROOT_DIR}/config/wezterm/wezterm.lua" ]]; then
        cp "${ROOT_DIR}/config/wezterm/wezterm.lua" "${ROOTFS_DIR}/etc/wezterm/wezterm.lua"
        cp "${ROOT_DIR}/config/wezterm/wezterm.lua" "${ROOTFS_DIR}/etc/xdg/wezterm/wezterm.lua"
        cp "${ROOT_DIR}/config/wezterm/wezterm.lua" "${ROOTFS_DIR}/root/.config/wezterm/wezterm.lua"
    fi
    if [[ -f "${ROOT_DIR}/config/wezterm/make-aurora-bg.py" ]]; then
        python3 "${ROOT_DIR}/config/wezterm/make-aurora-bg.py" "${ROOTFS_DIR}/usr/share/wezterm"
    fi
fi

# Pack Flatpak 1.18.4 + Bubblewrap (bwrap) + Flathub GPG + TLS CA bundle for FavorOS App Store
echo "  + Packing Flatpak App Store runtime (flatpak + bwrap + Flathub + TLS certs)..."
mkdir -p "${ROOTFS_DIR}/etc/favoros" \
         "${ROOTFS_DIR}/etc/ssl/certs" \
         "${ROOTFS_DIR}/usr/libexec" \
         "${ROOTFS_DIR}/usr/share/flatpak" \
         "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/gio/modules"
if [[ -f "${ROOT_DIR}/config/flathub.flatpakrepo" ]]; then
    cp "${ROOT_DIR}/config/flathub.flatpakrepo" "${ROOTFS_DIR}/etc/favoros/flathub.flatpakrepo"
fi
if [[ -f /etc/ssl/certs/ca-certificates.crt ]]; then
    cp -L /etc/ssl/certs/ca-certificates.crt "${ROOTFS_DIR}/etc/ssl/certs/ca-certificates.crt"
fi
FLATPAK_BINS=()
for tool in /usr/bin/flatpak /usr/bin/bwrap /usr/bin/xdg-dbus-proxy /usr/bin/fusermount3 \
            /usr/bin/gpg /usr/bin/gpgv /usr/bin/gpgconf /usr/bin/curl; do
    if [[ -f "$tool" ]]; then
        cp -L "$tool" "${ROOTFS_DIR}/usr/bin/$(basename "$tool")"
        chmod 0755 "${ROOTFS_DIR}/usr/bin/$(basename "$tool")"
        FLATPAK_BINS+=("$tool")
    fi
done
for helper in /usr/libexec/flatpak-portal /usr/libexec/flatpak-session-helper \
              /usr/libexec/flatpak-validate-icon /usr/libexec/flatpak-oci-authenticator \
              /usr/libexec/xdg-desktop-portal /usr/libexec/xdg-document-portal \
              /usr/libexec/xdg-permission-store; do
    if [[ -f "$helper" ]]; then
        cp -L "$helper" "${ROOTFS_DIR}/usr/libexec/$(basename "$helper")"
        chmod 0755 "${ROOTFS_DIR}/usr/libexec/$(basename "$helper")"
        FLATPAK_BINS+=("$helper")
    fi
done
# Desktop portals: upstream frontend + document portal, FavorOS backend (favor-portal/favor-picker).
mkdir -p "${ROOTFS_DIR}/usr/share/dbus-1/services" "${ROOTFS_DIR}/usr/share/xdg-desktop-portal/portals"
for svc in org.freedesktop.portal.Desktop org.freedesktop.portal.Documents org.freedesktop.impl.portal.PermissionStore \
           org.freedesktop.portal.Flatpak; do
    [[ -f "/usr/share/dbus-1/services/${svc}.service" ]] && cp "/usr/share/dbus-1/services/${svc}.service" "${ROOTFS_DIR}/usr/share/dbus-1/services/"
done
cp "${ROOT_DIR}/crates/favor-portal/data/org.freedesktop.impl.portal.desktop.favor.service" "${ROOTFS_DIR}/usr/share/dbus-1/services/"
# «Show in folder» in each person's session (Flatpak apps, browsers through the portal).
cp "${ROOT_DIR}/crates/favor-portal/data/org.freedesktop.FileManager1.service" "${ROOTFS_DIR}/usr/share/dbus-1/services/"
cp "${ROOT_DIR}/crates/favor-notifyd/data/org.freedesktop.Notifications.service" "${ROOTFS_DIR}/usr/share/dbus-1/services/"
cp "${ROOT_DIR}/crates/favor-portal/data/favor.portal" "${ROOTFS_DIR}/usr/share/xdg-desktop-portal/portals/"
# GLib starts every desktop application through gio-launch-desktop (looked up in PATH): without
# it the portal's OpenURI did nothing, so Flatpak apps (Spotify sign-in, «Open in browser») could
# not open links.
GIO_LD=/usr/lib/x86_64-linux-gnu/glib-2.0/gio-launch-desktop
[[ -x "$GIO_LD" ]] || { echo "ERROR: $GIO_LD (libglib2.0-bin) is needed on the build machine" >&2; exit 1; }
mkdir -p "${ROOTFS_DIR}$(dirname "$GIO_LD")"
cp -L "$GIO_LD" "${ROOTFS_DIR}${GIO_LD}"
cp -L "$GIO_LD" "${ROOTFS_DIR}/usr/bin/gio-launch-desktop"
cp "${ROOT_DIR}/crates/favor-portal/data/favor-portals.conf" "${ROOTFS_DIR}/usr/share/xdg-desktop-portal/"
# Screen capture for OBS & co.: xdg-desktop-portal-wlr (ScreenCast/Screenshot over the
# compositor's wlr-screencopy into PipeWire), whole screen without a chooser prompt.
if [[ -f "${EXTRA_DRIVERS}/usr/libexec/xdg-desktop-portal-wlr" ]]; then
    echo "  + Packing xdg-desktop-portal-wlr (screen capture)..."
    install -m 0755 "${EXTRA_DRIVERS}/usr/libexec/xdg-desktop-portal-wlr" "${ROOTFS_DIR}/usr/libexec/xdg-desktop-portal-wlr"
    NET_BT_BINS+=("${EXTRA_DRIVERS}/usr/libexec/xdg-desktop-portal-wlr")
    cp "${EXTRA_DRIVERS}/usr/share/xdg-desktop-portal/portals/wlr.portal" "${ROOTFS_DIR}/usr/share/xdg-desktop-portal/portals/"
    cp "${EXTRA_DRIVERS}/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.wlr.service" "${ROOTFS_DIR}/usr/share/dbus-1/services/"
    rm -f "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/libinih.so.1"
    cp -L "${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu/libinih.so.1" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/libinih.so.1"
    mkdir -p "${ROOTFS_DIR}/etc/xdg/xdg-desktop-portal-wlr"
    printf '[screencast]\nchooser_type=none\nmax_fps=60\n' > "${ROOTFS_DIR}/etc/xdg/xdg-desktop-portal-wlr/config"
fi
if [[ -d /usr/share/flatpak/triggers ]]; then
    cp -a /usr/share/flatpak/triggers "${ROOTFS_DIR}/usr/share/flatpak/"
fi
if [[ -d /usr/lib/x86_64-linux-gnu/gio/modules ]]; then
    for gm in libgiognutls.so giomodule.cache; do
        if [[ -f "/usr/lib/x86_64-linux-gnu/gio/modules/${gm}" ]]; then
            cp -L "/usr/lib/x86_64-linux-gnu/gio/modules/${gm}" "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/gio/modules/${gm}"
        fi
    done
    if [[ -f /usr/lib/x86_64-linux-gnu/gio/modules/libgiognutls.so ]]; then
        FLATPAK_BINS+=(/usr/lib/x86_64-linux-gnu/gio/modules/libgiognutls.so)
    fi
fi

# squashfs-tools: the installer and updates turn the downloaded xz image into an uncompressed one
# on the disk (favor_sys::image), so programs start without decompression.
SQUASHFS_BINS=()
for t in mksquashfs unsquashfs; do
    tp="$(command -v "$t" || true)"
    [[ -n "$tp" ]] || { echo "ERROR: $t (squashfs-tools 4.6+) is needed on the build machine" >&2; exit 1; }
    cp -L "$tp" "${ROOTFS_DIR}/usr/bin/$t"
    chmod 0755 "${ROOTFS_DIR}/usr/bin/$t"
    SQUASHFS_BINS+=("$tp")
done

# Resolve transitive dynamic library dependencies for all FavorOS binaries, Wine core, Flatpak, and runtime libs
echo "  + Resolving shared library dependencies..."
copy_deps "${ROOTFS_DIR}" \
    "${INIT_BIN}" "${FAVOR_BIN}" "${FIREWALL_BIN}" "${BUSYBOX_BIN}" \
    "${COMP_BIN}" ${FAVOR_APP_BINS[@]+"${FAVOR_APP_BINS[@]}"} ${SEATD_BIN:+"${SEATD_BIN}"} ${GBM_LIB:+"${GBM_LIB}"} ${UDEV_BIN:+"${UDEV_BIN}"} \
    "${MDADM_BIN}" "${SFDISK_BIN}" "${MKFS_VFAT_BIN}" "${MKFS_EXT4_BIN}" "${BLKID_BIN}" "${EFIBOOTMGR_BIN}" \
    ${MODPROBE_BIN:+"${MODPROBE_BIN}"} \
    ${NET_BT_BINS[@]+"${NET_BT_BINS[@]}"} \
    ${REMOTE_FW_BINS[@]+"${REMOTE_FW_BINS[@]}"} \
    "${SQUASHFS_BINS[@]}" \
    ${SHELL_TERM_BINS[@]+"${SHELL_TERM_BINS[@]}"} \
    ${NVIDIA_EXTRA_DEPS[@]+"${NVIDIA_EXTRA_DEPS[@]}"} \
    "${FLATPAK_BINS[@]}" \
    "${EXTRA_LIBS[@]}" \
    "${ROOTFS_DIR}/opt/wine-stable/bin/wine" \
    "${ROOTFS_DIR}/opt/wine-stable/bin/wineserver" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/ntdll.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/win32u.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/winewayland.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/winealsa.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/winevulkan.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/ws2_32.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/bcrypt.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/crypt32.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/secur32.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/winegstreamer.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-unix/winedmo.so" \
    "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/libvkd3d.so.1" \
    "${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu/libvkd3d-shader.so.1"

# GStreamer for Windows programs' video and audio (Wine's winegstreamer): core, base, the
# demuxers/parsers Wine's media pipeline builds and FFmpeg decoders; libraries from extra-drivers.
GST_SRC="${EXTRA_DRIVERS}/usr/lib/x86_64-linux-gnu"
if [[ -d "${GST_SRC}/gstreamer-1.0" ]]; then
    echo "  + Packing GStreamer (video/audio for Windows programs)"
    GST_DST="${ROOTFS_DIR}/usr/lib/x86_64-linux-gnu"
    mkdir -p "${GST_DST}/gstreamer-1.0" "${GST_DST}/gstreamer1.0/gstreamer-1.0"
    cp -a "${GST_SRC}"/libgst*.so* "${GST_DST}/"
    GST_ELF=()
    for pl in coreelements playback typefindfunctions app audioconvert audioresample videoconvertscale \
              videorate volume ogg vorbis opus theora pbtypes rawparse isomp4 matroska avi wavparse \
              audioparsers id3demux mpg123 apetag flac libav videoparsersbad; do
        f="${GST_SRC}/gstreamer-1.0/libgst${pl}.so"
        [[ -f "$f" ]] || { echo "    ! GStreamer plugin ${pl} not found"; continue; }
        cp -a "$f" "${GST_DST}/gstreamer-1.0/"
        GST_ELF+=("$f")
    done
    [[ -x "${GST_SRC}/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner" ]] && \
        cp -a "${GST_SRC}/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner" "${GST_DST}/gstreamer1.0/gstreamer-1.0/"
    # Libraries the plugins need that the image does not have yet (looked up in extra-drivers
    # first, then on the build host).
    LD_LIBRARY_PATH="${GST_SRC}" ldd "${GST_ELF[@]}" "${GST_SRC}"/libgst*.so* 2>/dev/null | awk '/=> \//{print $3}' | sort -u |
    while read -r lib; do
        [[ -e "${ROOTFS_DIR}${lib}" || -e "${GST_DST}/$(basename "$lib")" ]] && continue
        cp -L "$lib" "${GST_DST}/$(basename "$lib")"
    done
else
    echo "WARNING: GStreamer missing (run os-builder/fetch-extras.sh): video in Windows programs will not play" >&2
fi

# Licence texts of everything in the image (GPL/LGPL/OFL/MIT require shipping them).
"${ROOT_DIR}/os-builder/collect-licenses.sh" "${ROOTFS_DIR}" "${ROOT_DIR}" "${BUILD_DIR}"

echo "[4/5] Compressing immutable FavorOS RootFS -> ${ROOTFS_SQSH} (SquashFS zstd)..."
rm -f "${ROOTFS_SQSH}"
# System files belong to root (the build runs unprivileged); /root stays private.
chmod 0700 "${ROOTFS_DIR}/root"
mkdir -p "${ROOTFS_DIR}/var/tmp" && chmod 1777 "${ROOTFS_DIR}/var/tmp"
# Sanity check: the image must not ship without the basics (network, shell, mounts).
for t in /bin/sh /usr/bin/bash /bin/ip /usr/sbin/dhcpcd /bin/mount /usr/sbin/modprobe /usr/sbin/hwclock \
         /bin/ps /bin/grep /bin/sed /bin/tar /bin/xz /bin/zstd /bin/bzip2 /bin/gzip \
         /usr/bin/favor-comp /sbin/favor-init; do
    [[ -e "${ROOTFS_DIR}${t}" || -L "${ROOTFS_DIR}${t}" ]] || { echo "  ! image is missing ${t}" >&2; exit 1; }
done

# FUSE mounts by the desktop user (AppImages run as uid 1000): fusermount must be setuid,
# as on every distribution.
[[ -f "${ROOTFS_DIR}/usr/bin/fusermount3" ]] && chmod 4755 "${ROOTFS_DIR}/usr/bin/fusermount3"
# Firefox: the default browser, first in the dock (os-builder/fetch-firefox.sh).
FIREFOX_STAGE="${BUILD_DIR}/firefox/opt/firefox"
if [[ -f "${FIREFOX_STAGE}/firefox" ]]; then
    echo "  + Firefox $(cat "${BUILD_DIR}/firefox/VERSION" 2>/dev/null)"
    rm -rf "${ROOTFS_DIR}/opt/firefox"
    mkdir -p "${ROOTFS_DIR}/opt"
    cp -a "${FIREFOX_STAGE}" "${ROOTFS_DIR}/opt/firefox"
    cat > "${ROOTFS_DIR}/usr/bin/firefox" <<'SH'
#!/bin/sh
# Firefox on Wayland, its own title bar (tabs), the system file chooser.
export MOZ_ENABLE_WAYLAND=1 MOZ_DBUS_REMOTE=1 GTK_USE_PORTAL=1
exec /opt/firefox/firefox "$@"
SH
    chmod 0755 "${ROOTFS_DIR}/usr/bin/firefox"
    for sz in 16 32 48 64 128; do
        src="${FIREFOX_STAGE}/browser/chrome/icons/default/default${sz}.png"
        if [[ -f "${src}" ]]; then
            install -D -m 0644 "${src}" "${ROOTFS_DIR}/usr/share/icons/hicolor/${sz}x${sz}/apps/firefox.png"
        fi
    done
    install -D -m 0644 "${ROOT_DIR}/os-builder/config/firefox/firefox.desktop" "${ROOTFS_DIR}/usr/share/applications/firefox.desktop"
    # The system default browser (a person's own choice in ~/.config/mimeapps.list still wins).
    cat > "${ROOTFS_DIR}/usr/share/applications/mimeapps.list" <<'MIME'
[Default Applications]
x-scheme-handler/http=firefox.desktop
x-scheme-handler/https=firefox.desktop
text/html=firefox.desktop
application/xhtml+xml=firefox.desktop
application/pdf=favor-pdf.desktop
audio/mpeg=favor-media.desktop
audio/wav=favor-media.desktop
audio/x-wav=favor-media.desktop
audio/flac=favor-media.desktop
audio/ogg=favor-media.desktop
audio/x-vorbis+ogg=favor-media.desktop
audio/opus=favor-media.desktop
audio/mp4=favor-media.desktop
audio/aac=favor-media.desktop
audio/x-m4a=favor-media.desktop
video/mp4=favor-media.desktop
video/x-matroska=favor-media.desktop
video/webm=favor-media.desktop
video/quicktime=favor-media.desktop
video/x-msvideo=favor-media.desktop
video/mpeg=favor-media.desktop
video/ogg=favor-media.desktop
image/png=favor-viewer.desktop
image/jpeg=favor-viewer.desktop
image/gif=favor-viewer.desktop
image/webp=favor-viewer.desktop
image/bmp=favor-viewer.desktop
image/svg+xml=favor-viewer.desktop
image/avif=favor-viewer.desktop
text/plain=favor-text.desktop
MIME
    mkdir -p "${ROOTFS_DIR}/etc/xdg"
    cp "${ROOTFS_DIR}/usr/share/applications/mimeapps.list" "${ROOTFS_DIR}/etc/xdg/mimeapps.list"
fi

# Components the system cannot work without: a build tree missing one of them (e.g. a new build
# machine without build/win32-runtime) must fail here, not ship an image without them.
missing_parts=()
for need in \
    "opt/wine-stable/bin/wine:Wine (os-builder/fetch-win32-runtime.sh)" \
    "usr/lib/7zip/7z:7-Zip (os-builder/fetch-extras.sh)" \
    "usr/lib/x86_64-linux-gnu/gstreamer-1.0:GStreamer (os-builder/fetch-extras.sh)" \
    "opt/firefox/firefox:Firefox (os-builder/fetch-firefox.sh)"; do
    [[ -e "${ROOTFS_DIR}/${need%%:*}" ]] || missing_parts+=("${need#*:}")
done
if (( ${#missing_parts[@]} )); then
    echo "ERROR: the image would lack: ${missing_parts[*]}" >&2
    exit 1
fi
# The kernel and initramfs travel inside the image: an update (network or installer) brings them,
# and favor-init copies them onto the EFI partition (and restarts once) when they changed.
[[ -f "${BUILD_DIR}/vmlinuz-favoros" ]] || { echo "ERROR: ${BUILD_DIR}/vmlinuz-favoros is missing (build the kernel first)" >&2; exit 1; }
mkdir -p "${ROOTFS_DIR}/usr/share/favoros/boot"
cp "${BUILD_DIR}/vmlinuz-favoros" "${INITRAMFS_IMG}" "${ROOTFS_DIR}/usr/share/favoros/boot/"
# xz with the x86 filter: much smaller than zstd, so the image and the ISO stay under GitHub's
# 2 GiB limit per release file. 256 KiB blocks, not 1 MiB: every cold read of a program or library
# page decompresses a whole block, and 1 MiB blocks made apps start seconds late.
mksquashfs "${ROOTFS_DIR}" "${ROOTFS_SQSH}" -comp xz -Xbcj x86 -b 256K -noappend -quiet -all-root
SQSH_BYTES=$(stat -c %s "${ROOTFS_SQSH}")
if (( SQSH_BYTES >= 2040109465 )); then  # 1.9 GiB: room for the ISO around it
    echo "ERROR: ${ROOTFS_SQSH} is $((SQSH_BYTES / 1048576)) MiB; release files must stay under 2 GiB (OTA and ISO)." >&2
    exit 1
fi

echo "[5/5] Creating clean casefold-enabled 4G sparse ext4 Drive C:\\ image (${DRIVE_C_IMG})..."
rm -f "${DRIVE_C_IMG}"
truncate -s 4G "${DRIVE_C_IMG}"
mkfs.ext4 -q -F -L "FavorOS_C" -O casefold "${DRIVE_C_IMG}"

echo
echo "=== FavorOS v0.5 Standalone OS Build Complete ==="
ls -lh "${INITRAMFS_IMG}" "${ROOTFS_SQSH}" "${DRIVE_C_IMG}"
echo "Boot with: ./os-builder/run-qemu.sh"
