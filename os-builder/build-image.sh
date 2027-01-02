#!/usr/bin/env bash
set -euo pipefail

# Builds complete standalone FavorOS images (version: release.env):
#   1. build/favor-initramfs.cpio.gz  — Tiny Stage-1 boot initramfs (switch_root -> SquashFS+OverlayFS)
#   2. build/favor-rootfs.sqsh        — Complete immutable OS userspace (favor-init, favoros, favor-comp,
#                                       FavorOS apps, favor_nt.ko, binfmt_pe.ko, Wine 10.0, DXVK 2.6,
#                                       VKD3D, Vulkan ICDs, fonts, bash + GNU command line, dhcpcd)
#   3. build/drive_c.img              — Persistent 512M ext4 Drive C:\ with kernel casefold

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# `ARCH=arm64` on the x86_64 PC: this same script, run inside an arm64 root by arm64/build.sh.
if [[ "${ARCH:-}" =~ ^(arm64|aarch64)$ && "$(uname -m)" == x86_64 ]]; then
    exec "${ROOT_DIR}/os-builder/arm64/build.sh" "$@"
fi
BUILD_DIR="${ROOT_DIR}/build"
INITRAMFS_DIR="${BUILD_DIR}/initramfs-root"
ROOTFS_DIR="${BUILD_DIR}/rootfs-staging"
WIN32_STAGE="${BUILD_DIR}/win32-runtime"
EXTRA_DRIVERS="${BUILD_DIR}/extra-drivers"
INITRAMFS_IMG="${BUILD_DIR}/favor-initramfs.cpio.gz"
ROOTFS_SQSH="${BUILD_DIR}/favor-rootfs.sqsh"
DRIVE_C_IMG="${BUILD_DIR}/drive_c.img"
. "${ROOT_DIR}/os-builder/lib.sh"
# Where the parts were unpacked: a folder that mixes up x and X has already lost files.
require_case "${EXTRA_DRIVERS}" "${BUILD_DIR}/ubuntu-desktop-base" "${WIN32_STAGE}" "${BUILD_DIR}/kernel-modules" "${BUILD_DIR}/devices"

export PATH="${HOME}/.cargo/bin:${PATH}"

# The image is built for the architecture of the system this script runs in: programs and
# libraries are taken from it. That system is a root made from packages.txt (make-root.sh), for the
# PC and arm64 alike; started on the build machine itself, the script goes on in that root below.
ARCH="$(uname -m)"
TRIPLET="${ARCH}-linux-gnu"
WINE_UNIX="${ARCH}-unix"
case "${ARCH}" in
    x86_64)  SQUASHFS_BCJ=x86 ;;
    aarch64) SQUASHFS_BCJ=arm64 ;;
    *) echo "ERROR: unsupported architecture ${ARCH}" >&2; exit 1 ;;
esac

copy_deps() {
    local dest_root="$1" lib
    shift
    # Scripts (CUPS filters, …) are not ELF: ldd fails on them, which must not stop the build.
    for lib in "$@"; do if [[ -f "$lib" ]]; then printf '%s\0' "$lib"; fi; done \
        | { xargs -0 -r -n 8 -P "$(nproc)" ldd 2>/dev/null || true; } \
        | awk '{ for (i=1; i<=NF; i++) if ($i ~ /^\// && $i !~ /:$/) print $i }' | sort -u \
        | while read -r lib; do
            [[ -f "$lib" && ! -f "${dest_root}${lib}" ]] || continue
            mkdir -p "${dest_root}${lib%/*}"
            cp -L "$lib" "${dest_root}${lib}"
        done
}

# Programs: built here, or taken ready from FAVOR_PREBUILT (cross-compiled, os-builder/arm64/).
RELEASE_DIR="${FAVOR_PREBUILT:-${ROOT_DIR}/target/release}"
cargo() { [[ -n "${FAVOR_PREBUILT:-}" ]] && { echo "  = programs from ${FAVOR_PREBUILT}"; return 0; }; command cargo "$@"; }
# OpenH264 (Game Bar replay, screen recording) uses its x86 SIMD code only when nasm is found;
# without it the encoder needs about twice the CPU. A copy unpacked without root works too:
#   apt-get download nasm && dpkg -x nasm_*.deb ~/.local/opt/nasm/root
if ! command -v nasm >/dev/null && [ -x "${HOME}/.local/opt/nasm/root/usr/bin/nasm" ]; then
    export PATH="${HOME}/.local/opt/nasm/root/usr/bin:${PATH}"
fi
if [[ "${ARCH}" == x86_64 && -z "${FAVOR_PREBUILT:-}" ]] && ! command -v nasm >/dev/null; then
    echo "ERROR: nasm missing (apt install nasm): the H.264 encoder would be built without SIMD" >&2; exit 1
fi

echo "[1/5] Building FavorOS Rust binaries (release)..."
cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" \
    -p favor-exec -p favor-init -p favor-fwcore -p favor-comp
# New FavorOS apps (Slint): Settings, Firewall, App Store, installer.
FAVOR_APPS=(favor-svc favor-device favor-rescue favor-sensors favor-modem favor-cell favor-nfcore favor-phone favor-nfc favor-fingerprint favor-box favor-droid favor-pkg favor-tray favor-splash favor-settings favor-osk favor-clip favor-media favor-pdf favor-print favor-monitor favor-firewall favor-store favor-files favor-viewer favor-camera favor-face favor-text favor-calc favor-help favor-portal favor-notifyd favor-install favor-terminal favor-remote favor-gamesync favor-place favor-gamebar favor-sound favor-dsp favor-denoise favor-spotlight favor-capture favor-profiles favor-privacy favor-vault favor-power favor-fans favor-hotspot favor-captions favor-migrate favor-notes favor-calendar favor-widgets favor-shelf favor-gamehub favor-timecapsule favor-oobe)
cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" $(printf -- '-p %s ' "${FAVOR_APPS[@]}") \
    || { echo "ERROR: some FavorOS apps did not build" >&2; exit 1; }
# "Run as administrator" and "not responding" windows: programs of the shell crate.
cargo build --release --manifest-path "${ROOT_DIR}/Cargo.toml" -p favor-shell --bin favor-admin --bin favor-notresponding \
    || { echo "ERROR: favor-admin/favor-notresponding did not build" >&2; exit 1; }
if [[ ! -f /.favor-root ]]; then
    [[ "${ARCH}" == x86_64 ]] || { echo "ERROR: images are built on an x86_64 PC" >&2; exit 1; }
    # Parts made with the PC's own compilers, then the rest of this script in the root.
    export BUILD_DIR
    [[ -f "${BUILD_DIR}/windows-drivers/usbaudio.sys" ]] || "${ROOT_DIR}/os-builder/build-std-drivers.sh" >/dev/null
    [[ -f "${BUILD_DIR}/kmdf/wdf01000.sys" && -f "${BUILD_DIR}/kmdf/wpdmtp.sys" && -f "${BUILD_DIR}/kmdf/bthusb.sys" ]] \
        || "${ROOT_DIR}/os-builder/build-kmdf.sh" >/dev/null
    CC=x86_64-w64-mingw32-gcc "${ROOT_DIR}/os-builder/build-win-bridges.sh"
    "${ROOT_DIR}/os-builder/build-win-tools.sh"
    "${ROOT_DIR}/os-builder/make-root.sh" amd64
    FAVOR_PREBUILT="$(readlink -f "${RELEASE_DIR}")" exec "${ROOT_DIR}/os-builder/enter-root.sh" amd64 os-builder/build-image.sh
fi
COMP_BIN="${RELEASE_DIR}/favor-comp"
FAVOR_APP_BINS=()
for app in "${FAVOR_APPS[@]}" favor-soundd favor-picker favor-ask favor-shortcuts favor-share-pick favor-eyedropper favor-filetransfer favor-remoted favor-ps favor-admin favor-notresponding favor-celld favor-nfcd; do
    case "${app}" in favor-remote | favor-sound | favor-dsp | favor-denoise | favor-cell | favor-nfcore) continue ;; esac  # their programs have other names
    if [[ -f "${RELEASE_DIR}/${app}" ]]; then
        FAVOR_APP_BINS+=("${RELEASE_DIR}/${app}")
    elif [[ -n "${FAVOR_ALLOW_MISSING:-}" ]]; then
        echo "  ! ${app} is missing" >&2
    else
        echo "ERROR: ${RELEASE_DIR}/${app} is not built (FAVOR_ALLOW_MISSING=1 leaves it out)" >&2
        exit 1
    fi
done
SEATD_BIN="$(which seatd 2>/dev/null || true)"

FAVOR_BIN="${RELEASE_DIR}/favor-win"
INIT_BIN="${RELEASE_DIR}/favor-init"
FIREWALL_BIN="${RELEASE_DIR}/favor-fwcore"
BUSYBOX_BIN="$(which busybox)"
MDADM_BIN="$(which mdadm)"
SFDISK_BIN="$(which sfdisk)"
MKFS_VFAT_BIN="$(which mkfs.vfat)"
MKFS_EXT4_BIN="$(which mkfs.ext4)"
BLKID_BIN="$(which blkid)"
EFIBOOTMGR_BIN="$(which efibootmgr 2>/dev/null || true)"

echo "[2/5] Assembling Stage-1 early-boot initramfs (with mdadm RAID auto-assembly + Live USB/ISO)..."
empty_case_dir "${INITRAMFS_DIR}"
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
# The system partition is checked before it is mounted when it is marked with errors.
E2FSCK_BIN="$(command -v e2fsck || true)"
if [[ -n "${E2FSCK_BIN}" ]]; then
    cp -L "${E2FSCK_BIN}" "${INITRAMFS_DIR}/sbin/e2fsck"
    chmod 0755 "${INITRAMFS_DIR}/sbin/e2fsck"
fi
copy_deps "${INITRAMFS_DIR}" "${INIT_BIN}" "${BUSYBOX_BIN}" "${MDADM_BIN}" ${E2FSCK_BIN:+"${E2FSCK_BIN}"}

