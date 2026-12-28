#!/usr/bin/env bash
set -euo pipefail
# The Ubuntu, Fedora and Arch boxes for the installation media: made by favor-box itself, then packed.
#   os-builder/build-boxes.sh        (as root on a running FavorOS; about 2 GB of downloads)
# Result: build/extras/favor-boxes-<arch>.sqsh, put on the media by build-iso.sh.
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${ROOT_DIR}/build/extras"
OUT="${OUT_DIR}/favor-boxes-$(uname -m).sqsh"
WORK="${ROOT_DIR}/build/extras-work"
FAVOR_BOX="${FAVOR_BOX:-${ROOT_DIR}/target/release/favor-box}"
[[ $EUID == 0 ]] || { echo "ERROR: root is needed: the files in the boxes belong to many users" >&2; exit 1; }
[[ -x "$FAVOR_BOX" ]] || { echo "ERROR: no ${FAVOR_BOX}: cargo build --release -p favor-box" >&2; exit 1; }

rm -rf "${WORK:?}"
mkdir -p "$WORK/boxes" "$OUT_DIR"
export FAVOR_ROOT="$WORK" LC_ALL=C
for b in ubuntu fedora arch; do
    echo "== $b"
    # No folder of the person who builds: a box sees the home folder of the session.
    env -u SUDO_USER HOME=/root "$FAVOR_BOX" create "$b"
    r="$WORK/boxes/$b/rootfs"
    [[ -f "$r/etc/os-release" && -f "$WORK/boxes/$b/.desktop-base-v1" && ! -e "$WORK/boxes/$b/.partial" ]] \
        || { echo "ERROR: $b is not complete" >&2; exit 1; }
    # Nothing of this computer goes along: addresses, identity, keys, logs, downloads.
    : > "$r/etc/resolv.conf"
    : > "$r/etc/machine-id"
    rm -f "$r/var/lib/dbus/machine-id" "$r/etc/hostid" "$r"/etc/ssh/ssh_host_*
    rm -rf "$r/etc/pacman.d/gnupg" "$r/root/.cache" "$r/root/.gnupg"
    for d in var/cache/apt/archives var/cache/pacman/pkg var/cache/libdnf5 var/cache/dnf var/log tmp var/tmp; do
        [[ -d "$r/$d" ]] && find "$r/$d" -xdev -type f -delete
    done
done
rm -rf "${WORK:?}/boxes/bin" "${WORK:?}/boxes/bin-first"
rm -f "$WORK"/boxes/.*.lock
echo "== packing"
(cd "$WORK" && mksquashfs boxes "$OUT.tmp" -keep-as-directory -comp xz -b 1M -noappend -quiet -no-progress)
mv "$OUT.tmp" "$OUT"
rm -rf "${WORK:?}"
[[ -n "${SUDO_UID:-}" ]] && chown "$SUDO_UID" "$OUT"
chmod 644 "$OUT"
ls -lh "$OUT"
