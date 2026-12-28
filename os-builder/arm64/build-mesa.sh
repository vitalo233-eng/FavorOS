#!/usr/bin/env bash
# Mesa for Adreno: freedreno + Turnip with the fixes for Snapdragon 8 Elite (mesa-patches/, from
# https://github.com/yzddmr6/xiaomipad-8pro-mainline, MIT), cross-compiled on the x86_64 PC.
# Result: build/mesa-adreno, a directory of libraries. favor-init puts them over the
# distribution's Mesa only on machines with an Adreno GPU.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
SYS="${ARM64_ROOT:-${BUILD_DIR}/arm64-root}"
VER=26.2.6
SHA=b9436b3e1a8be76fbd4823dc884f90596ab7c6ac5e1867a305e66ffccfb31a92
PATCHES="${ROOT_DIR}/os-builder/arm64/mesa-patches"
W="${BUILD_DIR}/mesa"; OUT="${BUILD_DIR}/mesa-adreno"; H="${BUILD_DIR}/mesa-host"
L="${SYS}/usr/lib/aarch64-linux-gnu"
STAMP="$(cat "${BASH_SOURCE[0]}" "${PATCHES}"/* | sha256sum | cut -d' ' -f1)"
[[ "$(cat "${OUT}/.stamp" 2>/dev/null)" == "${STAMP}" ]] && { echo "Mesa for Adreno is up to date"; exit 0; }

# Build tools that the PC lacks, unpacked without root.
if [[ ! -x "${H}/usr/bin/ninja" ]]; then
    mkdir -p "${H}/debs"
    (cd "${H}/debs" && apt-get download meson ninja-build python3-mako python3-markupsafe glslang-tools && for d in *.deb; do dpkg -x "$d" "${H}"; done)
fi
export PATH="${H}/usr/bin:${PATH}" PYTHONPATH="${H}/usr/lib/python3/dist-packages"

mkdir -p "${W}"
F="${W}/mesa-${VER}.tar.xz"
[[ -f "$F" ]] || curl -fsSL -o "$F" "https://archive.mesa3d.org/mesa-${VER}.tar.xz"
echo "${SHA}  $F" | sha256sum -c --quiet
rm -rf "${W}/mesa-${VER}" "${W}/out" "${W}/inst"
tar -xf "$F" -C "${W}"
while read -r p; do patch -d "${W}/mesa-${VER}" -p1 -s < "${PATCHES}/$p"; done < "${PATCHES}/series"

cat > "${W}/cross.ini" <<EOF
[binaries]
c = 'aarch64-linux-gnu-gcc'
cpp = 'aarch64-linux-gnu-g++'
ar = 'aarch64-linux-gnu-gcc-ar'
strip = 'aarch64-linux-gnu-strip'
pkg-config = 'pkg-config'
[built-in options]
c_args = ['--sysroot=${SYS}']
cpp_args = ['--sysroot=${SYS}']
c_link_args = ['--sysroot=${SYS}', '-L${L}', '-Wl,-rpath-link,${L}']
cpp_link_args = ['--sysroot=${SYS}', '-L${L}', '-Wl,-rpath-link,${L}']
[properties]
sys_root = '${SYS}'
pkg_config_libdir = '${L}/pkgconfig:${SYS}/usr/share/pkgconfig'
[host_machine]
system = 'linux'
cpu_family = 'aarch64'
cpu = 'armv8-a'
endian = 'little'
EOF
# virgl and softpipe: the same libraries can be tried in a virtual machine.
meson setup "${W}/out" "${W}/mesa-${VER}" --cross-file "${W}/cross.ini" --prefix=/usr --libdir=lib/aarch64-linux-gnu \
    --buildtype=release --wrap-mode=nofallback -Dglvnd=enabled -Dplatforms=x11,wayland -Dgallium-drivers=freedreno,zink,virgl,softpipe \
    -Dvulkan-drivers=freedreno -Dvulkan-layers= -Dfreedreno-kmds=msm -Dllvm=disabled -Dgallium-va=disabled -Dgallium-rusticl=false \
    -Dvideo-codecs=all -Dvalgrind=disabled -Dlibunwind=disabled -Dlmsensors=disabled -Dbuild-tests=false -Dtools=
ninja -C "${W}/out" ${CARGO_BUILD_JOBS:+-j "${CARGO_BUILD_JOBS}"}
DESTDIR="${W}/inst" meson install -C "${W}/out" --no-rebuild > "${W}/install.log"

I="${W}/inst/usr/lib/aarch64-linux-gnu"
rm -rf "${OUT}"; mkdir -p "${OUT}/gbm" "${OUT}/dri"
cp -L "${I}"/libgallium-*.so "${I}/libvulkan_freedreno.so" "${I}/libEGL_mesa.so.0" "${I}/libGLX_mesa.so.0" "${I}/libgbm.so.1" "${OUT}/"
cp -L "${I}/gbm/dri_gbm.so" "${OUT}/gbm/"
cp -L "${I}/dri/libdril_dri.so" "${OUT}/dri/"
find "${OUT}" -name '*.so*' -exec aarch64-linux-gnu-strip --strip-unneeded {} +
echo "${STAMP}" > "${OUT}/.stamp"
du -sh "${OUT}"; ls -R "${OUT}"
