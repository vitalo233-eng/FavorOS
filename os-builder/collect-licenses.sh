#!/usr/bin/env bash
# Puts the licence of every component shipped in the image into /usr/share/licenses:
#   favoros/            FavorOS itself (GPL-3.0-or-later; kernel modules GPL-2.0)
#   <package>/copyright Debian/Ubuntu packages the image takes files from (host system, Wine
#                       runtime and extra-drivers trees): found per file with dpkg -S
#   rust/<crate>-<ver>/ licence files of every Rust crate compiled into FavorOS
#   INDEX.tsv           component <TAB> licence <TAB> where the text is
# Usage: collect-licenses.sh <rootfs> <repo-root> <build-dir>
set -uo pipefail
ROOTFS="$1"; ROOT="$2"; BUILD="$3"
OUT="${ROOTFS}/usr/share/licenses"
rm -rf "$OUT"; mkdir -p "$OUT/favoros" "$OUT/rust"
INDEX="$OUT/INDEX.tsv"
printf '# component\tlicence\tfile\n' > "$INDEX"

cp "$ROOT/LICENSE" "$OUT/favoros/LICENSE"
cp "$ROOT/LICENSE-KERNEL" "$OUT/favoros/LICENSE-KERNEL"
printf 'FavorOS\tGPL-3.0-or-later\tfavoros/LICENSE\n' >> "$INDEX"
printf 'FavorOS kernel modules\tGPL-2.0\tfavoros/LICENSE-KERNEL\n' >> "$INDEX"

# --- Packages: which package each shipped file came from -------------------------------
declare -A PKGS=()
mapfile -t files < <(cd "$ROOTFS" && find bin sbin lib lib64 usr etc -xdev \( -type f -o -type l \) \
    -not -path 'usr/share/licenses/*' -not -path 'usr/share/favoros/*' 2>/dev/null | sed 's#^#/#')
for ((i = 0; i < ${#files[@]}; i += 400)); do
    while IFS= read -r line; do
        pkg="${line%%: *}"
        for p in ${pkg//,/ }; do PKGS["${p%%:*}"]=1; done
    done < <(dpkg -S "${files[@]:i:400}" 2>/dev/null | grep -v '^diversion')
done
# Files at merged-/usr paths (/bin, /lib in the image, /usr/bin, /usr/lib in dpkg) and links.
missing=()
for f in "${files[@]}"; do
    case "$f" in /bin/*|/sbin/*|/lib/*|/lib64/*) missing+=("/usr$f") ;; esac
done
for ((i = 0; i < ${#missing[@]}; i += 400)); do
    while IFS= read -r line; do
        pkg="${line%%: *}"
        for p in ${pkg//,/ }; do PKGS["${p%%:*}"]=1; done
    done < <(dpkg -S "${missing[@]:i:400}" 2>/dev/null | grep -v '^diversion')
done
for tool in busybox; do
    real=$(readlink -f "$(command -v "$tool")" 2>/dev/null) || continue
    p=$(dpkg -S "$real" 2>/dev/null | head -1 | cut -d: -f1) && [[ -n "$p" ]] && PKGS["$p"]=1
done
# The kernel (shipped in the ISO next to the image): Linux is GPL-2.0 with the syscall note.
kpkg=$(dpkg -S "/boot/vmlinuz-$(uname -r)" 2>/dev/null | head -1 | cut -d: -f1)
[[ -n "$kpkg" ]] && PKGS["$kpkg"]=1
# Packages unpacked into the build trees (Wine runtime, extra drivers, codecs, fonts…).
for tree in "$BUILD/win32-runtime" "$BUILD/extra-drivers"; do
    [[ -d "$tree/usr/share/doc" ]] || continue
    for d in "$tree"/usr/share/doc/*/; do PKGS["$(basename "$d")"]=1; done
done

found=0
for p in "${!PKGS[@]}"; do
    src=""
    for base in /usr/share/doc "$BUILD/win32-runtime/usr/share/doc" "$BUILD/extra-drivers/usr/share/doc"; do
        [[ -f "$base/$p/copyright" ]] && { src="$base/$p/copyright"; break; }
    done
    [[ -n "$src" ]] || continue
    mkdir -p "$OUT/$p"
    cp -L "$src" "$OUT/$p/copyright"
    lic=$(grep -m1 -E '^License: ' "$src" | sed 's/^License: //')
    printf '%s\t%s\t%s/copyright\n' "$p" "${lic:-see file}" "$p" >> "$INDEX"
    found=$((found + 1))
done

# --- Rust crates -------------------------------------------------------------------------
crates=0
REG=$(ls -d "$HOME"/.cargo/registry/src/*/ 2>/dev/null | head -1)
if [[ -n "$REG" && -f "$ROOT/Cargo.lock" ]]; then
    while IFS=$'\t' read -r name ver; do
        dir="$REG$name-$ver"
        [[ -d "$dir" ]] || continue
        lic=$(grep -m1 -E '^license *=' "$dir/Cargo.toml" | sed -E 's/^license *= *"(.*)"/\1/')
        dest="$OUT/rust/$name-$ver"
        mkdir -p "$dest"
        cp -L "$dir"/LICENSE* "$dir"/LICENCE* "$dir"/COPYING* "$dir"/NOTICE* "$dest/" 2>/dev/null
        # Crates that only name their licence: ship the standard text.
        if [[ -z "$(ls -A "$dest")" ]]; then
            for id in MIT Apache-2.0 BSD-3-Clause BSD-2-Clause Zlib ISC MPL-2.0 Unlicense BSL-1.0; do
                [[ "$lic" == *"$id"* && -f "/usr/share/common-licenses/$id" ]] && cp "/usr/share/common-licenses/$id" "$dest/$id"
            done
            [[ "$lic" == *MIT* && -z "$(ls -A "$dest")" ]] && printf 'MIT License — see the crate %s %s\n' "$name" "$ver" > "$dest/LICENSE-MIT"
        fi
        printf 'rust: %s %s\t%s\trust/%s-%s/\n' "$name" "$ver" "${lic:-see files}" "$name" "$ver" >> "$INDEX"
        crates=$((crates + 1))
    done < <(awk '/^\[\[package\]\]/{n="";v="";s=""} /^name = /{n=$3} /^version = /{v=$3} /^source = "registry/{gsub(/"/,"",n); gsub(/"/,"",v); print n "\t" v}' "$ROOT/Cargo.lock")
fi

sort -o "$INDEX" "$INDEX"
cat > "$OUT/README" <<EOF
FavorOS is free software: GNU General Public License, version 3 or (at your option) any later
version (favoros/LICENSE). FavorOS kernel modules: GNU GPL version 2 (favoros/LICENSE-KERNEL).

This directory holds the licence of every component of this image: ${found} system packages
(<package>/copyright) and ${crates} Rust libraries (rust/). INDEX.tsv lists them all.
Source code: https://github.com/vitalo233-eng/FavorOS; sources of the system packages are
available from the Ubuntu archive (https://packages.ubuntu.com) under the same names.
EOF
echo "  + Licences: FavorOS, ${found} packages, ${crates} Rust crates -> /usr/share/licenses"
