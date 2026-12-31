#!/usr/bin/env bash
# Vulkan drivers of Mesa for the Android image (the tree itself builds only the software renderer and
# Adreno). Result: ${AOSP_DIR}/vendor/favor/mesa with an Android.bp; `build-android.sh` picks it up.
#
# Usage: os-builder/build-android-mesa.sh [x86_64|arm64]
#   AOSP_DIR  synced AOSP tree        MESA_WORK  work folder (default ~/wili/mesadroid)
#   NDK_URL   Android NDK archive
#   MESA_REV  commit of Mesa for Turnip (Adreno): the one of the Android tree lags behind and is
#             8 % slower on an Adreno 840; the other drivers stay with the tree and its patches.
#             mesa-turnip-patches/ goes on top; the system's Mesa has the same in arm64/mesa-patches/
# Ubuntu host. Packages are unpacked into the work folder, nothing is installed.
set -euo pipefail
unset -f grep find 2>/dev/null || true

ARCH="${1:-x86_64}"
AOSP_DIR="${AOSP_DIR:-$HOME/wili/aosp-favor/src}"
W="${MESA_WORK:-$HOME/wili/mesadroid}"
NDK_URL="${NDK_URL:-https://dl.google.com/android/repository/android-ndk-r29-linux.zip}"
SRC="${AOSP_DIR}/external/mesa3d"
MESA_GIT="${MESA_GIT:-https://gitlab.freedesktop.org/mesa/mesa.git}"
MESA_REV="${MESA_REV:-58359c2840f33668cfa6b007a87f7e31a9552930}"
TURNIP_PATCHES="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/mesa-turnip-patches"
R="$W/root"
mkdir -p "$W/debs" "$R"

