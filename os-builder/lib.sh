# Shared by the image scripts (source it).

# The system has names that differ only in case (terminfo x/ and X/, xt_tcpmss.ko and xt_TCPMSS.ko),
# and SquashFS tells them apart. A home folder of FavorOS ignores case and passes that on to new
# folders: there the two become one, and programs do not find the one that lost its name. Case
# folding can be switched off only while a folder is empty.
# Checked by what the folder does, not by its flag: that holds for any file system and under qemu.
folds_case() { # DIR
    local probe r=1
    probe="$(mktemp -d "$1/.case-XXXXXX")" || { echo "ERROR: cannot write to $1" >&2; exit 1; }
    : > "${probe}/name"
    [[ -e "${probe}/NAME" ]] && r=0
    rm -rf "${probe}"
    return "$r"
}
require_case() { # DIR…
    local d
    for d in "$@"; do
        [[ -d "$d" ]] || continue
        folds_case "$d" || continue
        echo "ERROR: $d ignores the case of names: files of the system would replace one another." >&2
        echo "       Case folding goes off only in an empty folder: remove it and run its script again" >&2
        echo "       (by hand: rm -rf '$d'; mkdir '$d'; chattr -F '$d')." >&2
        exit 1
    done
}
case_dir() { # DIR…: makes them where they are missing and has them tell x from X; stops if one does not
    local d
    for d in "$@"; do
        mkdir -p "$d"
        ! folds_case "$d" || chattr -F "$d" 2>/dev/null || true
        require_case "$d"
    done
}
empty_case_dir() { # DIR…
    local d
    for d in "$@"; do
        [[ ! -e "$d" ]] || rm -rf "${d:?}"
        case_dir "$d"
    done
}

# Adds what DEST does not have yet, keeping what it has. Not `cp -an`: that of the Rust coreutils
# stops at the first file already there, without an error, and the rest never arrives.
merge_new() { # SRC DEST [tar options of the packing side, e.g. --exclude=…]
    local src="$1" dest="$2"
    shift 2
    [[ -d "${src}" ]] || return 0
    mkdir -p "${dest}"
    tar -C "${src}" "$@" -cf - . | tar -C "${dest}" --skip-old-files --no-same-owner -xpf -
}

# cp for what the image can do without: it goes on, and says what was not copied.
copy_some() { # like cp
    cp "$@" 2>&1 | sed 's/^/  ! /' >&2 || true
}

# The same for a folder of libraries. The image often has libfoo.so.1 as a file (copy_deps) where a
# package has a link to libfoo.so.1.2.3: that file would come a second time, used by nothing.
merge_new_libs() { # SRC DEST [tar options]
    local src="$1" dest="$2" link skip
    shift 2
    [[ -d "${src}" ]] || return 0
    skip="$(mktemp)"
    for link in "${src}"/*.so.*; do
        [[ -L "${link}" && -f "${dest}/${link##*/}" && ! -L "${dest}/${link##*/}" ]] || continue
        printf './%s\n' "$(readlink "${link}")"
    done > "${skip}"
    merge_new "${src}" "${dest}" --no-wildcards --anchored --exclude-from="${skip}" "$@"
    rm -f "${skip}"
}

# Packages of the root the image for ARCH is built in, one a line (packages.txt).
root_packages() { # amd64|arm64
    sed 's/#.*//' "$(dirname "${BASH_SOURCE[0]}")/packages.txt" \
        | awk -v arch="[$1]" '$1 ~ /^\[/ { if ($1 != arch) next; $1 = "" } { for (i = 1; i <= NF; i++) if ($i != "") print $i }'
}

# Unpacks exactly the packages named: a download folder also keeps what an earlier list had.
unpack_debs() { # FOLDER DEST PACKAGE…
    local folder="$1" dest="$2" p deb
    shift 2
    for p in "$@"; do
        deb="$(find "${folder}" -maxdepth 1 -name "${p}_*.deb" | sort -V | tail -1)"
        [[ -n "${deb}" ]] || { echo "  ! no package ${p} in ${folder}" >&2; continue; }
        dpkg-deb -x "${deb}" "${dest}"
    done
}