# Boards with a built-in display driver may ask for the GPU firmware before the root is mounted.
if [[ "${ARCH}" != x86_64 ]]; then
    for d in "${BUILD_DIR}"/devices/*/; do
        (cd "$d" && [[ ! -d lib/firmware ]] || find lib/firmware \( -name 'gen[0-9]*' -o -name 'a[67][0-9][0-9]_*' -o -name 'gmu_gen*' \) -exec cp --parents -t "${INITRAMFS_DIR}" {} +)
    done
fi

(
    cd "${INITRAMFS_DIR}"
    find . -print0 | cpio --null -ov --format=newc 2>/dev/null | gzip -9 > "${INITRAMFS_IMG}"
)

echo "[3/5] Assembling Stage-2 standalone FavorOS RootFS..."
empty_case_dir "${ROOTFS_DIR}"
mkdir -p "${ROOTFS_DIR}"/{bin,sbin,root,boot/live,usr/bin,usr/sbin,usr/lib/${TRIPLET},usr/share/favoros/demos,usr/share/fonts/truetype/dejavu,usr/share/vulkan/icd.d,usr/share/vulkan/implicit_layer.d,usr/share/glvnd/egl_vendor.d,usr/share/egl/egl_external_platform.d,usr/share/dbus-1/system.d,usr/share/misc,etc/fonts/conf.d,etc/dbus-1/system.d,etc/modprobe.d,proc,sys,dev/pts,dev/shm,run,tmp,var/lib/favoros,var/lib/dbus,var/lib/bluetooth,lib,lib64,lib/modules/favoros,opt/favoros/runtime}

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
HOME_URL="https://favoros.pp.ua"
UPDATE_REPO="vitalo233-eng/FavorOS"
UPDATE_SERVER="${FAVOR_UPDATE_SERVER:-https://favoros.pp.ua}"
EOF
cp "${ROOTFS_DIR}/etc/favor-release" "${ROOTFS_DIR}/etc/os-release"
# Tools that still read /etc/mtab (mkfs.nilfs2, older fsck) find the live mount table there.
ln -sfn /proc/self/mounts "${ROOTFS_DIR}/etc/mtab"

cat > "${ROOTFS_DIR}/etc/passwd" <<'EOF'
root:x:0:0:FavorOS Administrator:/root:/usr/bin/bash
messagebus:x:100:100:D-Bus System Bus:/nonexistent:/bin/false
polkitd:x:101:101:PolicyKit Daemon:/nonexistent:/bin/false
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
kvm:x:990:
video:x:44:
audio:x:29:
messagebus:x:100:
polkitd:x:101:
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
hosts: files mdns4_minimal [NOTFOUND=return] dns
EOF
# Names of network services and protocols (netbase). Without them getaddrinfo(host, "https") fails
# for every program, Wine's included: gRPC, for one, asks for the port by name.
for f in services protocols; do
    [[ -s "/etc/$f" ]] || { echo "ERROR: no /etc/$f on the build machine (package netbase)" >&2; exit 1; }
    install -m 0644 "/etc/$f" "${ROOTFS_DIR}/etc/$f"
done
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
    install -m 0755 "${RELEASE_DIR}/favor-ctl" "${ROOTFS_DIR}/usr/bin/favor-ctl"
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
        copy_some -L "/usr/share/X11/locale/$f" "${ROOTFS_DIR}/usr/share/X11/locale/"
    done
    for l in en_US.UTF-8 ru_RU.UTF-8; do
        [[ -d "/usr/share/X11/locale/$l" ]] && cp -rL "/usr/share/X11/locale/$l" "${ROOTFS_DIR}/usr/share/X11/locale/"
    done
fi
# Static wallpapers (Settings → Appearance → Pictures).
mkdir -p "${ROOTFS_DIR}/usr/share/favor/wallpapers"
copy_some "${ROOT_DIR}"/crates/favor-wallpaper/images/*.jpg "${ROOTFS_DIR}/usr/share/favor/wallpapers/"

# Standard Windows drivers for USB devices in Windows mode (task 58.5 + KMDF).
if [[ -f "${BUILD_DIR}/windows-drivers/winusb.sys" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/favor/windows-drivers"
    cp "${BUILD_DIR}"/windows-drivers/*.{sys,inf} "${ROOTFS_DIR}/usr/share/favor/windows-drivers/"
    copy_some "${ROOT_DIR}"/os-builder/windows-drivers/*.inf "${ROOTFS_DIR}/usr/share/favor/windows-drivers/"
    copy_some "${BUILD_DIR}"/kmdf/*.sys "${ROOTFS_DIR}/usr/share/favor/windows-drivers/"
else
    echo "  ! standard Windows drivers not built (gcc-mingw-w64 missing)"
fi
# COM ports of Windows drivers as Linux terminals (favor-win serial-bridge, task 58.6).
if [[ -d "${BUILD_DIR}/win-bridges" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/favoros"
    cp "${BUILD_DIR}"/win-bridges/*.exe "${ROOTFS_DIR}/usr/lib/favoros/"
fi
# Linux programs print through Windows printer drivers (CUPS backend, task 58.6).
if [[ -d "${ROOTFS_DIR}/usr/lib/cups/backend" ]]; then
    install -m 0700 "${ROOT_DIR}/os-builder/cups/favor-windows" "${ROOTFS_DIR}/usr/lib/cups/backend/favor-windows"
fi
# What the camera recognises people with (portrait mode).
BUILD_DIR="${BUILD_DIR}" "${ROOT_DIR}/os-builder/fetch-camera-models.sh" || true
if [[ -f "${BUILD_DIR}/camera-models/modnet.onnx" ]]; then
    install -D -m 0644 "${BUILD_DIR}/camera-models/modnet.onnx" "${ROOTFS_DIR}/usr/share/favoros/camera/modnet.onnx"
    install -D -m 0644 "${BUILD_DIR}/camera-models/LICENSE" "${ROOTFS_DIR}/usr/share/licenses/modnet/LICENSE"
fi
if [[ -f "${BUILD_DIR}/camera-models/things.onnx" ]]; then
    install -D -m 0644 "${BUILD_DIR}/camera-models/things.onnx" "${ROOTFS_DIR}/usr/share/favoros/camera/things.onnx"
    install -D -m 0644 "${BUILD_DIR}/camera-models/LICENSE-nanodet" "${ROOTFS_DIR}/usr/share/licenses/nanodet/LICENSE"
fi
# curl.exe and tar.exe of Windows 10 and later, for the shared C: (os-builder/config/wine/wine).
"${ROOT_DIR}/os-builder/build-win-tools.sh" || true
if [[ -f "${BUILD_DIR}/win-tools/x64/tar.exe" ]]; then
    mkdir -p "${ROOTFS_DIR}/opt/favoros/runtime/win-tools"
    cp -r "${BUILD_DIR}"/win-tools/x64 "${BUILD_DIR}"/win-tools/x32 "${ROOTFS_DIR}/opt/favoros/runtime/win-tools/"
    for lic in curl libarchive zlib; do
        install -D -m 0644 "${BUILD_DIR}/win-tools/LICENSE.${lic}" "${ROOTFS_DIR}/usr/share/licenses/win-tools/LICENSE.${lic}"
    done
fi
# PowerShell, run by Wine: for Windows programs and on the input line of the Terminal.
if [[ "${ARCH}" == x86_64 ]]; then
    BUILD_DIR="${BUILD_DIR}" "${ROOT_DIR}/os-builder/fetch-powershell.sh" || true
    if [[ -f "${BUILD_DIR}/powershell/pwsh.exe" ]]; then
        mkdir -p "${ROOTFS_DIR}/opt/favoros"
        rm -rf "${ROOTFS_DIR}/opt/favoros/powershell"
        cp -r "${BUILD_DIR}/powershell" "${ROOTFS_DIR}/opt/favoros/powershell"
        rm -f "${ROOTFS_DIR}/opt/favoros/powershell/.version"
        install -D -m 0644 -t "${ROOTFS_DIR}/usr/share/licenses/powershell" "${BUILD_DIR}"/powershell/{LICENSE,ThirdPartyNotices}.txt
        install -D -m 0644 "${ROOT_DIR}/os-builder/powershell/favor-host.ps1" "${ROOTFS_DIR}/usr/share/favoros/powershell/favor-host.ps1"
    fi
fi
install -D -m 0644 "${ROOT_DIR}/crates/favor-camera/models/yunet-LICENSE" "${ROOTFS_DIR}/usr/share/licenses/yunet/LICENSE"
# Desktop entries + app icons (from the FavorOS icon set) for the dock, overview and search.
mkdir -p "${ROOTFS_DIR}/usr/share/applications" "${ROOTFS_DIR}/usr/share/icons/hicolor/scalable/apps"
cp "${ROOT_DIR}"/config/applications/*.desktop "${ROOTFS_DIR}/usr/share/applications/"
for pair in files:favor-files settings:favor-settings store:favor-store monitor:favor-monitor \
            firewall:favor-firewall installer:favor-installer terminal:favor-terminal \
            image-viewer:favor-viewer camera:favor-camera media-player:favor-media pdf-viewer:favor-pdf text-editor:favor-text calculator:favor-calc help:favor-help \
            search:favor-spotlight capture:favor-capture \
            sync:favor-sync vault:favor-vault \
            migrate:favor-migrate notes:favor-notes calendar:favor-calendar \
            shelf:favor-shelf games:favor-gamehub time-capsule:favor-timecapsule welcome:favor-oobe \
            phone:favor-phone messages:favor-messages nfc:favor-nfc; do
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
    copy_some -a "${ROOT_DIR}"/os-builder/config/udev/*.rules "${ROOTFS_DIR}/etc/udev/rules.d/"
    # fido_id: security keys; v4l_id: names of cameras; the rest is named by rules as well.
    for helper in ata_id cdrom_id scsi_id mtd_probe mtp-probe fido_id v4l_id hid2hci dmi_memory_id \
                  libinput-device-group libinput-fuzz-extract libinput-fuzz-to-zero; do
        [[ -e /usr/lib/udev/$helper ]] && cp -a /usr/lib/udev/$helper "${ROOTFS_DIR}/usr/lib/udev/"
    done
    UDEV_BIN=/usr/bin/udevadm
fi
# Mesa GBM backend: without it GBM (and the GPU renderer of favor-comp) cannot initialise.
if [[ -d /usr/lib/${TRIPLET}/gbm ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gbm"
    # Only Mesa's backend: a build host with the proprietary NVIDIA driver also has
    # nvidia-drm_gbm.so of *its* driver version, which must not leak into the image.
    cp -L /usr/lib/${TRIPLET}/gbm/dri_gbm.so "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gbm/"
    GBM_LIB=/usr/lib/${TRIPLET}/gbm/dri_gbm.so
fi
# Audio: PipeWire + WirePlumber + pipewire-pulse (volume in Settings/panel, sound for apps
# and Flatpaks via the Pulse socket, Bluetooth audio), with ALSA card profiles.
AUDIO_LIBS=()
# pw-metadata (output device of a program) and pw-loopback (hear the microphone) serve
# Settings → Sound; FAVOR_PW_TOOLS may name a folder with them (from pipewire-bin).
for b in pipewire wireplumber pipewire-pulse wpctl pw-cli pw-dump pw-cat pw-play pw-metadata pw-loopback; do
    for src in "/usr/bin/$b" "${FAVOR_PW_TOOLS:-/nonexistent}/$b"; do
        if [[ -x "$src" ]]; then
            cp -L "$src" "${ROOTFS_DIR}/usr/bin/$b"
            AUDIO_LIBS+=("$src")
            break
        fi
    done
done
# Sound effects of Settings → Sound (equalizer, effects, microphone): FavorOS's LADSPA plugin,
# run by favor-soundd in PipeWire filter chains.
if [[ -f "${RELEASE_DIR}/libfavor_dsp.so" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/ladspa"
    install -m 0644 "${RELEASE_DIR}/libfavor_dsp.so" "${ROOTFS_DIR}/usr/lib/ladspa/favor-dsp.so"
fi
# The strongest noise suppression of the microphone and its model; Settings offers it when both
# are there.
DENOISE_MODEL="${BUILD_DIR}/denoise-model/DeepFilterNet3_onnx.tar.gz"
if [[ -f "${RELEASE_DIR}/libfavor_denoise.so" && -f "${DENOISE_MODEL}" ]]; then
    install -D -m 0644 "${RELEASE_DIR}/libfavor_denoise.so" "${ROOTFS_DIR}/usr/lib/ladspa/favor-denoise.so"
    install -D -m 0644 "${DENOISE_MODEL}" "${ROOTFS_DIR}/usr/share/favoros/denoise/DeepFilterNet3_onnx.tar.gz"
fi
for d in pipewire-0.3 spa-0.2 wireplumber-0.5 alsa-lib; do
    if [[ -d "/usr/lib/${TRIPLET}/$d" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/$d"
        cp -aL "/usr/lib/${TRIPLET}/$d/." "${ROOTFS_DIR}/usr/lib/${TRIPLET}/$d/"
        while IFS= read -r so; do AUDIO_LIBS+=("$so"); done < <(find "/usr/lib/${TRIPLET}/$d" -name '*.so' -type f)
    fi
done
for d in pipewire wireplumber alsa alsa-card-profile spa-0.2; do
    [[ -d "/usr/share/$d" ]] && mkdir -p "${ROOTFS_DIR}/usr/share/$d" && cp -aL "/usr/share/$d/." "${ROOTFS_DIR}/usr/share/$d/"
done
# FavorOS's WirePlumber rules (microphones are not suspended between uses).
mkdir -p "${ROOTFS_DIR}/etc/wireplumber/wireplumber.conf.d"
cp "${ROOT_DIR}/os-builder/config/wireplumber/"*.conf "${ROOTFS_DIR}/etc/wireplumber/wireplumber.conf.d/"
# Route ALSA "default" PCM/ctl to PipeWire so Linux games, SDL/Java apps, and AppImages have audio.
# Programs that name the sound server ("pipewire", "pulse") find it too: ALSA reads only /etc.
mkdir -p "${ROOTFS_DIR}/etc/alsa/conf.d"
for f in 50-pipewire.conf 50-pulseaudio.conf; do
    [[ -f "${ROOTFS_DIR}/usr/share/alsa/alsa.conf.d/$f" ]] && ln -sf "/usr/share/alsa/alsa.conf.d/$f" "${ROOTFS_DIR}/etc/alsa/conf.d/$f"
done
cat > "${ROOTFS_DIR}/etc/asound.conf" <<'EOF'
pcm.!default {
    type pipewire
}
ctl.!default {
    type pipewire
}
EOF
copy_deps "${ROOTFS_DIR}" ${AUDIO_LIBS[@]+"${AUDIO_LIBS[@]}"}
echo "  + Audio: PipeWire/WirePlumber (${#AUDIO_LIBS[@]} binaries and plugins)"
# FavorOS GTK theme helper (GTK/Flatpak apps) — generated from favor.toml at app start.
mkdir -p "${ROOTFS_DIR}/usr/lib/favor"
install -m 0644 "${ROOT_DIR}/config/gtk/favor-gtk-theme.sh" "${ROOTFS_DIR}/usr/lib/favor/gtk-theme.sh"
# Character sets of glibc: without them iconv() of Linux programs knows Unicode and ASCII only, not
# CP1251, CP1252 or even UTF-16.
merge_new "/usr/lib/${TRIPLET}/gconv" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gconv"
# Locales + GTK/GNOME translations for every interface language (i18n/languages.tsv), and the
# FavorOS catalogues for messages built in Rust (/usr/share/favoros/i18n).
mkdir -p "${ROOTFS_DIR}/usr/lib/locale" "${ROOTFS_DIR}/usr/share/favoros/i18n/cldr"
cp "${ROOT_DIR}"/i18n/*.tsv "${ROOTFS_DIR}/usr/share/favoros/i18n/"
# Word lists of the on-screen keyboard.
install -D -m 0644 -t "${ROOTFS_DIR}/usr/share/favoros/words" "${ROOT_DIR}"/crates/favor-osk/words/*.gz
install -D -m 0644 "${ROOT_DIR}/crates/favor-osk/words/LICENSE" "${ROOTFS_DIR}/usr/share/licenses/keyboard-words/LICENSE"
cp "${ROOT_DIR}"/i18n/cldr/*.tsv "${ROOTFS_DIR}/usr/share/favoros/i18n/cldr/"
while IFS=$'\t' read -r code loc _rest; do
    [[ -z "$code" || "$code" == \#* ]] && continue
    localedef -i "$loc" -f UTF-8 --no-archive "${ROOTFS_DIR}/usr/lib/locale/${loc}.UTF-8" 2>/dev/null \
        || echo "  ! locale ${loc} not generated"
    [[ "$code" == "en" ]] && continue
    for lang in "$code" "${code%%_*}"; do
        for dom in gtk30 gtk40 libadwaita glib20; do
            for base in "${EXTRA_DRIVERS}/usr/share/locale-langpack" /usr/share/locale; do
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
if [[ -d /usr/share/icons/Adwaita ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/icons/Adwaita"
    for sub in cursors symbolic scalable 16x16 index.theme cursor.theme icon-theme.cache; do
        [[ -e "/usr/share/icons/Adwaita/${sub}" ]] && cp -a "/usr/share/icons/Adwaita/${sub}" "${ROOTFS_DIR}/usr/share/icons/Adwaita/"
    done
    mkdir -p "${ROOTFS_DIR}/usr/share/icons/default"
    printf '[Icon Theme]\nInherits=Adwaita\n' > "${ROOTFS_DIR}/usr/share/icons/default/index.theme"
fi
if [[ -f /usr/share/icons/hicolor/index.theme ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/icons/hicolor"
    cp -a /usr/share/icons/hicolor/index.theme "${ROOTFS_DIR}/usr/share/icons/hicolor/"
fi
# Default GTK3/GTK4 icon and cursor themes so Linux apps never show missing-icon placeholders.
for v in gtk-3.0 gtk-4.0; do
    mkdir -p "${ROOTFS_DIR}/etc/${v}"
    cat > "${ROOTFS_DIR}/etc/${v}/settings.ini" <<'EOF'
[Settings]
gtk-icon-theme-name=Adwaita
gtk-fallback-icon-theme=hicolor
gtk-cursor-theme-name=Adwaita
gtk-font-name=Inter 10
gtk-xft-antialias=1
gtk-xft-hinting=1
gtk-xft-hintstyle=hintslight
gtk-xft-rgba=none
EOF
done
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
    mount umount losetup lsblk blkid findmnt mountpoint dmesg agetty setsid flock logger su more rev unshare nsenter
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
# update-desktop-database (desktop-file-utils): Flatpak's install trigger and favor-exec run it to
# index the links and file types apps open (mimeinfo.cache); without it browsers know no
# handler for `magnet:` and the like.
if [[ -x "${EXTRA_DRIVERS}/usr/bin/update-desktop-database" ]]; then
    install -m 0755 "${EXTRA_DRIVERS}/usr/bin/update-desktop-database" "${ROOTFS_DIR}/usr/bin/update-desktop-database"
    GNU_ELF+=("${EXTRA_DRIVERS}/usr/bin/update-desktop-database")
else
    echo "WARNING: update-desktop-database missing (run os-builder/fetch-extras.sh): apps' URI handlers stay unknown" >&2
fi
# Settings → Disks: partition, format, resize and label every common file system, read
# S.M.A.R.T. Taken from the build host, else from build/extra-drivers (fetch-extras.sh).
DISK_TOOLS=(
    wipefs partx blockdev sfdisk
    e2fsck resize2fs e2label tune2fs mkfs.ext2 mkfs.ext3
    fatlabel fsck.vfat mkfs.fat
    mkfs.ntfs ntfsresize ntfslabel ntfsfix
    mkfs.exfat exfatlabel fsck.exfat
    mkfs.btrfs btrfs
    mkfs.xfs xfs_growfs xfs_admin xfs_db xfs_io xfs_repair
    mkfs.f2fs fsck.f2fs f2fslabel resize.f2fs
    mkfs.jfs fsck.jfs jfs_tune
    mkfs.nilfs2 nilfs-tune nilfs-resize mount.nilfs2 umount.nilfs2 nilfs_cleanerd
    mkudffs udflabel
    mkfs.hfsplus fsck.hfsplus fsck.hfs
    smartctl
)
for t in "${DISK_TOOLS[@]}"; do
    p=""
    for d in /usr/sbin /usr/bin /sbin /bin "${EXTRA_DRIVERS}/usr/sbin" "${EXTRA_DRIVERS}/usr/bin" "${EXTRA_DRIVERS}/sbin" "${EXTRA_DRIVERS}/bin"; do
        [[ -x "$d/$t" ]] && { p="$d/$t"; break; }
    done
    [[ -n "$p" ]] || { echo "    ! disk tool $t not found (run os-builder/fetch-extras.sh)" >&2; continue; }
    real=$(readlink -f "$p")
    install -m 0755 "$real" "${ROOTFS_DIR}/usr/sbin/$t"
    [[ -e "${ROOTFS_DIR}/sbin/$t" ]] || ln -sf "/usr/sbin/$t" "${ROOTFS_DIR}/sbin/$t"
    GNU_ELF+=("$real")
    # Libraries the build host lacks (liburcu for xfsprogs, …) come from the extracted packages.
    { LD_LIBRARY_PATH="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}" ldd "$real" 2>/dev/null || true; } \
        | awk '/=> \// {print $3}' | while read -r lib; do
            if [[ "$lib" == "${EXTRA_DRIVERS}"/* && ! -e "${ROOTFS_DIR}/usr/lib/${TRIPLET}/$(basename "$lib")" ]]; then
                cp -L "$lib" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/"
            fi
        done
done
# What the numbers of each disk model mean (smartctl).
[[ -f "${EXTRA_DRIVERS}/usr/share/smartmontools/drivedb.h" ]] \
    || { echo "ERROR: smartmontools/drivedb.h is missing (run os-builder/fetch-extras.sh)" >&2; exit 1; }
install -D -m 0644 "${EXTRA_DRIVERS}/usr/share/smartmontools/drivedb.h" "${ROOTFS_DIR}/usr/share/smartmontools/drivedb.h"
# openssl: each installation makes its own RDP certificate on first use (favor-init).
if [[ -x /usr/bin/openssl ]]; then
    install -m 0755 "$(readlink -f /usr/bin/openssl)" "${ROOTFS_DIR}/usr/bin/openssl"
    GNU_ELF+=("$(readlink -f /usr/bin/openssl)")
fi
copy_deps "${ROOTFS_DIR}" "${GNU_ELF[@]}"
# dhcpcd hooks, its privilege-separation user and state directory.
for d in /usr/lib/dhcpcd /usr/libexec/dhcpcd-run-hooks /usr/lib/dhcpcd/dhcpcd-run-hooks; do
    [[ -e "$d" ]] && { mkdir -p "${ROOTFS_DIR}$(dirname "$d")"; cp -a "$d" "${ROOTFS_DIR}${d}"; }
done
mkdir -p "${ROOTFS_DIR}/var/lib/dhcpcd"
# terminfo for less/nano/clear and whatever terminal somebody connects from.
for ti in /usr/share/terminfo /lib/terminfo; do
    merge_new "$ti" "${ROOTFS_DIR}$ti"
done

# Metric-compatible fonts for Windows programs (from build/extra-drivers, see fetch-extras.sh).
for d in liberation liberation2 crosextra; do
    src="${BUILD_DIR}/extra-drivers/usr/share/fonts/truetype/${d}"
    [[ -d "$src" ]] && mkdir -p "${ROOTFS_DIR}/usr/share/fonts/truetype/${d}" && cp -a "$src/." "${ROOTFS_DIR}/usr/share/fonts/truetype/${d}/"
done
[[ -d "${BUILD_DIR}/extra-drivers/usr/share/fonts/truetype/wine" ]] && mkdir -p "${ROOTFS_DIR}/usr/share/fonts/truetype/wine" \
    && cp -a "${BUILD_DIR}/extra-drivers/usr/share/fonts/truetype/wine/." "${ROOTFS_DIR}/usr/share/fonts/truetype/wine/"

# HEIC / AVIF pictures (Viewer, thumbnails): libheif reads them only through its decoder plugins.
HEIF_SRC="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}"
if [[ -d "${HEIF_SRC}/libheif/plugins" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/libheif/plugins"
    cp -a "${HEIF_SRC}/libheif/plugins/." "${ROOTFS_DIR}/usr/lib/${TRIPLET}/libheif/plugins/"
    cp -a "${HEIF_SRC}"/libde265.so.0* "${ROOTFS_DIR}/usr/lib/${TRIPLET}/"
fi

# Fonts, Fontconfig & XKB Compose locales (required by FavorOS apps & xkbcommon)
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
    mkdir -p "${ROOTFS_DIR}/usr/share/X11/locale/C"
    copy_some -f /usr/share/X11/locale/C/Compose "${ROOTFS_DIR}/usr/share/X11/locale/C/"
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
  <dir>/var/lib/favoros/drive_c/windows/Fonts</dir>
  <!-- Fonts a user installed for themselves (font files opened in Files, Linux apps). -->
  <dir prefix="xdg">fonts</dir>
  <!-- The shared cache is written at boot by root; the user's own cache keeps their programs
       from scanning every font again at each start ("No writable cache directories"). -->
  <cachedir>/tmp/fontconfig</cachedir>
  <cachedir prefix="xdg">fontconfig</cachedir>
  <!-- Metric-compatible Windows font substitutions (Liberation, Crosextra Carlito/Caladea,
       Wine Tahoma, Cascadia Code) so Windows apps & Office layouts never break. -->
  <alias><family>Arial</family><prefer><family>Liberation Sans</family><family>Noto Sans</family></prefer></alias>
  <alias><family>Helvetica</family><prefer><family>Liberation Sans</family><family>Noto Sans</family></prefer></alias>
  <alias><family>Times New Roman</family><prefer><family>Liberation Serif</family><family>Caladea</family></prefer></alias>
  <alias><family>Times</family><prefer><family>Liberation Serif</family></prefer></alias>
  <alias><family>Courier New</family><prefer><family>Liberation Mono</family><family>DejaVu Sans Mono</family></prefer></alias>
  <alias><family>Calibri</family><prefer><family>Carlito</family><family>Liberation Sans</family></prefer></alias>
  <alias><family>Cambria</family><prefer><family>Caladea</family><family>Liberation Serif</family></prefer></alias>
  <alias><family>Segoe UI</family><prefer><family>Inter</family><family>Liberation Sans</family><family>Noto Sans</family></prefer></alias>
  <alias><family>Microsoft Sans Serif</family><prefer><family>Liberation Sans</family><family>Inter</family></prefer></alias>
  <alias><family>MS Shell Dlg</family><prefer><family>Tahoma</family><family>Liberation Sans</family></prefer></alias>
  <alias><family>MS Shell Dlg 2</family><prefer><family>Tahoma</family><family>Liberation Sans</family></prefer></alias>
  <alias><family>Consolas</family><prefer><family>Cascadia Code</family><family>Liberation Mono</family><family>JetBrains Mono</family></prefer></alias>
  <alias><family>Lucida Console</family><prefer><family>Liberation Mono</family><family>DejaVu Sans Mono</family></prefer></alias>
  <alias><family>Verdana</family><prefer><family>DejaVu Sans</family><family>Liberation Sans</family></prefer></alias>
  <alias><family>Georgia</family><prefer><family>Caladea</family><family>Liberation Serif</family></prefer></alias>
  <alias><family>Trebuchet MS</family><prefer><family>Liberation Sans</family><family>Noto Sans</family></prefer></alias>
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
  <include ignore_missing="yes">/usr/share/fonts/favoros/render.conf</include>
</fontconfig>
EOF
# Font and text rendering shared with Linux containers (favor-box copies them into theirs) and
# Flatpak apps (they see /usr/share/fonts as /run/host/fonts).
mkdir -p "${ROOTFS_DIR}/usr/share/fonts/favoros"
install -m 0644 "${ROOT_DIR}"/config/fonts/{family,render,flatpak}.conf "${ROOTFS_DIR}/usr/share/fonts/favoros/"

# Pack staged Win32 Runtime (Wine — FavorOS build or WineHQ — + DXVK + VKD3D) if fetched
if [[ -d "${WIN32_STAGE}/opt/favoros/runtime" ]]; then
    echo "  + Packing bundled Win32 Runtime ($(cat "${WIN32_STAGE}/opt/wine-stable/FAVOROS-BUILD" 2>/dev/null || echo "WineHQ Wine") + DXVK + VKD3D)..."
    cp -a "${WIN32_STAGE}/opt/favoros/runtime/." "${ROOTFS_DIR}/opt/favoros/runtime/"
    # FavorOS's own patched DXVK (build-dxvk.sh: CoreWindow swapchain support for UWP/EAppx games).
    if [[ -f "${BUILD_DIR}/dxvk-favor/x64/dxgi.dll" && -f "${BUILD_DIR}/dxvk-favor/x32/dxgi.dll" ]]; then
        echo "  + DXVK: $(cat "${BUILD_DIR}/dxvk-favor/FAVOROS-BUILD" 2>/dev/null || echo "FavorOS DXVK") from ${BUILD_DIR}/dxvk-favor"
        cp -f "${BUILD_DIR}/dxvk-favor/x64"/*.dll "${ROOTFS_DIR}/opt/favoros/runtime/dxvk/x64/"
        cp -f "${BUILD_DIR}/dxvk-favor/x32"/*.dll "${ROOTFS_DIR}/opt/favoros/runtime/dxvk/x32/"
        cp -f "${BUILD_DIR}/dxvk-favor/FAVOROS-BUILD" "${ROOTFS_DIR}/opt/favoros/runtime/dxvk/"
    fi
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
    # arm64: Wine loads the x86 translator as xtajit64.dll (64-bit programs) and xtajit.dll
    # (32-bit); FEX (os-builder/arm64/build-fex.sh) takes the place of Wine's empty ones.
    if [[ "${ARCH}" == aarch64 && -f "${BUILD_DIR}/fex/libarm64ecfex.dll" ]]; then
        echo "  + x86 translator: $(cat "${BUILD_DIR}/fex/VERSION")"
        install -m 0644 "${BUILD_DIR}/fex/libarm64ecfex.dll" "${ROOTFS_DIR}/opt/wine-stable/lib/wine/aarch64-windows/xtajit64.dll"
        install -m 0644 "${BUILD_DIR}/fex/libwow64fex.dll" "${ROOTFS_DIR}/opt/wine-stable/lib/wine/aarch64-windows/xtajit.dll"
        install -D -m 0644 "${BUILD_DIR}/fex/LICENSE" "${ROOTFS_DIR}/usr/share/licenses/fex/LICENSE"
    fi
    if [[ -d "${WIN32_STAGE}/usr/lib" ]]; then
        cp -a "${WIN32_STAGE}/usr/lib/." "${ROOTFS_DIR}/usr/lib/"
    fi
    if [[ -d "${WIN32_STAGE}/usr/share/vulkan/implicit_layer.d" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/share/vulkan/implicit_layer.d"
        cp -a "${WIN32_STAGE}/usr/share/vulkan/implicit_layer.d/." "${ROOTFS_DIR}/usr/share/vulkan/implicit_layer.d/"
    fi
    if [[ -d "${BUILD_DIR}/wineasio/x64" || -d "${BUILD_DIR}/wineasio/x32" ]]; then
        echo "  + Packing WineASIO (low-latency ASIO -> PipeWire JACK bridge)"
        mkdir -p "${ROOTFS_DIR}/opt/favoros/runtime/wineasio"
        cp -a "${BUILD_DIR}/wineasio/." "${ROOTFS_DIR}/opt/favoros/runtime/wineasio/"
        if [[ -f "${BUILD_DIR}/wineasio/x64/wineasio64.dll" && -d "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-windows" ]]; then
            cp -a "${BUILD_DIR}/wineasio/x64/wineasio64.dll" "${ROOTFS_DIR}/opt/wine-stable/lib/wine/x86_64-windows/"
        fi
        if [[ -f "${BUILD_DIR}/wineasio/${WINE_UNIX}/wineasio64.dll.so" && -d "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}" ]]; then
            cp -a "${BUILD_DIR}/wineasio/${WINE_UNIX}/wineasio64.dll.so" "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/"
        fi
    fi
    if [[ -x "${BUILD_DIR}/xodus/xodus-service" && -x "${BUILD_DIR}/xodus/xodus-cli" ]]; then
        echo "  + Packing Xodus (Xbox / Game Pass daemon and CLI -> /usr/libexec/favoros/)"
        mkdir -p "${ROOTFS_DIR}/usr/libexec/favoros"
        install -m 0755 "${BUILD_DIR}/xodus/xodus-service" "${ROOTFS_DIR}/usr/libexec/favoros/xodus-service"
        install -m 0755 "${BUILD_DIR}/xodus/xodus-cli" "${ROOTFS_DIR}/usr/libexec/favoros/xodus-cli"
        NET_BT_BINS+=("${ROOTFS_DIR}/usr/libexec/favoros/xodus-service" "${ROOTFS_DIR}/usr/libexec/favoros/xodus-cli")
    fi
    # Built on the PC for the PC; an arm64 tablet has no NVIDIA card.
    if [[ "${ARCH}" != x86_64 ]]; then
        :
    elif [[ -x "${BUILD_DIR}/gpu-bridge/virgl_test_server" ]]; then
        echo "  + Packing the renderer for Android on NVIDIA cards (-> /usr/libexec/favoros/gpu-bridge/)"
        install -d "${ROOTFS_DIR}/usr/libexec/favoros/gpu-bridge"
        install -m 0755 "${BUILD_DIR}/gpu-bridge/virgl_test_server" "${BUILD_DIR}/gpu-bridge/virgl_render_server" "${BUILD_DIR}/gpu-bridge/libvirglrenderer.so.1" "${ROOTFS_DIR}/usr/libexec/favoros/gpu-bridge/"
        NET_BT_BINS+=("${ROOTFS_DIR}/usr/libexec/favoros/gpu-bridge/virgl_test_server")
    else
        echo "WARNING: gpu-bridge missing (run os-builder/build-gpu-bridge.sh): Android cannot use NVIDIA cards" >&2
    fi

    # Secret store (Secret Service) for every user session, see favor-init spawn_secret_store.
    if [[ -x "${BUILD_DIR}/oo7/oo7-daemon" ]]; then
        echo "  + Packing oo7-daemon (secret store -> /usr/libexec/favoros/)"
        mkdir -p "${ROOTFS_DIR}/usr/libexec/favoros"
        install -m 0755 "${BUILD_DIR}/oo7/oo7-daemon" "${ROOTFS_DIR}/usr/libexec/favoros/oo7-daemon"
    else
        echo "WARNING: oo7-daemon missing (run os-builder/build-oo7.sh): programs cannot keep logins" >&2
    fi
    if [[ -d "${WIN32_STAGE}/usr/share/wine" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/share/wine"
        cp -a "${WIN32_STAGE}/usr/share/wine/." "${ROOTFS_DIR}/usr/share/wine/"
    fi
    # .NET and HTML parts of another version, or without the library of this processor, are the same
    # as none: the programs that need them end at once.
    CPL="$(find "${ROOTFS_DIR}"/opt/wine-stable/lib/wine/*-windows -name appwiz.cpl 2>/dev/null | head -1 || true)"
    if [[ -n "${CPL}" ]]; then
        for p in $(tr -d '\0' < "${CPL}" | grep -aoE 'wine-(mono|gecko)-[0-9]+(\.[0-9]+)+' | sort -u); do
            d="${ROOTFS_DIR}/usr/share/wine/$(cut -d- -f2 <<< "$p")"
            case "${ARCH}:$p" in
                aarch64:wine-mono-*) want="$d/$p/bin/libmono-2.0-arm64.dll" ;;
                *:wine-mono-*)       want="$d/$p/bin/libmono-2.0-x86_64.dll" ;;
                *)                   want="$d/$p-x86_64" ;;
            esac
            [[ -e "${want}" ]] || { echo "ERROR: ${want#"${ROOTFS_DIR}"} is missing, Wine asks for $p (fetch-extras.sh; arm64: build-win32.sh mono)" >&2; exit 1; }
        done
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
    find "${ROOTFS_DIR}/usr/lib" "${ROOTFS_DIR}/opt/wine-stable" -type f -name '*.a' -delete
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
# Android asks for such an interface of its own; the PC needs none.
echo "options dummy numdummies=0" > "${ROOTFS_DIR}/etc/modprobe.d/favor-android.conf"
cat > "${ROOTFS_DIR}/etc/modprobe.d/favor-amdgpu.conf" <<'EOF'
options amdgpu dcdebugmask=0x10
EOF

# ThinkPads let their fan be steered only when asked for; favor-fans gives it back and sets the
# watchdog of the firmware.
echo "options thinkpad_acpi fan_control=1" > "${ROOTFS_DIR}/etc/modprobe.d/favor-fans.conf"

mkdir -p "${ROOTFS_DIR}/lib/firmware/intel" "${ROOTFS_DIR}/lib/firmware/nvidia"
echo "  + Packing comprehensive laptop/PC firmware (/lib/firmware: GPU, Wi-Fi, Bluetooth, Audio SOF, regulatory.db)..."
for fw_dir in i915 xe amdgpu radeon nvidia rtl_nic rtw88 rtw89 rtlwifi mediatek \
              ath9k_htc ath10k ath11k ath12k brcm cypress rtl_bt qca amdnpu; do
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
if [[ "${ARCH}" == x86_64 ]]; then
    # vpu: the neural module of Core Ultra.
    copy_some -a /lib/firmware/intel/ibt-* /lib/firmware/intel/sof* /lib/firmware/intel/vpu "${ROOTFS_DIR}/lib/firmware/intel/"
    copy_some -a /lib/firmware/iwlwifi-*.ucode* /lib/firmware/iwlwifi-*.pnvm* "${ROOTFS_DIR}/lib/firmware/"
fi
copy_some -a /lib/firmware/mt7601u.bin* /lib/firmware/regulatory.db* "${ROOTFS_DIR}/lib/firmware/"

# Every library the driver may load at run time has to be here: without libnvidia-nvvm and
# libcuda vkCreateDevice fails for vkd3d-proton (no Direct3D 12 on NVIDIA at all), without libcuda
# no program sees CUDA. `favor-win selftest` (gfx.d3d12) catches a missing one.
# Pack Official NVIDIA 620-open userspace (Vulkan + EGL + GLX + GLES + Wayland/GBM + RT + DLSS/Wine + CUDA + nvidia-smi)
# PCs only: fetch-drivers.sh brings no NVIDIA driver for arm64.
NVIDIA_EXTRA_DEPS=()
if [[ "${ARCH}" == x86_64 && -d "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}" ]]; then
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
        'libcuda.so*' \
        'libnvidia-ptxjitcompiler.so*' \
        'libnvidia-nvvm*.so*' \
        'libnvidia-opencl.so*' \
        'libnvoptix.so*' \
        'libnvidia-tileiras.so*' \
        'libnvidia-fmdrv.so*' \
        'libnvidia-imex.so*' \
        'libnvcuvid.so*' \
        'libnvidia-encode.so*' \
        'libnvidia-opticalflow.so*' \
        'libnvidia-api.so*' \
        'libnvidia-ngx*.so*' \
        'libnvidia-egl-wayland.so*' \
        'libnvidia-egl-wayland2.so*' \
        'libnvidia-egl-gbm.so*' \
        'libnvidia-allocator.so*' \
        'libnvidia-egl-xcb.so*' \
        'libnvidia-egl-xlib.so*'; do
        for f in "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}"/${pat}; do
            [[ -e "$f" ]] || continue
            cp -a "$f" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/"
        done
    done
    # GBM backend of the driver: without it a screen plugged into the NVIDIA card gets no
    # accelerated renderer at all and the whole desktop is drawn by the processor.
    if [[ -e "${ROOTFS_DIR}/usr/lib/${TRIPLET}/libnvidia-allocator.so.1" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gbm"
        ln -sf ../libnvidia-allocator.so.1 "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gbm/nvidia-drm_gbm.so"
    else
        echo "ERROR: libnvidia-allocator is missing from the NVIDIA driver pack (no GBM backend)" >&2
        exit 1
    fi
    if [[ -d "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/nvidia/wine" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/nvidia"
        cp -a "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/nvidia/wine" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/nvidia/"
    fi
    if [[ -f "${EXTRA_DRIVERS}/usr/bin/nvidia-smi" ]]; then
        cp -L "${EXTRA_DRIVERS}/usr/bin/nvidia-smi" "${ROOTFS_DIR}/usr/bin/nvidia-smi"
        chmod 0755 "${ROOTFS_DIR}/usr/bin/nvidia-smi"
        NVIDIA_EXTRA_DEPS+=("${EXTRA_DRIVERS}/usr/bin/nvidia-smi")
    fi
    for nv_so in \
        "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libGLX_nvidia.so.0" \
        "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libEGL_nvidia.so.0" \
        "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libnvidia-egl-wayland.so.1" \
        "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libnvidia-egl-gbm.so.1"; do
        [[ -f "$nv_so" ]] && NVIDIA_EXTRA_DEPS+=("$nv_so")
    done
    # 32-bit part, for the boxes only (favor-box binds it into them).
    if [[ -d "${EXTRA_DRIVERS}/usr/lib/i386-linux-gnu" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/i386-linux-gnu"
        cp -a "${EXTRA_DRIVERS}/usr/lib/i386-linux-gnu"/lib*nvidia*.so* "${ROOTFS_DIR}/usr/lib/i386-linux-gnu/"
    fi
    copy_some -a "${EXTRA_DRIVERS}/usr/share/vulkan/icd.d/nvidia_icd.json" "${ROOTFS_DIR}/usr/share/vulkan/icd.d/"
    copy_some -a "${EXTRA_DRIVERS}/usr/share/vulkan/implicit_layer.d/nvidia_layers.json" "${ROOTFS_DIR}/usr/share/vulkan/implicit_layer.d/"
    copy_some -a "${EXTRA_DRIVERS}/usr/share/glvnd/egl_vendor.d/10_nvidia.json" "${ROOTFS_DIR}/usr/share/glvnd/egl_vendor.d/"
    copy_some -a "${EXTRA_DRIVERS}/usr/share/egl/egl_external_platform.d/"*.json "${ROOTFS_DIR}/usr/share/egl/egl_external_platform.d/"
    # The driver's EGL finds its Wayland, X11 and GBM parts by the names in these files. One that is
    # missing is skipped silently: OpenGL of X11 and Windows programs went to the other card.
    for f in "${ROOTFS_DIR}/usr/lib/${TRIPLET}"/libnvidia-egl-*.so.[0-9]*.[0-9]*; do
        [[ -e "$f" ]] || continue
        n="$(basename "$f")"
        major="${n#*.so.}"
        link="${n%%.so.*}.so.${major%%.*}"
        [[ -e "${ROOTFS_DIR}/usr/lib/${TRIPLET}/${link}" ]] || ln -sfn "$n" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/${link}"
    done
    for lib in $(sed -n 's/.*"library_path"[^"]*"\([^"]*nvidia[^"]*\)".*/\1/p' "${ROOTFS_DIR}/usr/share/egl/egl_external_platform.d/"*.json); do
        [[ -e "${ROOTFS_DIR}/usr/lib/${TRIPLET}/${lib}" ]] || { echo "ERROR: ${lib} of the NVIDIA driver is missing" >&2; exit 1; }
    done
    if [[ -d "${EXTRA_DRIVERS}/usr/share/nvidia" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/share/nvidia"
        copy_some -a "${EXTRA_DRIVERS}/usr/share/nvidia/nvidia-application-profiles-"* "${ROOTFS_DIR}/usr/share/nvidia/"
    fi
fi

# Pack Wayland, XKB, Fontconfig, ALSA, FULL Mesa 3D (EGL/GBM/GLX/DRI/Gallium) & ALL GPU Vulkan drivers
EXTRA_LIBS=(
    /usr/lib/${TRIPLET}/libwayland-client.so.0
    /usr/lib/${TRIPLET}/libwayland-server.so.0
    /usr/lib/${TRIPLET}/libwayland-cursor.so.0
    /usr/lib/${TRIPLET}/libwayland-egl.so.1
    /usr/lib/${TRIPLET}/libxkbcommon.so.0
    /usr/lib/${TRIPLET}/libfontconfig.so.1
    /usr/lib/${TRIPLET}/libfreetype.so.6
    /usr/lib/${TRIPLET}/libasound.so.2
    /usr/lib/${TRIPLET}/libEGL.so.1
    /usr/lib/${TRIPLET}/libEGL_mesa.so.0
    /usr/lib/${TRIPLET}/libgbm.so.1
    /usr/lib/${TRIPLET}/libGL.so.1
    /usr/lib/${TRIPLET}/libGLX.so.0
    /usr/lib/${TRIPLET}/libGLX_mesa.so.0
    /usr/lib/${TRIPLET}/libGLX_indirect.so.0
    /usr/lib/${TRIPLET}/libGLESv2.so.2
    /usr/lib/${TRIPLET}/libGLdispatch.so.0
    /usr/lib/${TRIPLET}/libvulkan.so.1
    /usr/lib/${TRIPLET}/libvulkan_intel.so
    /usr/lib/${TRIPLET}/libvulkan_intel_hasvk.so
    /usr/lib/${TRIPLET}/libvulkan_radeon.so
    /usr/lib/${TRIPLET}/libvulkan_nouveau.so
    /usr/lib/${TRIPLET}/libvulkan_freedreno.so
    /usr/lib/${TRIPLET}/libvulkan_virtio.so
    /usr/lib/${TRIPLET}/libvulkan_lvp.so
    /usr/lib/${TRIPLET}/libgnutls.so.30
    /usr/lib/${TRIPLET}/libnss_dns.so.2
    /usr/lib/${TRIPLET}/libnss_files.so.2
    # Parts of glibc that are empty since 2.34; programs built earlier (Firefox) still ask for them.
    /usr/lib/${TRIPLET}/libpthread.so.0
    /usr/lib/${TRIPLET}/libdl.so.2
    /usr/lib/${TRIPLET}/librt.so.1
    /usr/lib/${TRIPLET}/libutil.so.1
)
for lib in "${EXTRA_LIBS[@]}"; do
    if [[ -f "$lib" ]]; then
        cp -L "$lib" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/$(basename "$lib")"
    fi
done
# Mesa Gallium + DRI drivers (iris/crocus Intel, radeonsi AMD, nouveau, virtio_gpu, swrast)
for gal in /usr/lib/${TRIPLET}/libgallium-*.so; do
    if [[ -f "$gal" ]]; then
        cp -L "$gal" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/$(basename "$gal")"
        EXTRA_LIBS+=("$gal")
    fi
done
if [[ -d /usr/lib/${TRIPLET}/dri ]]; then
    cp -a /usr/lib/${TRIPLET}/dri "${ROOTFS_DIR}/usr/lib/${TRIPLET}/"
    if [[ -f /usr/lib/${TRIPLET}/dri/libdril_dri.so ]]; then
        EXTRA_LIBS+=(/usr/lib/${TRIPLET}/dri/libdril_dri.so)
    fi
fi
if [[ -f /usr/share/glvnd/egl_vendor.d/50_mesa.json ]]; then
    cp /usr/share/glvnd/egl_vendor.d/50_mesa.json "${ROOTFS_DIR}/usr/share/glvnd/egl_vendor.d/"
fi

for icd in intel_icd.json intel_hasvk_icd.json radeon_icd.json nouveau_icd.json freedreno_icd.json virtio_icd.json lvp_icd.json; do
    if [[ -f "/usr/share/vulkan/icd.d/${icd}" ]]; then
        cp "/usr/share/vulkan/icd.d/${icd}" "${ROOTFS_DIR}/usr/share/vulkan/icd.d/"
    fi
done
if [[ -f /usr/share/libdrm/amdgpu.ids ]]; then
    install -D -m 0644 /usr/share/libdrm/amdgpu.ids "${ROOTFS_DIR}/usr/share/libdrm/amdgpu.ids"
fi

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
# Mobile networks: ModemManager speaks with every modem, favor-celld starts it where there is one.
# No file for the bus to start it by: without a modem it does not run.
if [[ -x /usr/sbin/ModemManager ]]; then
    echo "  + Packing ModemManager (mobile networks)..."
    mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/ModemManager" "${ROOTFS_DIR}/usr/libexec" "${ROOTFS_DIR}/usr/share/mobile-broadband-provider-info" \
             "${ROOTFS_DIR}"/etc/ModemManager/{connection.d,fcc-unlock.d,modem-setup.d}
    cp -a "/usr/lib/${TRIPLET}/ModemManager/." "${ROOTFS_DIR}/usr/lib/${TRIPLET}/ModemManager/"
    cp -a /usr/share/ModemManager "${ROOTFS_DIR}/usr/share/"
    # Without its polkit actions ModemManager refuses everything: "Action … is not registered".
    for f in /usr/share/dbus-1/system.d/org.freedesktop.ModemManager1.conf /usr/share/mobile-broadband-provider-info/apns-conf.xml \
             /usr/share/polkit-1/actions/org.freedesktop.ModemManager1.policy; do
        install -D -m 0644 "$f" "${ROOTFS_DIR}$f"
    done
    for b in /usr/sbin/ModemManager /usr/bin/mmcli /usr/libexec/qmi-proxy /usr/libexec/mbim-proxy; do
        [[ -f "$b" ]] || { echo "    ! $b is missing"; continue; }
        install -m 0755 "$b" "${ROOTFS_DIR}$b"; NET_BT_BINS+=("$b")
    done
else
    echo "    ! ModemManager not found: no mobile networks"
fi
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
if [[ -f /usr/lib/${TRIPLET}/ossl-modules/legacy.so ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/ossl-modules"
    cp -L /usr/lib/${TRIPLET}/ossl-modules/legacy.so "${ROOTFS_DIR}/usr/lib/${TRIPLET}/ossl-modules/"
fi
: > "${ROOTFS_DIR}/etc/ppp/options"
install -m 0600 /dev/null "${ROOTFS_DIR}/etc/ppp/chap-secrets"
# FavorOS Media: libmpv (ffmpeg, libass, …) from build/extra-drivers (os-builder/fetch-extras.sh),
# with its whole dependency closure; libraries already in the image are kept.
MPV_LIB="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libmpv.so.2"
if [[ -f "$MPV_LIB" ]]; then
    echo "  + Packing libmpv for FavorOS Media..."
    EL="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}"
    for lib in "$MPV_LIB" $(LD_LIBRARY_PATH="$EL" ldd "$MPV_LIB" | grep -oE '=> /[^ ]+' | cut -c4-); do
        dest="${ROOTFS_DIR}/usr/lib/${TRIPLET}/$(basename "$lib")"
        [[ -e "$dest" || -e "${ROOTFS_DIR}/lib/${TRIPLET}/$(basename "$lib")" ]] || cp -L "$lib" "$dest"
    done
else
    echo "  ! libmpv not found (run os-builder/fetch-extras.sh): FavorOS Media will not play"
fi
# The clipboard for programs that are not windows (Files, Device Link).
for t in wl-copy wl-paste; do
    for src in "${EXTRA_DRIVERS}/usr/bin/$t" "/usr/bin/$t"; do
        [[ -f "$src" ]] || continue
        install -m 0755 "$src" "${ROOTFS_DIR}/usr/bin/$t"
        break
    done
done
# Disks of Mac computers (APFS), reading only: os-builder/build-apfs.sh.
APFS_DIR="${BUILD_DIR}/apfs-${ARCH}"
if [[ -x "${APFS_DIR}/fsapfsmount" ]]; then
    install -m 0755 "${APFS_DIR}/fsapfsmount" "${APFS_DIR}/fsapfsinfo" "${ROOTFS_DIR}/usr/bin/"
    install -D -m 0644 "${APFS_DIR}/LICENSE" "${ROOTFS_DIR}/usr/share/licenses/libfsapfs/LICENSE"
    NET_BT_BINS+=("${APFS_DIR}/fsapfsmount")
fi
# Live captions: whisper-cli (os-builder/build-whisper.sh).
WHISPER_DIR="${BUILD_DIR}/whisper-${ARCH}"
if [[ -x "${WHISPER_DIR}/whisper-cli" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/favoros/whisper" "${ROOTFS_DIR}/usr/share/licenses/whisper.cpp"
    cp -a "${WHISPER_DIR}/." "${ROOTFS_DIR}/usr/lib/favoros/whisper/"
    mv "${ROOTFS_DIR}/usr/lib/favoros/whisper/LICENSE" "${ROOTFS_DIR}/usr/share/licenses/whisper.cpp/LICENSE"
    ln -sf ../lib/favoros/whisper/whisper-cli "${ROOTFS_DIR}/usr/bin/whisper-cli"
fi
# Face unlock: its models (os-builder/fetch-face-models.sh). Without them it is not offered.
FACE_MODELS="${BUILD_DIR}/face-models"
if [[ -f "${FACE_MODELS}/auraface.onnx" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/favoros/face"
    install -m 0644 "${FACE_MODELS}"/*.onnx "${ROOTFS_DIR}/usr/share/favoros/face/"
    # Tells whose face it is three times sooner (os-builder/build-facenet.sh).
    if [[ -f "${BUILD_DIR}/facenet-${ARCH}/libfavor-facenet.so" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/favoros/facenet"
        install -m 0644 "${BUILD_DIR}/facenet-${ARCH}"/{libfavor-facenet.so,auraface.param,auraface.bin} "${ROOTFS_DIR}/usr/lib/favoros/facenet/"
    else
        echo "  ! no quick face engine (run os-builder/build-facenet.sh ${ARCH}): face unlock is slower" >&2
    fi
else
    echo "  ! no face models (run os-builder/fetch-face-models.sh): the image will not offer face unlock" >&2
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
    copy_some -aL /usr/lib/cups/. "${ROOTFS_DIR}/usr/lib/cups/"
    # The hp backend asks these what a printer can do.
    [[ -f /etc/hp/hplip.conf && -d /usr/share/hplip/data/models ]] || { echo "ERROR: hplip is not in the root (packages.txt)" >&2; exit 1; }
    mkdir -p "${ROOTFS_DIR}/etc/hp" "${ROOTFS_DIR}/usr/share/hplip/data"
    cp -L /etc/hp/hplip.conf "${ROOTFS_DIR}/etc/hp/"
    cp -aL /usr/share/hplip/data/models "${ROOTFS_DIR}/usr/share/hplip/data/"
    copy_some -aL /usr/share/cups/. "${ROOTFS_DIR}/usr/share/cups/"
    copy_some -aL /usr/share/ppd/. "${ROOTFS_DIR}/usr/share/ppd/"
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
    for so in /usr/lib/${TRIPLET}/libgs.so.10 /usr/lib/${TRIPLET}/libcupsfilters.so.2 /usr/lib/${TRIPLET}/libppd.so.2; do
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
# pkexec (no polkit): favor-pkg opens the installer for a package file, sudo for the rest.
ln -sf favor-pkg "${ROOTFS_DIR}/usr/bin/pkexec"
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
for b in /usr/bin/Xwayland /usr/bin/xkbcomp /usr/bin/fusermount3 /usr/bin/curl /usr/bin/gdbus /usr/bin/xdg-mime /usr/bin/xdg-settings; do
    [[ -f "$b" ]] || { echo "    ! $b missing"; continue; }
    cp -L "$b" "${ROOTFS_DIR}${b}"; chmod 0755 "${ROOTFS_DIR}${b}"; NET_BT_BINS+=("$b")
done
ln -sf fusermount3 "${ROOTFS_DIR}/usr/bin/fusermount"
mkdir -p "${ROOTFS_DIR}/usr/share/X11"
[[ -d /usr/share/X11/xkb && ! -d "${ROOTFS_DIR}/usr/share/X11/xkb" ]] && cp -aL /usr/share/X11/xkb "${ROOTFS_DIR}/usr/share/X11/"
for lib in libfuse.so.2 libfuse3.so.4 libxcb-icccm.so.4 libxcb-keysyms.so.1 libxcb-render-util.so.0 libxcb-cursor.so.0 \
           libxcb-image.so.0 libxcb-util.so.1 libxcb-xinerama.so.0 libxcb-xinput.so.0 libxcb-shape.so.0 libxcb-xfixes.so.0 \
           libxcb-randr.so.0 libxcb-sync.so.1 libxcb-glx.so.0 libxcb-present.so.0 libxkbcommon-x11.so.0 libX11-xcb.so.1 \
           libXcursor.so.1 libXi.so.6 libXdamage.so.1 libXcomposite.so.1 libXinerama.so.1 libXtst.so.6 libXss.so.1 \
           libXrandr.so.2 libSM.so.6 libICE.so.6 libXt.so.6 libwayland-egl.so.1 libwayland-cursor.so.0 \
           libgtk-3.so.0 libgtk-4.so.1 libadwaita-1.so.0 libgdk-3.so.0 libnss3.so libnssutil3.so libsmime3.so libnspr4.so libsecret-1.so.0 \
           libnotify.so.4 libatk-bridge-2.0.so.0 libcups.so.2 libgbm.so.1 libdrm.so.2 libasound.so.2 \
           libatomic.so.1 libSDL2-2.0.so.0 libSDL3.so.0 libssl.so.3 libcrypto.so.3 libsqlite3.so.0; do
    f="/usr/lib/${TRIPLET}/${lib}"
    [[ -e "$f" ]] || continue
    cp -aL "$f" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/${lib}"
    NET_BT_BINS+=("$f")
done
# GTK3/GTK4 runtime modules, GSettings schemas, and gdk-pixbuf loaders (SVG/WebP/etc.) for Linux apps & AppImages.
for d in /usr/lib/${TRIPLET}/gtk-3.0 /usr/lib/${TRIPLET}/gtk-4.0 /usr/share/glib-2.0/schemas; do
    [[ -d "$d" ]] || continue
    mkdir -p "${ROOTFS_DIR}${d}"
    copy_some -aL "$d/." "${ROOTFS_DIR}${d}/"
done
if [[ -d "${ROOTFS_DIR}/usr/share/glib-2.0/schemas" && ! -f "${ROOTFS_DIR}/usr/share/glib-2.0/schemas/gschemas.compiled" ]] && command -v glib-compile-schemas >/dev/null 2>&1; then
    glib-compile-schemas "${ROOTFS_DIR}/usr/share/glib-2.0/schemas" 2>/dev/null || true
fi
if [[ -d /usr/lib/${TRIPLET}/gdk-pixbuf-2.0/2.10.0 ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gdk-pixbuf-2.0/2.10.0"
    copy_some -aL /usr/lib/${TRIPLET}/gdk-pixbuf-2.0/2.10.0/. "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gdk-pixbuf-2.0/2.10.0/"
    while IFS= read -r so; do NET_BT_BINS+=("$so"); done < <(find /usr/lib/${TRIPLET}/gdk-pixbuf-2.0/2.10.0/loaders -name '*.so' -type f 2>/dev/null)
fi
# Network places in Files (SFTP, FTP, SMB, WebDAV, later clouds): rclone mounts them through
# FUSE (fusermount3 is setuid below), so every program — Windows ones too — sees plain folders.
if [[ -f "${EXTRA_DRIVERS}/usr/bin/rclone" ]]; then
    echo "  + Packing rclone (network places)..."
    install -m 0755 "${EXTRA_DRIVERS}/usr/bin/rclone" "${ROOTFS_DIR}/usr/bin/rclone"
fi
# Android phones and players in Files (file transfer, MTP): go-mtpfs shows the phone as a FUSE
# folder; 71-favoros-phones.rules gives the session user the USB device.
if [[ -f "${EXTRA_DRIVERS}/usr/bin/go-mtpfs" ]]; then
    echo "  + Packing go-mtpfs (phones)..."
    install -m 0755 "${EXTRA_DRIVERS}/usr/bin/go-mtpfs" "${ROOTFS_DIR}/usr/bin/go-mtpfs"
    NET_BT_BINS+=("${EXTRA_DRIVERS}/usr/bin/go-mtpfs")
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
    # RAR is unpacked by a separate codec (Debian's 7zip leaves it out for its licence).
    if [[ -f "${EXTRA_DRIVERS}/usr/lib/7zip/Codecs/Rar.so" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/7zip/Codecs" "${ROOTFS_DIR}/usr/share/doc/7zip-rar"
        cp -a "${EXTRA_DRIVERS}/usr/lib/7zip/Codecs/Rar.so" "${ROOTFS_DIR}/usr/lib/7zip/Codecs/"
        cp -a "${EXTRA_DRIVERS}/usr/share/doc/7zip-rar/copyright" "${EXTRA_DRIVERS}/usr/share/doc/7zip-rar/unRarLicense.txt" "${ROOTFS_DIR}/usr/share/doc/7zip-rar/"
    else
        echo "WARNING: 7zip-rar missing (run os-builder/fetch-extras.sh): RAR archives cannot be unpacked" >&2
    fi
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
    for loader in glycin-image-rs glycin-svg glycin-heif glycin-jxl; do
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
if [[ -x "$SUDO_SRC" && -f /usr/lib/${TRIPLET}/security/pam_unix.so ]]; then
    echo "  + Packing sudo (administrators, own password) + PAM..."
    install -m 4755 -o root -g root "$(readlink -f "$SUDO_SRC")" "${ROOTFS_DIR}/usr/bin/sudo" 2>/dev/null \
        || { cp -L "$SUDO_SRC" "${ROOTFS_DIR}/usr/bin/sudo"; chmod 4755 "${ROOTFS_DIR}/usr/bin/sudo"; }
    NET_BT_BINS+=("$(readlink -f "$SUDO_SRC")")
    SEC="${ROOTFS_DIR}/usr/lib/${TRIPLET}/security"
    mkdir -p "$SEC" "${ROOTFS_DIR}/etc/pam.d" "${ROOTFS_DIR}/etc/sudoers.d"
    for m in pam_unix pam_deny pam_permit pam_env pam_rootok; do
        cp -L "/usr/lib/${TRIPLET}/security/$m.so" "$SEC/"
        NET_BT_BINS+=("/usr/lib/${TRIPLET}/security/$m.so")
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
ESPEAK_LIB="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}"
if [[ -f "${EXTRA_DRIVERS}/usr/bin/espeak-ng" && -d "${ESPEAK_LIB}/espeak-ng-data" ]]; then
    echo "  + Packing espeak-ng (ru, uk, en)..."
    cp -L "${EXTRA_DRIVERS}/usr/bin/espeak-ng" "${ROOTFS_DIR}/usr/bin/espeak-ng"
    chmod 0755 "${ROOTFS_DIR}/usr/bin/espeak-ng"
    for so in "${ESPEAK_LIB}"/libespeak-ng.so.1* "${ESPEAK_LIB}"/libpcaudio.so.0* "${ESPEAK_LIB}"/libsonic.so.0*; do
        [[ -e "$so" ]] && cp -a "$so" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/"
    done
    ED="${ROOTFS_DIR}/usr/lib/${TRIPLET}/espeak-ng-data"
    mkdir -p "$ED"
    for f in "${ESPEAK_LIB}/espeak-ng-data"/*; do
        case "$(basename "$f")" in
            *_dict) ;;
            *) cp -a "$f" "$ED/" ;;
        esac
    done
    for d in ru en uk; do
        copy_some -a "${ESPEAK_LIB}/espeak-ng-data/${d}_dict" "$ED/"
    done
    NET_BT_BINS+=("${ROOTFS_DIR}/usr/bin/espeak-ng" "${ESPEAK_LIB}/libespeak-ng.so.1" "${ESPEAK_LIB}/libpcaudio.so.0" "${ESPEAK_LIB}/libsonic.so.0")
fi
if [[ -f "${EXTRA_DRIVERS}/usr/bin/dbus-daemon" ]]; then
    cp -L "${EXTRA_DRIVERS}/usr/bin/dbus-daemon" "${ROOTFS_DIR}/usr/bin/dbus-daemon"
    chmod 0755 "${ROOTFS_DIR}/usr/bin/dbus-daemon"
    NET_BT_BINS+=("${EXTRA_DRIVERS}/usr/bin/dbus-daemon")
fi
# Fingerprint readers: fprintd (GPL-2.0+) and libfprint (LGPL-2.1+), started by the lock screen and
# Settings when they need the reader (crates/favor-bio). fprintd asks polkit who may use it; only
# root may (config/polkit). Taken from this system, else from build/extra-drivers.
FPRINT_FROM=""
[[ -x /usr/libexec/fprintd ]] || FPRINT_FROM="${EXTRA_DRIVERS}"
if [[ -x "${FPRINT_FROM}/usr/libexec/fprintd" && -x /usr/lib/polkit-1/polkitd ]]; then
    echo "  + Packing fprintd, libfprint and polkitd (fingerprint readers)..."
    mkdir -p "${ROOTFS_DIR}"/usr/libexec "${ROOTFS_DIR}"/usr/lib/polkit-1 "${ROOTFS_DIR}"/etc/polkit-1/rules.d \
        "${ROOTFS_DIR}"/usr/share/polkit-1/{actions,rules.d} "${ROOTFS_DIR}"/usr/lib/udev/rules.d "${ROOTFS_DIR}"/var/lib/fprint
    install -m 0755 "${FPRINT_FROM}/usr/libexec/fprintd" "${ROOTFS_DIR}/usr/libexec/fprintd"
    install -m 0644 "${FPRINT_FROM}/etc/fprintd.conf" "${ROOTFS_DIR}/etc/fprintd.conf"
    install -m 0755 /usr/lib/polkit-1/polkitd "${ROOTFS_DIR}/usr/lib/polkit-1/polkitd"
    NET_BT_BINS+=(/usr/lib/polkit-1/polkitd "${FPRINT_FROM}/usr/libexec/fprintd")
    for so in "${FPRINT_FROM}/usr/lib/${TRIPLET}"/{libfprint-2.so.2,libfprint-2-tod.so.1,libgusb.so.2}; do
        [[ -e "$so" ]] || continue
        cp -L "$so" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/"
        NET_BT_BINS+=("$so")
    done
    install -m 0644 "${FPRINT_FROM}/usr/share/dbus-1/system.d/net.reactivated.Fprint.conf" \
        /usr/share/dbus-1/system.d/org.freedesktop.PolicyKit1.conf "${ROOTFS_DIR}/usr/share/dbus-1/system.d/"
    install -m 0644 "${FPRINT_FROM}/usr/share/polkit-1/actions/net.reactivated.fprint.device.policy" \
        /usr/share/polkit-1/actions/org.freedesktop.policykit.policy "${ROOTFS_DIR}/usr/share/polkit-1/actions/"
    install -m 0644 /usr/share/polkit-1/rules.d/50-default.rules \
        "${ROOT_DIR}/os-builder/config/polkit/50-favoros-fingerprint.rules" "${ROOTFS_DIR}/usr/share/polkit-1/rules.d/"
    [[ ! -f /usr/share/polkit-1/polkitd.conf ]] || install -m 0644 /usr/share/polkit-1/polkitd.conf "${ROOTFS_DIR}/usr/share/polkit-1/"
    # The readers on the SPI bus need their driver bound by udev; power saving of the USB ones is
    # in the hwdb of systemd.
    install -m 0644 "${FPRINT_FROM}"/usr/lib/udev/rules.d/*libfprint*.rules "${ROOTFS_DIR}/usr/lib/udev/rules.d/"
fi
copy_some -L /usr/share/dbus-1/system.conf "${ROOTFS_DIR}/usr/share/dbus-1/system.conf"
copy_some -L /usr/share/dbus-1/session.conf "${ROOTFS_DIR}/usr/share/dbus-1/session.conf"
copy_some -L /usr/share/dbus-1/system.d/bluetooth.conf "${ROOTFS_DIR}/usr/share/dbus-1/system.d/bluetooth.conf"
# favor-svc answers as systemd to programs that manage their services.
cp "${ROOT_DIR}/os-builder/config/dbus/org.freedesktop.systemd1.conf" "${ROOTFS_DIR}/usr/share/dbus-1/system.d/"
cp "${ROOT_DIR}/os-builder/config/dbus/org.favoros.Fingerprint.conf" "${ROOTFS_DIR}/usr/share/dbus-1/system.d/"
copy_some -L /usr/share/misc/pci.ids "${ROOTFS_DIR}/usr/share/misc/pci.ids"
copy_some -L /usr/share/misc/usb.ids "${ROOTFS_DIR}/usr/share/misc/usb.ids"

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
    # Release images carry no SSH keys: each install keeps its own list on the system drive
    # (Settings -> Remote access). A test image may add a maintainer key, named explicitly.
    # SSH stays off until it is enabled in Settings -> Remote access.
    EXTRA_SSH_KEYS="${FAVOR_EXTRA_AUTHORIZED_KEYS:-}"
    if [[ -n "${EXTRA_SSH_KEYS}" && -f "${EXTRA_SSH_KEYS}" ]]; then
        cat "${EXTRA_SSH_KEYS}" >> "${ROOTFS_DIR}/root/.ssh/authorized_keys"
        chmod 0600 "${ROOTFS_DIR}/root/.ssh/authorized_keys"
        echo "    + authorized_keys: $(wc -l < "${EXTRA_SSH_KEYS}") key(s) from ${EXTRA_SSH_KEYS}"
    fi
    cp -L "${EXTRA_DRIVERS}/usr/sbin/dropbear" "${ROOTFS_DIR}/usr/sbin/dropbear"
    chmod 0755 "${ROOTFS_DIR}/usr/sbin/dropbear"
    REMOTE_FW_BINS+=("${EXTRA_DRIVERS}/usr/sbin/dropbear")
    # Files of this computer over SSH (sftp://): dropbear has no such server of its own and
    # starts this path.
    if [[ -f "${EXTRA_DRIVERS}/usr/lib/openssh/sftp-server" ]]; then
        cp -L "${EXTRA_DRIVERS}/usr/lib/openssh/sftp-server" "${ROOTFS_DIR}/usr/lib/sftp-server"
        chmod 0755 "${ROOTFS_DIR}/usr/lib/sftp-server"
        REMOTE_FW_BINS+=("${EXTRA_DRIVERS}/usr/lib/openssh/sftp-server")
    fi
    for db_tool in dropbearkey dbclient dropbearconvert; do
        if [[ -f "${EXTRA_DRIVERS}/usr/bin/${db_tool}" ]]; then
            cp -L "${EXTRA_DRIVERS}/usr/bin/${db_tool}" "${ROOTFS_DIR}/usr/bin/${db_tool}"
            chmod 0755 "${ROOTFS_DIR}/usr/bin/${db_tool}"
            REMOTE_FW_BINS+=("${EXTRA_DRIVERS}/usr/bin/${db_tool}")
        fi
    done
    for tlib in libtomcrypt.so* libtommath.so*; do
        for f in "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}"/${tlib}; do
            [[ -e "$f" ]] || continue
            cp -a "$f" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/"
            [[ -f "$f" && ! -L "$f" ]] && REMOTE_FW_BINS+=("$f")
        done
    done
fi
# Names of computers in the home network (name.local), asked of avahi-daemon.
if [[ -f "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libnss_mdns4_minimal.so.2" ]]; then
    cp -L "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libnss_mdns4_minimal.so.2" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/"
fi
if [[ -f "${EXTRA_DRIVERS}/usr/sbin/xrdp" ]]; then
    mkdir -p "${ROOTFS_DIR}/etc/xrdp" \
             "${ROOTFS_DIR}/usr/lib/${TRIPLET}/xrdp" \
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
    PW_XRDP="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/pipewire-0.3/libpipewire-module-xrdp.so"
    if [[ -f "$PW_XRDP" ]]; then
        mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}/pipewire-0.3"
        cp -L "$PW_XRDP" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/pipewire-0.3/"
    fi
    for xso in "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/xrdp"/*.so*; do
        [[ -e "$xso" ]] || continue
        cp -a "$xso" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/xrdp/"
        [[ -f "$xso" && ! -L "$xso" ]] && REMOTE_FW_BINS+=("$xso")
    done
    copy_some -a "${EXTRA_DRIVERS}/etc/xrdp/." "${ROOTFS_DIR}/etc/xrdp/"
    copy_some -a "${EXTRA_DRIVERS}/usr/share/xrdp/." "${ROOTFS_DIR}/usr/share/xrdp/"
    # Generate self-signed TLS 1.2/1.3 certificate and RSA keypair for xrdp out of the box
    if command -v openssl >/dev/null 2>&1; then
        openssl req -x509 -newkey rsa:2048 -nodes \
            -keyout "${ROOTFS_DIR}/etc/xrdp/key.pem" \
            -out "${ROOTFS_DIR}/etc/xrdp/cert.pem" \
            -days 3650 -subj "/CN=FavorOS-PC/O=FavorOS" >/dev/null 2>&1 || true
        chmod 0600 "${ROOTFS_DIR}/etc/xrdp/key.pem" 2>/dev/null || true
    fi
    if [[ -f "${EXTRA_DRIVERS}/usr/bin/xrdp-keygen" ]]; then
        LD_LIBRARY_PATH="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/xrdp" \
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

echo "  + Packing bash with the FavorOS prompt and completions..."
SHELL_TERM_BINS=()
# bash: FavorOS prompt, colours, completion and history (config/bash).
install -D -m 0644 "${ROOT_DIR}/config/bash/favoros.bashrc" "${ROOTFS_DIR}/etc/bash.bashrc"
install -D -m 0644 "${ROOT_DIR}/config/bash/favoros.bashrc" "${ROOTFS_DIR}/etc/profile.d/favoros.sh"
install -D -m 0644 "${ROOT_DIR}/config/bash/inputrc" "${ROOTFS_DIR}/etc/inputrc"
install -D -m 0644 -t "${ROOTFS_DIR}/usr/share/favoros/bash" "${ROOT_DIR}/config/bash/favor-windows.bash" "${ROOT_DIR}/config/bash/cmdlets.txt"
cat > "${ROOTFS_DIR}/etc/profile" <<'PROFILE'
# Login shells (console, SSH): the same environment and prompt as the Terminal.
for f in /etc/profile.d/*.sh; do [ -r "$f" ] && . "$f"; done
PROFILE
if [[ -d /usr/share/bash-completion ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/share/bash-completion"
    cp -a /usr/share/bash-completion/. "${ROOTFS_DIR}/usr/share/bash-completion/"
    merge_new "${EXTRA_DRIVERS}/usr/share/bash-completion" "${ROOTFS_DIR}/usr/share/bash-completion"
    # The older names (_init_completion…): programs that bring a completion of their own still call them.
    install -D -m 0644 -t "${ROOTFS_DIR}/etc/bash_completion.d" /etc/bash_completion.d/000_bash_completion_compat.bash
fi
# Pack Flatpak 1.18.4 + Bubblewrap (bwrap) + Flathub GPG + TLS CA bundle for FavorOS App Store
echo "  + Packing Flatpak App Store runtime (flatpak + bwrap + Flathub + TLS certs)..."
mkdir -p "${ROOTFS_DIR}/etc/favoros" \
         "${ROOTFS_DIR}/etc/ssl/certs" \
         "${ROOTFS_DIR}/usr/libexec" \
         "${ROOTFS_DIR}/usr/share/flatpak" \
         "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gio/modules"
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
if [[ -f "${ROOTFS_DIR}/usr/bin/flatpak" ]]; then
    mkdir -p "${ROOTFS_DIR}/usr/libexec/favoros"
    mv "${ROOTFS_DIR}/usr/bin/flatpak" "${ROOTFS_DIR}/usr/libexec/favoros/flatpak"
    install -m 0755 "${ROOT_DIR}/os-builder/config/flatpak" "${ROOTFS_DIR}/usr/bin/flatpak"
fi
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
# Ours keeps the paths in use: programs and games start from a folder picked in the file dialog.
DOCUMENT_PORTAL="${BUILD_DIR}/document-portal/$(dpkg --print-architecture)/xdg-document-portal"
if [[ -x "${DOCUMENT_PORTAL}" ]]; then
    install -m 0755 "${DOCUMENT_PORTAL}" "${ROOTFS_DIR}/usr/libexec/xdg-document-portal"
else
    echo "WARNING: document portal not built (run os-builder/build-document-portal.sh): games on picked folders do not start" >&2
fi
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
GIO_LD=/usr/lib/${TRIPLET}/glib-2.0/gio-launch-desktop
[[ -x "$GIO_LD" ]] || { echo "ERROR: $GIO_LD (libglib2.0-bin) is needed on the build machine" >&2; exit 1; }
mkdir -p "${ROOTFS_DIR}$(dirname "$GIO_LD")"
cp -L "$GIO_LD" "${ROOTFS_DIR}${GIO_LD}"
cp -L "$GIO_LD" "${ROOTFS_DIR}/usr/bin/gio-launch-desktop"
cp "${ROOT_DIR}/crates/favor-portal/data/favor-portals.conf" "${ROOTFS_DIR}/usr/share/xdg-desktop-portal/"
# Screen capture for OBS & co.: xdg-desktop-portal-wlr (ScreenCast/Screenshot over the
# compositor's wlr-screencopy into PipeWire); favor-share-pick asks which screen or window.
if [[ -f "${EXTRA_DRIVERS}/usr/libexec/xdg-desktop-portal-wlr" ]]; then
    echo "  + Packing xdg-desktop-portal-wlr (screen capture)..."
    install -m 0755 "${EXTRA_DRIVERS}/usr/libexec/xdg-desktop-portal-wlr" "${ROOTFS_DIR}/usr/libexec/xdg-desktop-portal-wlr"
    NET_BT_BINS+=("${EXTRA_DRIVERS}/usr/libexec/xdg-desktop-portal-wlr")
    cp "${EXTRA_DRIVERS}/usr/share/xdg-desktop-portal/portals/wlr.portal" "${ROOTFS_DIR}/usr/share/xdg-desktop-portal/portals/"
    cp "${EXTRA_DRIVERS}/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.wlr.service" "${ROOTFS_DIR}/usr/share/dbus-1/services/"
    rm -f "${ROOTFS_DIR}/usr/lib/${TRIPLET}/libinih.so.1"
    cp -L "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libinih.so.1" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/libinih.so.1"
    mkdir -p "${ROOTFS_DIR}/etc/xdg/xdg-desktop-portal-wlr"
    printf '[screencast]\nchooser_type=simple\nchooser_cmd=/usr/bin/favor-share-pick\nmax_fps=60\n' > "${ROOTFS_DIR}/etc/xdg/xdg-desktop-portal-wlr/config"
fi
if [[ -d /usr/share/flatpak/triggers ]]; then
    cp -a /usr/share/flatpak/triggers "${ROOTFS_DIR}/usr/share/flatpak/"
fi
if [[ -d /usr/lib/${TRIPLET}/gio/modules ]]; then
    for gm in libgiognutls.so giomodule.cache; do
        if [[ -f "/usr/lib/${TRIPLET}/gio/modules/${gm}" ]]; then
            cp -L "/usr/lib/${TRIPLET}/gio/modules/${gm}" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/gio/modules/${gm}"
        fi
    done
    if [[ -f /usr/lib/${TRIPLET}/gio/modules/libgiognutls.so ]]; then
        FLATPAK_BINS+=(/usr/lib/${TRIPLET}/gio/modules/libgiognutls.so)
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
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/ntdll.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/win32u.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/winewayland.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/winealsa.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/winevulkan.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/ws2_32.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/bcrypt.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/crypt32.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/secur32.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/winegstreamer.so" \
    "${ROOTFS_DIR}/opt/wine-stable/lib/wine/${WINE_UNIX}/winedmo.so" \
    "${ROOTFS_DIR}/usr/lib/${TRIPLET}/libvkd3d.so.1" \
    "${ROOTFS_DIR}/usr/lib/${TRIPLET}/libvkd3d-shader.so.1"

# GStreamer for Windows programs' video and audio (Wine's winegstreamer): core, base, the
# demuxers/parsers Wine's media pipeline builds and FFmpeg decoders; libraries from extra-drivers.
GST_SRC="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}"
if [[ -d "${GST_SRC}/gstreamer-1.0" ]]; then
    echo "  + Packing GStreamer (video/audio for Windows programs)"
    GST_DST="${ROOTFS_DIR}/usr/lib/${TRIPLET}"
    mkdir -p "${GST_DST}/gstreamer-1.0" "${GST_DST}/gstreamer1.0/gstreamer-1.0"
    cp -a "${GST_SRC}"/libgst*.so* "${GST_DST}/"
    GST_ELF=()
    for pl in coreelements playback typefindfunctions autodetect app audioconvert audioresample videoconvertscale \
              videorate deinterlace videofilter volume ogg vorbis opus theora pbtypes rawparse isomp4 matroska avi wavparse \
              flv realmedia subparse vpx faad a52dec mpeg2dec \
              audioparsers id3demux mpg123 apetag flac libav videoparsersbad \
              video4linux2 v4l2codecs nvcodec va vulkan openh264 mpegpsdemux mpegtsdemux opusparse voaacenc asfmux asf; do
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
if [[ "${ARCH}" == x86_64 ]]; then
    echo "  + Hardware video for NVIDIA (VA-API)"
    lib="usr/lib/${TRIPLET}/dri/nvidia_drv_video.so"
    install -D -m 0644 "${EXTRA_DRIVERS}/${lib}" "${ROOTFS_DIR}/${lib}" ||
        { echo "ERROR: no ${lib} (run os-builder/fetch-extras.sh)" >&2; exit 1; }
    copy_deps "${ROOTFS_DIR}" "${ROOTFS_DIR}/${lib}"
fi

# Peripherals & pro-audio libraries for Windows programs (Wine dlopen targets):
# - libv4l2 / libv4lconvert: webcams (qcap.so / DirectShow)
# - libsane: scanners (sane.ds / TWAIN)
# - libgphoto2: cameras (gphoto2.ds / PTP)
# - pipewire-jack: low-latency JACK audio for DAWs and WineASIO
PERIPH_ELF=()
LIB_DST="${ROOTFS_DIR}/usr/lib/${TRIPLET}"
for so in libv4l2.so.0 libv4lconvert.so.0 libsane.so.1 libgphoto2.so.6 libgphoto2_port.so.12; do
    for base in "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}" /usr/lib/${TRIPLET}; do
        if [[ -e "${base}/${so}" ]]; then
            cp -aL "${base}/${so}" "${LIB_DST}/${so}"
            PERIPH_ELF+=("${LIB_DST}/${so}")
            break
        fi
    done
done
if [[ -d "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/pipewire-0.3/jack" ]]; then
    mkdir -p "${LIB_DST}/pipewire-0.3/jack"
    cp -a "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/pipewire-0.3/jack/." "${LIB_DST}/pipewire-0.3/jack/"
    for jf in "${LIB_DST}/pipewire-0.3/jack"/libjack*.so.0; do
        [[ -e "$jf" ]] && ln -sfn "pipewire-0.3/jack/$(basename "$jf")" "${LIB_DST}/$(basename "$jf")" && PERIPH_ELF+=("$jf")
    done
fi
if [[ -x "${EXTRA_DRIVERS}/usr/bin/pw-jack" ]]; then
    cp -a "${EXTRA_DRIVERS}/usr/bin/pw-jack" "${ROOTFS_DIR}/usr/bin/pw-jack"
fi
if [[ -d "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/spa-0.2/jack" ]]; then
    mkdir -p "${LIB_DST}/spa-0.2/jack"
    cp -a "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/spa-0.2/jack/." "${LIB_DST}/spa-0.2/jack/"
fi
if [[ -d "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/sane" ]]; then
    mkdir -p "${LIB_DST}/sane" "${ROOTFS_DIR}/etc/sane.d"
    cp -a "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/sane/." "${LIB_DST}/sane/"
    [[ -d "${EXTRA_DRIVERS}/etc/sane.d" ]] && cp -a "${EXTRA_DRIVERS}/etc/sane.d/." "${ROOTFS_DIR}/etc/sane.d/"
fi
if [[ -d "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libgphoto2" ]]; then
    cp -a "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libgphoto2" "${LIB_DST}/"
    [[ -d "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libgphoto2_port" ]] && \
        cp -a "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}/libgphoto2_port" "${LIB_DST}/"
fi
if (( ${#PERIPH_ELF[@]} > 0 )); then
    LD_LIBRARY_PATH="${EXTRA_DRIVERS}/usr/lib/${TRIPLET}:${LIB_DST}" \
        ldd "${PERIPH_ELF[@]}" 2>/dev/null | awk '/=> \//{print $3}' | sort -u |
    while read -r lib; do
        [[ -e "${ROOTFS_DIR}${lib}" || -e "${LIB_DST}/$(basename "$lib")" ]] && continue
        cp -L "$lib" "${LIB_DST}/$(basename "$lib")"
    done
    echo "  + Packing Windows peripheral libs (v4l2 webcam, SANE, gPhoto2, PipeWire JACK)"
fi

# Ubuntu Desktop runtime layer (Qt5/Qt6 + Wayland/XCB, GTK3/4/Adwaita, Electron/CEF, FUSE2,
# OpenCL/GLU/VA-API/VDPAU, SDL2, codecs, schemas, xdg-utils) from fetch-ubuntu-desktop-base.sh.
# Added with merge_new: FavorOS's own binaries, configs, Wine and PipeWire always win.
UBUNTU_BASE="${BUILD_DIR}/ubuntu-desktop-base"
if [[ -d "${UBUNTU_BASE}/usr/lib/${TRIPLET}" ]]; then
    echo "  + Merging Ubuntu desktop runtime layer (${UBUNTU_BASE})..."
    mkdir -p "${ROOTFS_DIR}/usr/lib/${TRIPLET}" "${ROOTFS_DIR}/usr/libexec" "${ROOTFS_DIR}/usr/bin"
    # The PAM modules are FavorOS's own choice.
    merge_new_libs "${UBUNTU_BASE}/usr/lib/${TRIPLET}" "${ROOTFS_DIR}/usr/lib/${TRIPLET}" --exclude=./security
    for sub in file qt5 qt6 gtk-3.0 gtk-4.0 gdk-pixbuf-2.0 gio; do
        merge_new "${UBUNTU_BASE}/usr/lib/${sub}" "${ROOTFS_DIR}/usr/lib/${sub}"
    done
    merge_new "${UBUNTU_BASE}/usr/libexec" "${ROOTFS_DIR}/usr/libexec"
    for shsub in glib-2.0 gtk-3.0 gtk-4.0 icons mime X11 xkeyboard-config-2 libwacom sounds themes qt5 qt6 xml misc iso-codes locale; do
        merge_new "${UBUNTU_BASE}/usr/share/${shsub}" "${ROOTFS_DIR}/usr/share/${shsub}"
    done
    # The settings of GTK programs are kept by dconf, started when one of them writes.
    if [[ -x "${ROOTFS_DIR}/usr/libexec/dconf-service" ]]; then
        install -D -m 0644 -t "${ROOTFS_DIR}/usr/share/dbus-1/services" "${UBUNTU_BASE}/usr/share/dbus-1/services/ca.desrt.dconf.service"
    fi
    for tool in xdg-open xdg-mime xdg-settings xdg-desktop-menu xdg-icon-resource xdg-email xdg-screensaver update-mime-database gtk-update-icon-cache gtk4-update-icon-cache; do
        if [[ -f "${UBUNTU_BASE}/usr/bin/${tool}" && ! -e "${ROOTFS_DIR}/usr/bin/${tool}" ]]; then
            cp -a "${UBUNTU_BASE}/usr/bin/${tool}" "${ROOTFS_DIR}/usr/bin/${tool}"
        fi
    done
    if [[ -d "${ROOTFS_DIR}/usr/share/glib-2.0/schemas" ]] && command -v glib-compile-schemas >/dev/null 2>&1; then
        glib-compile-schemas "${ROOTFS_DIR}/usr/share/glib-2.0/schemas" 2>/dev/null || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        for theme in Adwaita AdwaitaLegacy hicolor; do
            if [[ -f "${ROOTFS_DIR}/usr/share/icons/${theme}/index.theme" ]]; then
                gtk-update-icon-cache -q -t -f "${ROOTFS_DIR}/usr/share/icons/${theme}" 2>/dev/null || true
            fi
        done
    fi
fi

# Libraries of the plugins copied as whole folders.
python3 "${ROOT_DIR}/os-builder/image-libs.py" "${ROOTFS_DIR}" "${EXTRA_DRIVERS}/usr/lib/${TRIPLET}" \
    "${UBUNTU_BASE}/usr/lib/${TRIPLET}" "/usr/lib/${TRIPLET}"

# Dynamic linker cache + host extra-libs layer (/var/lib/favoros/extra-libs):
# Host libraries in /usr/lib/${TRIPLET} always take priority; missing libraries fetched
# through the Ubuntu service container are symlinked into /var/lib/favoros/extra-libs so
# native Linux apps run directly on the main FavorOS host without custom FavorOS repos.
if [[ -x /sbin/ldconfig ]]; then
    mkdir -p "${ROOTFS_DIR}/sbin" "${ROOTFS_DIR}/etc/ld.so.conf.d"
    cp -L /sbin/ldconfig "${ROOTFS_DIR}/sbin/ldconfig"
    chmod 0755 "${ROOTFS_DIR}/sbin/ldconfig"
    cat > "${ROOTFS_DIR}/etc/ld.so.conf" <<EOF
/usr/lib/${TRIPLET}
/lib/${TRIPLET}
/usr/local/lib
include /etc/ld.so.conf.d/*.conf
EOF
    printf '/var/lib/favoros/extra-libs\n' > "${ROOTFS_DIR}/etc/ld.so.conf.d/99-favoros-extra.conf"
    /sbin/ldconfig -X -r "${ROOTFS_DIR}" 2>/dev/null || true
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
# Favor Browser, the default browser (os-builder/browser/, tasks/91).
BROWSER_DIST="${FAVOR_BROWSER_DIST:-${BUILD_DIR}/favor-browser/${ARCH}}"
[[ -x "${BROWSER_DIST}/opt/favor-browser/favor-browser" ]] ||
    { echo "ERROR: no Favor Browser in ${BROWSER_DIST} (os-builder/browser/build.sh)" >&2; exit 1; }
want="$([[ "${ARCH}" == x86_64 ]] && echo X86-64 || echo AArch64)"
LC_ALL=C readelf -h "${BROWSER_DIST}/opt/favor-browser/favor-browser" | grep -q "${want}" ||
    { echo "ERROR: the browser in ${BROWSER_DIST} is not for ${ARCH}" >&2; exit 1; }
echo "  + Favor Browser $(cat "${BROWSER_DIST}/opt/favor-browser/VERSION")"
# Firefox was in earlier images: a kept rootfs loses it.
rm -rf "${ROOTFS_DIR}/opt/favor-browser" "${ROOTFS_DIR}/opt/firefox" "${ROOTFS_DIR}/usr/bin/firefox" \
    "${ROOTFS_DIR}/usr/share/applications/firefox.desktop" "${ROOTFS_DIR}"/usr/share/icons/hicolor/*/apps/firefox.png
cp -a "${BROWSER_DIST}/." "${ROOTFS_DIR}/"
copy_deps "${ROOTFS_DIR}" "${ROOTFS_DIR}/opt/favor-browser/favor-browser"
# NSS loads its modules by name.
for lib in libsoftokn3.so libfreebl3.so libfreeblpriv3.so libnssckbi.so; do
    [[ ! -f "/usr/lib/${TRIPLET}/${lib}" || -e "${ROOTFS_DIR}/usr/lib/${TRIPLET}/${lib}" ]] ||
        cp -L "/usr/lib/${TRIPLET}/${lib}" "${ROOTFS_DIR}/usr/lib/${TRIPLET}/${lib}"
done
# The one place that names the default browser: links, the portal's choice and the dock follow it.
# A person's own choice in ~/.config/mimeapps.list still wins.
cat > "${ROOTFS_DIR}/usr/share/applications/mimeapps.list" <<'MIME'
[Default Applications]
x-scheme-handler/http=favor-browser.desktop
x-scheme-handler/https=favor-browser.desktop
text/html=favor-browser.desktop
application/xhtml+xml=favor-browser.desktop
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
text/vcard=favor-phone.desktop
text/x-vcard=favor-phone.desktop
x-scheme-handler/tel=favor-phone.desktop
x-scheme-handler/sms=favor-messages.desktop
application/x-msdownload=favor-open.desktop
application/x-ms-dos-executable=favor-open.desktop
application/vnd.microsoft.portable-executable=favor-open.desktop
application/x-msi=favor-open.desktop
application/x-ms-shortcut=favor-open.desktop
application/x-bat=favor-open.desktop
application/vnd.appimage=favor-open.desktop
application/x-iso9660-appimage=favor-open.desktop
application/zip=favor-open.desktop
application/x-7z-compressed=favor-open.desktop
application/vnd.rar=favor-open.desktop
application/x-rar=favor-open.desktop
application/x-tar=favor-open.desktop
application/x-compressed-tar=favor-open.desktop
application/x-xz-compressed-tar=favor-open.desktop
application/x-bzip2-compressed-tar=favor-open.desktop
application/x-zstd-compressed-tar=favor-open.desktop
application/gzip=favor-open.desktop
application/x-xz=favor-open.desktop
application/x-bzip2=favor-open.desktop
application/zstd=favor-open.desktop
application/x-cd-image=favor-open.desktop
application/x-iso9660-image=favor-open.desktop
application/x-raw-disk-image=favor-open.desktop
application/vnd.debian.binary-package=favor-pkg.desktop
application/x-deb=favor-pkg.desktop
application/x-rpm=favor-pkg.desktop
application/x-redhat-package-manager=favor-pkg.desktop
MIME
mkdir -p "${ROOTFS_DIR}/etc/xdg"
cp "${ROOTFS_DIR}/usr/share/applications/mimeapps.list" "${ROOTFS_DIR}/etc/xdg/mimeapps.list"
# Index of the links and file types the system's own apps open (mimeinfo.cache).
UDD=$(command -v update-desktop-database || echo "${EXTRA_DRIVERS}/usr/bin/update-desktop-database")
[[ -x "$UDD" ]] && "$UDD" -q "${ROOTFS_DIR}/usr/share/applications" || echo "WARNING: no mimeinfo.cache for /usr/share/applications" >&2

# Linux programs made for PCs: the translator, a folder with its own C library (mounted into boxes).
if [[ "${ARCH}" == aarch64 && -x "${BUILD_DIR}/fex-linux/FEX" ]]; then
    echo "  + translator of Linux programs: $(cat "${BUILD_DIR}/fex-linux/VERSION")"
    mkdir -p "${ROOTFS_DIR}/usr/lib/favoros" "${ROOTFS_DIR}/usr/share/licenses/fex"
    rm -rf "${ROOTFS_DIR}/usr/lib/favoros/x86"
    cp -a "${BUILD_DIR}/fex-linux" "${ROOTFS_DIR}/usr/lib/favoros/x86"
    cp "${BUILD_DIR}/fex-linux/LICENSE" "${ROOTFS_DIR}/usr/share/licenses/fex/LICENSE"
fi
# Components the system cannot work without: a build tree missing one of them (e.g. a new build
# machine without build/win32-runtime) must fail here, not ship an image without them.
missing_parts=()
REQUIRED_PARTS=("opt/wine-stable/bin/wine:Wine (os-builder/fetch-win32-runtime.sh)"
    "opt/favoros/runtime/win-tools/x64/tar.exe:curl.exe and tar.exe (os-builder/build-win-tools.sh)"
    "opt/favoros/runtime/dxvk/FAVOROS-BUILD:DXVK for games of the Xbox app and the Store (os-builder/build-dxvk.sh)")
[[ "${ARCH}" != x86_64 ]] || REQUIRED_PARTS+=("opt/favoros/powershell/pwsh.exe:PowerShell (os-builder/fetch-powershell.sh)")
[[ "${ARCH}" == x86_64 ]] || REQUIRED_PARTS+=("opt/wine-stable/lib/wine/aarch64-windows/xtajit.dll:FEX (os-builder/arm64/build-win32.sh)"
    "usr/lib/favoros/x86/FEX:FEX for Linux programs (os-builder/arm64/build-fex-linux.sh)"
    "usr/lib/favoros/x86/mesa/32/libvulkan_freedreno.so:the Adreno driver for programs of PCs (os-builder/arm64/build-mesa-x86.sh)")
for need in ${REQUIRED_PARTS[@]+"${REQUIRED_PARTS[@]}"} \
    "usr/lib/7zip/7z:7-Zip (os-builder/fetch-extras.sh)" \
    "usr/lib/7zip/Codecs/Rar.so:RAR decoder of 7-Zip (os-builder/fetch-extras.sh)" \
    "usr/lib/${TRIPLET}/gstreamer-1.0:GStreamer (os-builder/fetch-extras.sh)" \
    "usr/lib/favoros/favor-combridge.exe:the driver bridges (os-builder/build-win-bridges.sh)" \
    "usr/share/locale/ru/LC_MESSAGES/gtk40.mo:translations of GTK (os-builder/fetch-extras.sh)" \
    "usr/share/terminfo/x/xterm-256color:terminfo" \
    "etc/bash_completion.d/000_bash_completion_compat.bash:completion on Tab (package bash-completion)" \
    "usr/lib/${TRIPLET}/gconv/CP1251.so:character sets of glibc (libc-gconv-modules-extra)" \
    "usr/lib/${TRIPLET}/libQt6Core.so.6:the Ubuntu desktop layer (os-builder/fetch-ubuntu-desktop-base.sh)" \
    "usr/bin/wl-copy:wl-clipboard (os-builder/fetch-extras.sh)" \
    "usr/lib/sftp-server:files over SSH (os-builder/fetch-drivers.sh, package openssh-sftp-server)" \
    "usr/lib/${TRIPLET}/libnss_mdns4_minimal.so.2:names of the home network (os-builder/fetch-drivers.sh, package libnss-mdns)" \
    "usr/libexec/fprintd:the fingerprint service (os-builder/fetch-extras.sh, package polkitd)" \
    "usr/lib/${TRIPLET}/libfprint-2.so.2:libfprint (os-builder/fetch-extras.sh)" \
    "usr/sbin/ModemManager:mobile networks (package modemmanager)" \
    "usr/share/polkit-1/actions/org.freedesktop.ModemManager1.policy:the permissions of ModemManager" \
    "usr/share/favoros/camera/modnet.onnx:portraits of the camera (os-builder/fetch-camera-models.sh)" \
    "usr/share/favoros/camera/things.onnx:things the camera follows (os-builder/fetch-camera-models.sh)" \
    "usr/bin/whisper-cli:the speech recognizer (os-builder/build-whisper.sh)" \
    "usr/share/favoros/denoise/DeepFilterNet3_onnx.tar.gz:the strongest noise suppression (os-builder/fetch-denoise-model.sh, crate favor-denoise)" \
    "usr/bin/fsapfsmount:the reader of Mac disks (os-builder/build-apfs.sh)" \
    "opt/favor-browser/favor-browser:Favor Browser (os-builder/browser/build.sh)"; do
    [[ -e "${ROOTFS_DIR}/${need%%:*}" ]] || missing_parts+=("${need#*:}")
done
if (( ${#missing_parts[@]} )); then
    echo "ERROR: the image would lack: ${missing_parts[*]}" >&2
    exit 1
fi
# Mesa for Adreno (os-builder/arm64/build-mesa.sh), put in place by favor-init on such machines.
if [[ "${ARCH}" != x86_64 && -d "${BUILD_DIR}/mesa-adreno" ]]; then
    echo "  + Mesa for Adreno"
    mkdir -p "${ROOTFS_DIR}/usr/lib/favoros"
    cp -a "${BUILD_DIR}/mesa-adreno" "${ROOTFS_DIR}/usr/lib/favoros/"
    copy_deps "${ROOTFS_DIR}" "${BUILD_DIR}"/mesa-adreno/*.so* "${BUILD_DIR}"/mesa-adreno/*/*.so
fi
# Boards (os-builder/arm64/devices): firmware, programs and services of each one.
if [[ "${ARCH}" != x86_64 ]]; then
    for d in "${BUILD_DIR}"/devices/*/; do
        [[ -d "$d" ]] || continue
        echo "  + board $(basename "$d")"
        # What the board adds, libraries included, is listed in the image (compare-images.sh).
        (cd "${ROOTFS_DIR}" && find . ! -type d | sort) > "${BUILD_DIR}/before-board"
        cp -a "$d/." "${ROOTFS_DIR}/"
        # Programs and plugins of the board, wherever its packages keep them.
        mapfile -d '' -t BOARD_BINS < <(find "$d" -type f \( -perm /111 -o -name '*.so*' \) -print0)
        copy_deps "${ROOTFS_DIR}" ${BOARD_BINS[@]+"${BOARD_BINS[@]}"}
        # Its sensor service asks polkit, which gives up root for a user of its own.
        if [[ -e "${d}usr/lib/polkit-1/polkitd" ]] && ! grep -q '^polkitd:' "${ROOTFS_DIR}/etc/passwd"; then
            echo 'polkitd:x:101:101:PolicyKit Daemon:/nonexistent:/bin/false' >> "${ROOTFS_DIR}/etc/passwd"
            echo 'polkitd:x:101:' >> "${ROOTFS_DIR}/etc/group"
        fi
        mkdir -p "${ROOTFS_DIR}/usr/share/favoros/boards"
        { (cd "${ROOTFS_DIR}" && find . ! -type d | sort) | comm -13 "${BUILD_DIR}/before-board" -; (cd "$d" && find . ! -type d); } \
            | sed 's#^\./##' | sort -u \
            > "${ROOTFS_DIR}/usr/share/favoros/boards/$(basename "$d").files"
        rm -f "${BUILD_DIR}/before-board"
    done
    python3 "${ROOT_DIR}/os-builder/arm64/ath11k-board.py" --root "${ROOTFS_DIR}"
fi
# Android is a part of the system: it is updated and goes back with it (EROFS, pack-android.sh).
# FAVOR_NO_ANDROID=1: a small image for a test.
if [[ -z "${FAVOR_NO_ANDROID:-}" ]]; then
    ANDROID_SYSTEM="${BUILD_DIR}/android-system/${ARCH/aarch64/arm64}"
    mkdir -p "${ROOTFS_DIR}/usr/share/favoros/android"
    for f in system.img vendor.img; do
        [[ "$(od -An -tx1 -j1024 -N4 "${ANDROID_SYSTEM}/$f" 2>/dev/null | tr -d ' ')" == e2e1f5e0 ]] ||
            { echo "ERROR: no Android in ${ANDROID_SYSTEM} (os-builder/build-android.sh, then pack-android.sh as root)" >&2; exit 1; }
        cp --reflink=auto "${ANDROID_SYSTEM}/$f" "${ROOTFS_DIR}/usr/share/favoros/android/"
    done
    cp "${ANDROID_SYSTEM}/VERSION" "${ROOTFS_DIR}/usr/share/favoros/android/"
fi
# The kernel and initramfs travel inside the image: an update (network or installer) brings them,
# and favor-init copies them onto the EFI partition (and restarts once) when they changed.
[[ -f "${BUILD_DIR}/vmlinuz-favoros" ]] || { echo "ERROR: ${BUILD_DIR}/vmlinuz-favoros is missing (build the kernel first)" >&2; exit 1; }
mkdir -p "${ROOTFS_DIR}/usr/share/favoros/boot"
cp "${BUILD_DIR}/vmlinuz-favoros" "${INITRAMFS_IMG}" "${ROOTFS_DIR}/usr/share/favoros/boot/"
if [[ "${ARCH}" != x86_64 ]]; then "${ROOT_DIR}/os-builder/arm64/phones.sh" "${ROOTFS_DIR}" "${INITRAMFS_DIR}"; fi
# FAVOR_MKSQUASHFS: the build PC's own program when the rest runs under emulation (enter-root.sh).
# xz with the machine code filter: much smaller than zstd (less to download for updates). 256 KiB blocks, not 1 MiB: every cold read of a program or library
# page decompresses a whole block, and 1 MiB blocks made apps start seconds late.
"${FAVOR_MKSQUASHFS:-mksquashfs}" "${ROOTFS_DIR}" "${ROOTFS_SQSH}" -comp xz -Xbcj "${SQUASHFS_BCJ}" -b 256K -noappend -quiet -all-root

echo "[5/5] Creating clean casefold-enabled 4G sparse ext4 Drive C:\\ image (${DRIVE_C_IMG})..."
rm -f "${DRIVE_C_IMG}"
truncate -s 4G "${DRIVE_C_IMG}"
mkfs.ext4 -q -F -L "FavorOS_C" -O casefold "${DRIVE_C_IMG}"

echo
echo "=== FavorOS v0.5 Standalone OS Build Complete ==="
ls -lh "${INITRAMFS_IMG}" "${ROOTFS_SQSH}" "${DRIVE_C_IMG}"
echo "Boot with: ./os-builder/run-qemu.sh"