if [[ ! -x "$R/usr/bin/meson" ]]; then
    # apt lists only what the host lacks; the last names are often there already without their headers.
    pkgs="$(apt-get install --no-install-recommends -s meson python3-mako glslang-tools spirv-tools \
        spirv-tools-dev spirv-headers libllvmspirvlib-21-dev llvm-21-dev libclang-21-dev libclc-21-dev clang-21 \
        | awk '/^Inst/{print $2}')"
    # shellcheck disable=SC2086
    (cd "$W/debs" && apt-get download ${pkgs})
    for d in "$W"/debs/*.deb; do dpkg-deb -x "$d" "$R" || true; done
fi
if ! ls -d "$W"/ndk/android-ndk-* >/dev/null 2>&1; then
    curl -fL -o "$W/ndk.zip" "${NDK_URL}"
    mkdir -p "$W/ndk"
    unzip -q "$W/ndk.zip" -d "$W/ndk"
fi
N="$(ls -d "$W"/ndk/android-ndk-*)/toolchains/llvm/prebuilt/linux-x86_64"

L64="$R/usr/lib/x86_64-linux-gnu"
export PATH="$R/usr/bin:$R/usr/lib/llvm-21/bin:/usr/bin:/bin"
export LD_LIBRARY_PATH="$L64:$R/usr/lib/llvm-21/lib" PYTHONPATH="$R/usr/lib/python3/dist-packages"

rm -rf "$W/src"
mkdir "$W/src"
git -C "$SRC" archive HEAD | tar x -C "$W/src"
# The patches of the tree (android/patches/10-external-mesa3d.patch) are not commits.
git -C "$SRC" diff HEAD | patch -s -p1 -d "$W/src"
TURNIP="$MESA_REV $(cat "$TURNIP_PATCHES"/*.patch | sha256sum | cut -d' ' -f1)"
if [[ "$ARCH" == arm64 && "$(cat "$W/src-turnip.rev" 2>/dev/null)" != "$TURNIP" ]]; then
    rm -rf "$W/src-turnip" "$W/src-turnip.rev"
    git init -q "$W/src-turnip"
    git -C "$W/src-turnip" fetch -q --depth 1 "$MESA_GIT" "$MESA_REV"
    git -C "$W/src-turnip" checkout -q FETCH_HEAD
    for p in "$TURNIP_PATCHES"/*.patch; do patch -s -p1 -d "$W/src-turnip" < "$p"; done
    echo "$TURNIP" > "$W/src-turnip.rev"
fi
cd "$W/src"

cat > "$W/native.txt" <<X
[binaries]
llvm-config = '$R/usr/lib/llvm-21/bin/llvm-config'
c = '/usr/bin/gcc'
cpp = '/usr/bin/g++'
[built-in options]
c_args = ['-I/usr/include/libdrm', '-I$R/usr/include']
cpp_args = ['-I/usr/include/libdrm', '-I$R/usr/include']
cpp_link_args = ['-L$L64', '-L$R/usr/lib/llvm-21/lib', '-Wl,-rpath-link,$L64']
X

export MESON_PACKAGE_CACHE_DIR="$W/packagecache"
mkdir -p "$MESON_PACKAGE_CACHE_DIR"
off="-Dgallium-drivers= -Dopengl=false -Dgles1=disabled -Dgles2=disabled -Degl=disabled -Dglx=disabled -Dgbm=disabled -Dzstd=disabled"

# The compiler of Mesa's own shaders, for the host.
if [[ ! -x "$W/host/bin/mesa_clc" ]]; then
    rm -rf "$W/b-host"
    # shellcheck disable=SC2086
    PKG_CONFIG_PATH="$L64/pkgconfig:$R/usr/lib/pkgconfig:$R/usr/share/pkgconfig" PKG_CONFIG_SYSROOT_DIR="$R" \
        meson setup "$W/b-host" --native-file "$W/native.txt" --prefix "$W/host" -Dbuildtype=release $off \
        -Dvulkan-drivers= -Dplatforms= -Dllvm=enabled -Dshared-llvm=enabled -Dvalgrind=disabled -Dlibunwind=disabled \
        -Dmesa-clc=enabled -Dinstall-mesa-clc=true -Dprecomp-compiler=enabled -Dinstall-precomp-compiler=true
    ninja -C "$W/b-host" install
fi
export PATH="$W/host/bin:$PATH"

build() { # android-arch triple cpu drivers [source]
    local a="$1" t="$2" cpu="$3" drivers="$4" src="${5:-$W/src}"
    cat > "$W/cross-$a.txt" <<X
[binaries]
c = ['$N/bin/${t}35-clang']
cpp = ['$N/bin/${t}35-clang++', '-static-libstdc++']
ar = '$N/bin/llvm-ar'
strip = '$N/bin/llvm-strip'
pkg-config = '/bin/false'
[host_machine]
system = 'android'
cpu_family = '$cpu'
cpu = '$cpu'
endian = 'little'
X
    cd "$src"
    rm -rf "$W/b-$a"
    # shellcheck disable=SC2086
    meson setup "$W/b-$a" --cross-file "$W/cross-$a.txt" --native-file "$W/native.txt" --prefix /vendor $off \
        -Dbuildtype=release -Dplatforms=android -Dplatform-sdk-version=35 -Dandroid-stub=true -Dandroid-strict=false \
        -Dandroid-libbacktrace=disabled -Dandroid-libperfetto=disabled -Dvulkan-drivers="$drivers" -Dllvm=disabled \
        -Dmesa-clc=system -Dprecomp-compiler=system -Dzlib=enabled -Dshader-cache=enabled -Dvideo-codecs= \
        -Dcpp_rtti=false -Dcpp_args=-Wno-c++11-narrowing -Dallow-fallback-for=libdrm --wrap-mode=default --libdir=lib64 --force-fallback-for=libdrm
    ninja -C "$W/b-$a"
    local d="${AOSP_DIR}/vendor/favor/mesa/$a" f n
    mkdir -p "$d"
    while read -r f; do
        n="$(basename "$f" .so)"
        "$N/bin/llvm-strip" -o "$d/vulkan.${n#libvulkan_}.so" "$f"
    done < <(find "$W/b-$a/src" -name 'libvulkan_*.so')
}

case "$ARCH" in
    x86_64)
        build x86_64 x86_64-linux-android x86_64 intel,intel_hasvk,amd,virtio
        build x86 i686-linux-android x86 intel,intel_hasvk,amd,virtio
        ;;
    arm64)
        for d in "virtio $W/src" "freedreno $W/src-turnip"; do
            # shellcheck disable=SC2086
            build arm64 aarch64-linux-android aarch64 $d
            # shellcheck disable=SC2086
            build arm armv7a-linux-androideabi arm $d
        done
        ;;
    *) echo "ERROR: unsupported ARCH '$ARCH' (expected x86_64 or arm64)" >&2; exit 1 ;;
esac

/usr/bin/python3 - "${AOSP_DIR}/vendor/favor/mesa" <<'P'
import os, sys
root = sys.argv[1]
names = {}
for a in ("x86_64", "x86", "arm64", "arm"):
    if os.path.isdir(f"{root}/{a}"):
        for f in sorted(os.listdir(f"{root}/{a}")):
            if f.endswith(".so"):
                names.setdefault(f[:-3], []).append(a)
extra = {"vulkan.intel": ["libexpat"], "vulkan.intel_hasvk": ["libexpat"], "vulkan.radeon": ["libdrm_amdgpu"]}
out = "// Generated by os-builder/build-android-mesa.sh\n"
for name, archs in names.items():
    libs = ["libdrm", "libhardware", "liblog", "libnativewindow", "libsync", "libz"] + extra.get(name, [])
    out += f"""
// Preferred to the module of the same name in external/mesa3d.
cc_prebuilt_library_shared {{
    name: "{name}",
    prefer: true,
    vendor: true,
    enabled: false,
    compile_multilib: "both",
    relative_install_path: "hw",
    strip: {{ none: true }},
    check_elf_files: false,
    shared_libs: [{", ".join(f'"{l}"' for l in libs)}],
    arch: {{
""" + "".join(f'        {a}: {{ enabled: true, srcs: ["{a}/{name}.so"] }},\n' for a in archs) + "    },\n}\n"
open(f"{root}/Android.bp", "w").write(out)
P
ls -la "${AOSP_DIR}"/vendor/favor/mesa/*/
