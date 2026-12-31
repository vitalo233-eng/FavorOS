#!/usr/bin/env bash
# The Adreno driver of build-mesa.sh for the translated programs of PCs (favor-box): the same Mesa and
# patches, compiled for x86-64 and x86. Distributions build Mesa for PCs without freedreno.
# Result: build/fex-linux/mesa/{64,32}, a part of the translator's folder (/usr/lib/favoros/x86),
# which is mounted into the boxes. Libraries come from Ubuntu packages, without root.
#   LLVM_MINGW=…/llvm-mingw os-builder/arm64/build-mesa-x86.sh
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${FAVOR_BUILD_DIR:-$(readlink -f "${ROOT_DIR}/build")}"
MAIN="${ROOT_DIR}/os-builder/arm64/build-mesa.sh"
PATCHES="${ROOT_DIR}/os-builder/arm64/mesa-patches"
VER="$(sed -n 's/^VER=//p' "${MAIN}")"; SHA="$(sed -n 's/^SHA=//p' "${MAIN}")"
CL="${LLVM_MINGW:?path to llvm-mingw}/bin"
W="${BUILD_DIR}/mesa-x86"; H="${W}/host"; OUT="${BUILD_DIR}/fex-linux/mesa"
HOME_DIR=/usr/lib/favoros/x86/mesa
STAMP="$(cat "${BASH_SOURCE[0]}" "${PATCHES}"/* <(echo "${VER}") | sha256sum | cut -d' ' -f1)"
[[ "$(cat "${W}/done/.stamp" 2>/dev/null)" == "${STAMP}" ]] || rm -rf "${W}/done"

# $1 architecture, $2 folder, the rest: packages. With all they need, whatever this PC has.
unpack() {
    local arch="$1" to="$2"; shift 2
    [[ "$(cat "${to}/.packages" 2>/dev/null)" == "$*" ]] && return
    rm -rf "${to}"; mkdir -p "${to}/usr/lib" "${to}/usr/lib64" "${W}/debs" "${W}/no-cache/partial"; : > "${W}/no-packages"
    apt-get -o Dir::State::status="${W}/no-packages" -o APT::Architecture="${arch}" -o APT::Architectures::="${arch}" \
        -o Dir::Cache::archives="${W}/no-cache" -o Debug::NoLocking=1 -o Acquire::ForceHash=SHA512 --print-uris -y --no-install-recommends install "$@" | grep "^'" > "${to}/.uris"
    ln -s usr/lib "${to}/lib"; ln -s usr/lib64 "${to}/lib64"
    while read -r uri name _ sum; do
        uri="${uri//\'/}"
        [[ -f "${W}/debs/${name}" ]] || echo "${uri}" "${name}"
    done < "${to}/.uris" | xargs -r -P 8 -L 1 sh -c 'curl -fsSL --retry 3 -o "$0/$2.part" "$1" && mv "$0/$2.part" "$0/$2"' "${W}/debs"
    while read -r _ name _ sum; do
        case "${sum}" in
            SHA256:*) echo "${sum#*:}  ${W}/debs/${name}" | sha256sum -c --quiet ;;
            SHA512:*) echo "${sum#*:}  ${W}/debs/${name}" | sha512sum -c --quiet ;;
            *) echo "ERROR: ${name} has no checksum" >&2; exit 1 ;;
        esac
        dpkg -x "${W}/debs/${name}" "${to}"
    done < "${to}/.uris"
    echo "$*" > "${to}/.packages"
}

GCC="$(LC_ALL=C apt-cache depends g++ | sed -n 's/.*Depends: g++-\([0-9]*\).*/\1/p' | head -1)"
DEV=(libc6-dev "libstdc++-${GCC}-dev" libdrm-dev libwayland-dev libwayland-egl-backend-dev wayland-protocols libx11-dev libx11-xcb-dev
    libxext-dev libxfixes-dev libxrandr-dev libxxf86vm-dev libxshmfence-dev libxcb1-dev libxcb-glx0-dev libxcb-shm0-dev libxcb-dri3-dev
    libxcb-present-dev libxcb-randr0-dev libxcb-sync-dev libxcb-xfixes0-dev libxcb-keysyms1-dev libglvnd-core-dev libglvnd-dev
    libexpat1-dev zlib1g-dev libzstd-dev libudev-dev)
mkdir -p "${W}"
unpack amd64 "${H}" meson ninja-build python3-mako python3-markupsafe python3-yaml python3-packaging glslang-tools libwayland-bin bison flex pkgconf-bin
F="${W}/mesa-${VER}.tar.xz"
[[ -f "$F" ]] || curl -fsSL -o "$F" "https://archive.mesa3d.org/mesa-${VER}.tar.xz"
echo "${SHA}  $F" | sha256sum -c --quiet
if [[ ! -d "${W}/done" ]]; then
    rm -rf "${W}/src"; mkdir -p "${W}/src"
    tar -xf "$F" -C "${W}/src" --strip-components=1
    while read -r p; do patch -d "${W}/src" -p1 -s < "${PATCHES}/$p"; done < "${PATCHES}/series"
