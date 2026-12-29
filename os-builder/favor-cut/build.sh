#!/usr/bin/env bash
# Favor Cut: Kdenlive at a pinned version with the look and pages of FavorOS, and its MLT.
#   os-builder/favor-cut/build.sh [fetch|patch|deps|build|test|shots|export]…   default: fetch patch deps build
#   ARCH=amd64|arm64   FAVOR_CUT_DIR=…
# Sources, roots and results stay outside the repository. No root is needed.
#   fetch   sources of the versions in VERSIONS, and the networks in MODELS
#   patch   branch "favor-cut" = the version + overlay/ (our own files) + patches/; engine/ (neural effects)
#   deps    packages for building, into root-<arch> (a copy of the system's root, made by hand)
#           arm64 is built by the tools of root-amd64: both roots are needed
#   build   /opt/favor-cut inside root-<arch>
#   test    the editor's own tests (needs a build with TESTS=ON)
#   shots   pictures of all pages without a window: shots/check, from the clips in media/
#   export  writes the branch back to patches/ and overlay/ (after work in the source tree)
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ARCH="${ARCH:-amd64}"
W="${FAVOR_CUT_DIR:-${HOME}/wili/favor-cut}"
ROOT="${W}/root-amd64" # what the commands run in
PREFIX=/opt/favor-cut
STEPS=("$@"); (( $# )) || STEPS=(fetch patch deps build)
G=(git -C "${W}/src" -c user.name=favoros -c user.email=build@favoros -c core.autocrlf=false)
field() { awk -v n="$1" -v f="$2" '$1==n {print $f}' "${HERE}/VERSIONS"; }

if [[ "$ARCH" == arm64 ]]; then
    SYS="${W}/root-arm64"; L="${SYS}/usr/lib/aarch64-linux-gnu"
    CROSS=(-DCMAKE_TOOLCHAIN_FILE="${HERE}/arm64.cmake")
    ENV=(--setenv FAVOR_SYSROOT "$SYS" --setenv DESTDIR "$SYS" --setenv PKG_CONFIG_SYSROOT_DIR "$SYS"
        --setenv PKG_CONFIG_LIBDIR "${SYS}${PREFIX}/lib/pkgconfig:${L}/pkgconfig:${SYS}/usr/share/pkgconfig")
else
    CROSS=()
    ENV=(--setenv PKG_CONFIG_PATH "${PREFIX}/lib/pkgconfig")
fi

# A command in the build root; only this folder and the video cards are visible in it.
inside() {
    [[ -d "${ROOT}/usr" ]] || { echo "ERROR: no root at ${ROOT}" >&2; exit 1; }
    local dev=() d
    for d in /dev/dri /dev/nvidia*; do [[ -e "$d" ]] && dev+=(--dev-bind "$d" "$d"); done
    bwrap --bind "${ROOT}" / --dev /dev "${dev[@]}" --proc /proc --ro-bind /sys /sys --tmpfs /run --tmpfs /tmp \
        --ro-bind /etc/resolv.conf /etc/resolv.conf --bind "$W" "$W" --ro-bind "$HERE" "$HERE" --unshare-user --uid 0 --gid 0 --unshare-pid \
        --die-with-parent --clearenv --setenv HOME /tmp --setenv LC_ALL C.UTF-8 --setenv DEBIAN_FRONTEND noninteractive \
        --setenv XDG_DATA_DIRS "${PREFIX}/share:/usr/local/share:/usr/share" --setenv XDG_RUNTIME_DIR /tmp \
        "${ENV[@]}" --setenv LD_LIBRARY_PATH "${PREFIX}/lib" \
        --setenv PATH /usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin --chdir "$W" "$@"
}

fetch() {
    mkdir -p "$W"
    local n dir
    for n in kdenlive mlt ncnn fastrpc; do
        dir="${W}/$([[ $n == kdenlive ]] && echo src || echo $n)"
        [[ -d "${dir}/.git" ]] || git clone -q --depth 1 --branch "$(field $n 2)" "$(field $n 4)" "$dir"
        [[ "$(git -C "$dir" rev-list -n1 "$(field $n 2)")" == "$(field $n 3)" ]] || { echo "ERROR: $n is not the pinned commit" >&2; exit 1; }
    done
    local sum url f
    mkdir -p "${W}/weights"
    while read -r n sum url; do
        [[ -n "$n" && "$n" != \#* ]] || continue
        f="${W}/weights/${n}"
        [[ -f "$f" ]] || { curl -fsSL --retry 5 -o "${f}.part" "$url" && mv "${f}.part" "$f"; }
        echo "${sum}  ${f}" | sha256sum -c --quiet || { echo "ERROR: ${n} is not the pinned file" >&2; exit 1; }
    done < "${HERE}/MODELS"
}

# The networks in the form the engine reads. Large ones stay out of the repository: a recipe puts them together from the
# weights of their authors.
models() {
    local to="${W}/engine/models" n tmp
    [[ -f "${to}/motion.bin" && -f "${to}/upscale-fine-clean.bin" && -f "${to}/upscale-fast.bin" && -f "${to}/depth.bin" && -f "${to}/person.bin" && -f "${to}/voice.bin" && -f "${to}/colour.bin" ]] && return
    tmp="${W}/weights/made"; mkdir -p "$tmp" # seen in the build root, which has numpy
    for n in realesr-animevideov3:upscale-fast realesr-general-wdn-x4v3:upscale-fine realesr-general-x4v3:upscale-fine-clean; do
        inside python3 -I "${HERE}/engine/tools/pth.py" "${W}/weights/${n%%:*}.pth" "${tmp}/w.npz" >/dev/null
        inside python3 -I "${HERE}/engine/tools/srvgg2ncnn.py" "${tmp}/w.npz" "${to}/${n##*:}"
    done
    rm -f "${to}/upscale-fine-clean.param" # the shape of upscale-fine
    for n in depth person; do
        inside python3 -I "${HERE}/engine/tools/pth.py" "${W}/weights/${n}.pth" "${tmp}/w.npz" >/dev/null
        inside python3 -I "${HERE}/engine/tools/recipe.py" make "${tmp}/w.npz" "${to}/${n}.recipe" "${to}/${n}.bin"
    done
    inside python3 -I "${HERE}/engine/tools/pth.py" "${W}/weights/colour.pth" "${tmp}/w.npz" >/dev/null
    inside python3 -I "${HERE}/engine/tools/colour.py" "${tmp}/w.npz" "${tmp}/n.npz"
    inside python3 -I "${HERE}/engine/tools/recipe.py" make "${tmp}/n.npz" "${to}/colour.recipe" "${to}/colour.bin"
    inside python3 -I "${HERE}/engine/tools/voice.py" "${W}/weights/voice.tar.gz" "${to}/voice.bin"
    cp "${W}/weights/motion.param" "${W}/weights/motion.bin" "$to/"
    rm -rf "$tmp"
}

patch() {
    [[ -z "$("${G[@]}" status --porcelain)" ]] || { echo "ERROR: ${W}/src has changes; export or drop them" >&2; exit 1; }
    "${G[@]}" checkout -q -B favor-cut "$(field kdenlive 3)"
    cp -r "${HERE}/overlay/." "${W}/src/"
    local p
    for p in "${HERE}"/patches/*.patch; do "${G[@]}" apply --index "$p"; done
    python3 "${HERE}/lang.py" "${W}/src"
    "${G[@]}" add -A
    "${G[@]}" commit -qm "Favor Cut"
    mkdir -p "${W}/engine"; cp -r "${HERE}/engine/." "${W}/engine/"
    git -C "${W}/mlt" checkout -q -f "$(field mlt 3)"
    for p in "${HERE}"/patches/mlt/*.patch; do git -C "${W}/mlt" apply "$p"; done
    git -C "${W}/fastrpc" checkout -q -f "$(field fastrpc 3)"
    for p in "${HERE}"/patches/fastrpc/*.patch; do git -C "${W}/fastrpc" apply "$p"; done
}

deps() {
    if [[ "$ARCH" == arm64 ]]; then inside "${HERE}/arm64-root.sh" "$SYS" "${HERE}/deps.txt"; return; fi
    # What of the list this Ubuntu has; the rest is named.
    inside bash -c 'have=(); for p in "$@"; do
        if apt-cache policy "$p" | grep -q "Candidate: [^(]"; then have+=("$p"); else echo "no package: $p"; fi; done
        apt-get install -y --no-install-recommends "${have[@]}"' _ $(cat "${HERE}/deps.txt")
}

build() {
    models
    inside cmake "${CROSS[@]}" -S ncnn -B "out-${ARCH}/ncnn" -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/opt/ncnn -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
        -DNCNN_VULKAN=ON -DNCNN_SYSTEM_GLSLANG=ON -DNCNN_SHARED_LIB=OFF -DNCNN_BUILD_{TOOLS,EXAMPLES,BENCHMARK,TESTS}=OFF
    inside ninja -C "out-${ARCH}/ncnn" install
    inside cmake "${CROSS[@]}" -S mlt -B "out-${ARCH}/mlt" -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$PREFIX" \
        -DCMAKE_INSTALL_LIBDIR=lib -DCMAKE_INSTALL_RPATH="${PREFIX}/lib" -DMOD_QT6=ON -DMOD_GLAXNIMATE_QT6=OFF -DMOD_DECKLINK=OFF \
        -DMOD_JACKRACK=ON -DMOD_XINE=OFF -DMOD_GDK=OFF -DMOD_SDL1=OFF -DCLANG_FORMAT=OFF -DMOD_OPENCV=OFF
    inside ninja -C "out-${ARCH}/mlt" install
    [[ "$ARCH" != arm64 ]] || fastrpc
    inside cmake "${CROSS[@]}" -S engine -B "out-${ARCH}/engine" -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_PREFIX_PATH="/opt/ncnn;${PREFIX}" \
        -DCMAKE_INSTALL_PREFIX="$PREFIX" -DCMAKE_INSTALL_LIBDIR=lib
    inside ninja -C "out-${ARCH}/engine" install
    inside cmake "${CROSS[@]}" -S src -B "out-${ARCH}/cut" -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$PREFIX" \
        -DCMAKE_PREFIX_PATH="$PREFIX" -DKDE_INSTALL_LIBDIR=lib -DCMAKE_INSTALL_RPATH="${PREFIX}/lib" -DBUILD_TESTING="${TESTS:-OFF}" -DBUILD_QCH=OFF
    inside ninja -C "out-${ARCH}/cut" install
}

# The way to the neural module of a Snapdragon. What the module starts a program with, fastrpc_shell_unsigned_3, has to be
# from the build of its firmware: the device's part of the image carries both in one folder.
fastrpc() {
    [[ -f "${W}/fastrpc/configure" ]] || inside bash -c 'cd fastrpc && autoreconf -fi >/dev/null'
    mkdir -p "${W}/out-arm64/fastrpc"
    inside bash -c 'cd out-arm64/fastrpc && S="--sysroot=$FAVOR_SYSROOT"
        [[ -f Makefile ]] || ../../fastrpc/configure --host=aarch64-linux-gnu --prefix="$1" --with-config-base-dir=/usr/share/hexagon-dsp \
            CC="aarch64-linux-gnu-gcc $S" CXX="aarch64-linux-gnu-g++ $S" CFLAGS="-O2" >/dev/null
        make -s -j"$(nproc)" -C src libcdsprpc.la
        install -D -m 0644 src/.libs/libcdsprpc.so.1.0.0 "$FAVOR_SYSROOT$1/lib/libcdsprpc.so.1"
        install -D -m 0644 ../../fastrpc/LICENSE.txt "$FAVOR_SYSROOT$1/share/doc/favor-cut/fastrpc.txt"' _ "$PREFIX"
}

test() {
    inside engine/test.sh "$PREFIX"
    inside engine/npu/check.sh
    inside env QT_QPA_PLATFORM=offscreen ctest --test-dir "out-${ARCH}/cut" -j8 --timeout 300
}

shots() {
    rm -rf "${W}/home-check"; mkdir -p "${W}/home-check"
    inside env QT_QPA_PLATFORM=offscreen QT_QUICK_BACKEND=software HOME="${W}/home-check" timeout -k 5 240 \
        "${PREFIX}/bin/favor-cut" --no-welcome --screenshots "${W}/shots/check" --screenshots-size "${SIZE:-1920x1080}" "${W}"/media/*.mp4
}

export_() {
    "${G[@]}" add -A
    "${G[@]}" diff --cached --quiet || "${G[@]}" commit -qm "Favor Cut"
    rm -rf "${HERE}/overlay" "${HERE}/patches" "${HERE}/engine"; mkdir -p "${HERE}/overlay/src" "${HERE}/patches/"{mlt,fastrpc}
    cp -r "${W}/engine" "${HERE}/"
    find "${HERE}/engine/models" -type f \( -name 'motion.*' -o -name 'upscale-f*' -o -name 'depth.bin' -o -name 'person.bin' -o -name 'voice.bin' -o -name 'colour.bin' \) -delete
    cp -r "${W}/src/src/favor" "${HERE}/overlay/src/"
    "${G[@]}" diff --binary "$(field kdenlive 3)" -- . ':!src/favor' ':!po' > "${HERE}/patches/0001-favoros.patch"
    local n
    for n in mlt fastrpc; do git -C "${W}/$n" diff > "${HERE}/patches/$n/0001-favoros.patch"; done
}

for s in "${STEPS[@]}"; do
    case "$s" in
        fetch|patch|deps|build|test|shots) "$s" ;;
        export) export_ ;;
        *) echo "unknown step: $s" >&2; exit 2 ;;
    esac
done
