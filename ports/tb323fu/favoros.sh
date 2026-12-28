# SPDX-License-Identifier: MIT
# Distribution module for tb323fu-linux/tools/install/install.sh:
# Installs the unified FavorOS ARM64 image (`build/favor-rootfs.sqsh`) directly onto
# the tablet's `tb323fu-favoros` partition — same `favor-init`, `favor-comp`, and apps as PC!
#
# Usage:
#   1. Build unified FavorOS ARM64 once:
#        ./os-builder/arm64/build.sh
#   2. Install to Lenovo Legion Y700 Gen 5 via tb323fu-linux guided installer:
#        DISTRO=/path/to/FavorOS/ports/tb323fu/favoros.sh /path/to/tb323fu-linux/tools/install/install.sh

DISTRO_TITLE="FavorOS ARM64 (Unified)"
DISTRO_STATUS=experimental
DISTRO_MINUTES="3-5 min (unpacks unified FavorOS ARM64)"
DISTRO_USER=user

_favoros_port_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
_favoros_repo_dir="$(cd "$_favoros_port_dir/../.." && pwd)"

distro_host_packages() { echo squashfs-tools; }

distro_about() {
	cat <<EOF2
ports/tb323fu/build-rootfs.sh unpacks the unified FavorOS ARM64 image (favor-init PID 1,
favor-comp Wayland desktop, all FavorOS apps, favor-droid Android 17, and built-in TB323FU
hardware support including PipeWire LADSPA speaker protection & emergency key) and injects
the firmware extracted from your tablet plus your boot_b hash.
EOF2
}

# FavorOS uses favor-init (not systemd), so no systemd growroot unit is injected.
distro_growroot() { :; }

# FavorOS manages user accounts through its own settings/first-boot setup.
distro_set_password() { :; }
distro_chpasswd() { :; }

distro_build() { # MNT USER
	local sqsh="${FAVOROS_SQSH:-$_favoros_repo_dir/build/favor-rootfs.sqsh}"
	run_builder "$_favoros_port_dir/build-rootfs.sh" "$1" \
		ROOT_PARTLABEL="$ROOT_PARTLABEL" \
		DEV_USER="$2" \
		DEV_ACCESS="$DEV_ACCESS" \
		FIRMWARE_FROM="$FW" \
		CONFIG_FROM="$WORK/config" \
		FAVOROS_REPO="$_favoros_repo_dir" \
		FAVOROS_SQSH="$sqsh"
}