fi

build() {
    local bits="$1" arch="$2" triple="$3" cpu="$4" sys="${W}/root-$1" b="${W}/out-$1"
    unpack "${arch}" "${sys}" "${DEV[@]}"
    local lib="${sys}/usr/lib/${triple}"
    local cc="'--target=${triple}', '--sysroot=${sys}', '--no-default-config', '--gcc-install-dir=${sys}/usr/lib/gcc/$5/${GCC}'"
    local ld="${cc}, '-fuse-ld=lld', '--rtlib=libgcc', '--unwindlib=libgcc', '-static-libgcc', '-Wl,-rpath-link,${lib}', '-Wl,-rpath,\$ORIGIN'"
    rm -rf "${b}" "${W}/inst-${bits}"
    cat > "${W}/cross-${bits}.ini" <<EOF
[binaries]
c = '${CL}/clang'
cpp = '${CL}/clang++'
ar = '${CL}/llvm-ar'
strip = '${CL}/llvm-strip'
pkg-config = 'pkg-config'
[built-in options]
c_args = [${cc}, ${6}]
cpp_args = [${cc}, ${6}, '-stdlib=libstdc++']
c_link_args = [${ld}]
cpp_link_args = [${ld}, '-stdlib=libstdc++', '-static-libstdc++']
[properties]
sys_root = '${sys}'
pkg_config_libdir = '${lib}/pkgconfig:${sys}/usr/share/pkgconfig'
needs_exe_wrapper = true
[host_machine]
system = 'linux'
cpu_family = '${cpu}'
cpu = '${cpu}'
endian = 'little'
EOF
    # virgl and softpipe: the same libraries can be tried in a virtual machine.
    PATH="${W}/bin:${H}/usr/bin:${PATH}" PYTHONPATH="${H}/usr/lib/python3/dist-packages" meson setup "${b}" "${W}/src" --cross-file "${W}/cross-${bits}.ini" \
        --prefix="${HOME_DIR}" --libdir="${bits}" --datadir=share -Dgbm-backends-path="${HOME_DIR}/${bits}/gbm" \
        --buildtype=release --wrap-mode=nofallback -Dglvnd=enabled -Dplatforms=x11,wayland -Dgallium-drivers=freedreno,zink,virgl,softpipe \
        -Dvulkan-drivers=freedreno -Dvulkan-layers= -Dfreedreno-kmds=msm -Dllvm=disabled -Dgallium-va=disabled -Dgallium-rusticl=false \
        -Dvideo-codecs=all -Dvalgrind=disabled -Dlibunwind=disabled -Dlmsensors=disabled -Dbuild-tests=false -Dtools= -Ddisplay-info=disabled
    PATH="${W}/bin:${H}/usr/bin:${PATH}" PYTHONPATH="${H}/usr/lib/python3/dist-packages" ninja -C "${b}" ${CARGO_BUILD_JOBS:+-j "${CARGO_BUILD_JOBS}"}
    PATH="${W}/bin:${H}/usr/bin:${PATH}" PYTHONPATH="${H}/usr/lib/python3/dist-packages" DESTDIR="${W}/inst-${bits}" meson install -C "${b}" --no-rebuild > "${W}/install-${bits}.log"
    local i="${W}/inst-${bits}${HOME_DIR}/${bits}" d="${W}/done/${bits}"
    mkdir -p "${d}/gbm" "${d}/dri"
    cp -L "${i}"/libgallium-*.so "${i}/libvulkan_freedreno.so" "${i}/libEGL_mesa.so.0" "${i}/libGLX_mesa.so.0" "${i}/libgbm.so.1" "${d}/"
    cp -L "${i}/gbm/dri_gbm.so" "${d}/gbm/"
    cp -L "${i}/dri/libdril_dri.so" "${d}/dri/"
    find "${d}" -name '*.so*' -exec "${CL}/llvm-strip" --strip-unneeded {} +
}
mkdir -p "${W}/bin"; ln -sf "${H}/usr/bin/pkgconf" "${W}/bin/pkg-config"
[[ -d "${W}/done" ]] || {
    build 64 amd64 x86_64-linux-gnu x86_64 x86_64-linux-gnu "'-march=x86-64'"
    build 32 i386 i386-linux-gnu x86 i686-linux-gnu "'-march=i686', '-msse2', '-mfpmath=sse', '-mstackrealign'"
    echo "${STAMP}" > "${W}/done/.stamp"
}
mkdir -p "${BUILD_DIR}/fex-linux"; rm -rf "${OUT}"; cp -a "${W}/done" "${OUT}"
du -sh "${OUT}"; ls -R "${OUT}"
