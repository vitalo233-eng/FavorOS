#!/usr/bin/env bash
# Stages the NVIDIA driver from NVIDIA's own package into build/extra-drivers, in the layout
# build-image.sh and fetch-and-build-kernel.sh read (the distribution's packages lag behind):
#   usr/src/nvidia-<version>        open kernel module sources
#   lib/firmware/nvidia/<version>   GSP firmware
#   usr/lib/x86_64-linux-gnu        libraries with their soname links, nvidia/wine
#   usr/lib/i386-linux-gnu         32-bit OpenGL/EGL/Vulkan part, for the boxes (Steam, older games)
#   usr/bin/nvidia-smi, usr/share   ICD and platform descriptions, application profiles
set -euo pipefail

NV_VERSION="${FAVOR_NVIDIA_VERSION:-620.85.02}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${FAVOR_BUILD_DIR:-${ROOT_DIR}/build}"
STAGE="${FAVOR_NVIDIA_STAGE:-${BUILD_DIR}/extra-drivers}"
CACHE="${BUILD_DIR}/nvidia"
RUN="NVIDIA-Linux-x86_64-${NV_VERSION}.run"
URL="https://download.nvidia.com/XFree86/Linux-x86_64/${NV_VERSION}"

mkdir -p "${CACHE}"
if [[ ! -f "${CACHE}/${RUN}" ]]; then
    echo "  + ${RUN}"
    curl -fL --retry 3 "${URL}/${RUN}" -o "${CACHE}/${RUN}.part"
    mv "${CACHE}/${RUN}.part" "${CACHE}/${RUN}"
fi
(cd "${CACHE}" && curl -fsSL "${URL}/${RUN}.sha256sum" | sha256sum -c - >/dev/null) \
    || { echo "ERROR: ${RUN} does not match NVIDIA's checksum" >&2; exit 1; }

X="${CACHE}/x-${NV_VERSION}"
if [[ ! -d "${X}/kernel-open" ]]; then
    rm -rf "${X}"
    sh "${CACHE}/${RUN}" --extract-only --target "${X}" >/dev/null
fi

LIB="${STAGE}/usr/lib/x86_64-linux-gnu"
mkdir -p "${LIB}/nvidia/wine" "${STAGE}/usr/bin" "${STAGE}/usr/src" "${STAGE}/lib/firmware/nvidia" \
    "${STAGE}/usr/share/vulkan/icd.d" "${STAGE}/usr/share/vulkan/implicit_layer.d" \
    "${STAGE}/usr/share/glvnd/egl_vendor.d" "${STAGE}/usr/share/egl/egl_external_platform.d" \
    "${STAGE}/usr/share/nvidia"

# No second driver version next to this one: its libraries would shadow or mismatch.
find "${LIB}" -maxdepth 1 \( -name 'lib*nvidia*.so*' -o -name 'libnv*.so*' -o -name 'libcuda*.so*' \) \
    ! -name 'libnvidia-egl-*' -delete
rm -rf "${STAGE}"/usr/src/nvidia-* "${STAGE}"/lib/firmware/nvidia/[0-9]* "${STAGE}"/usr/lib/firmware/nvidia/[0-9]*

# The libraries of this version, without the X server and the vendor-neutral dispatch ones
# (those come from the distribution).
for f in "${X}"/lib*.so.*; do
    n="$(basename "$f")"
    case "$n" in
        libEGL.so.*|libGL.so.*|libGLESv1_CM.so.*|libGLESv2.so.*|libGLX.so.*|libGLdispatch.so.*|libOpenGL.so.*|libOpenCL.so.*) continue ;;
        libglxserver_nvidia*|libnvidia-gtk*|libnvidia-wayland-client*|libvdpau_nvidia*) continue ;;
        libnvidia-egl-*) [[ -e "${LIB}/${n}" ]] && continue ;;
    esac
    install -m 0644 "$f" "${LIB}/${n}"
done
# libfoo.so.<soname> links, as the packages ship them.
/sbin/ldconfig -n "${LIB}"
ln -sfn "libnvidia-allocator.so.${NV_VERSION}" "${LIB}/libnvidia-allocator.so.1"
for dev in libcuda libnvidia-ml libnvidia-nvvm libnvidia-ptxjitcompiler; do
    target="$(cd "${LIB}" && ls ${dev}.so.[0-9] 2>/dev/null | head -n1 || true)"
    [[ -n "${target}" ]] && ln -sfn "${target}" "${LIB}/${dev}.so"
done
[[ -e "${LIB}/libnvidia-nvvm70.so.4" ]] && ln -sfn libnvidia-nvvm70.so.4 "${LIB}/libnvidia-nvvm70.so"

# 32-bit graphics only (no CUDA/OpenCL/encode): FavorOS itself has no 32-bit programs, favor-box
# passes these into the boxes, where Steam and 32-bit games draw with them.
LIB32="${STAGE}/usr/lib/i386-linux-gnu"
rm -rf "${LIB32}"
mkdir -p "${LIB32}"
for f in "${X}"/32/lib*.so.*; do
    n="$(basename "$f")"
    case "$n" in
        libGLX_nvidia.so.*|libEGL_nvidia.so.*|libGLESv1_CM_nvidia.so.*|libGLESv2_nvidia.so.*) ;;
        libnvidia-glcore.so.*|libnvidia-eglcore.so.*|libnvidia-glsi.so.*|libnvidia-tls.so.*) ;;
        libnvidia-glvkspirv.so.*|libnvidia-gpucomp.so.*|libnvidia-allocator.so.*|libnvidia-ml.so.*) ;;
        libnvidia-egl-*) ;;
        *) continue ;;
    esac
    install -m 0644 "$f" "${LIB32}/${n}"
done
/sbin/ldconfig -n "${LIB32}"
ln -sfn "libnvidia-allocator.so.${NV_VERSION}" "${LIB32}/libnvidia-allocator.so.1"
[[ -e "${LIB32}/libGLX_nvidia.so.0" ]] || { echo "ERROR: no 32-bit libGLX_nvidia in ${RUN}" >&2; exit 1; }

for d in nvngx.dll _nvngx.dll nvngx_update.exe; do
    [[ -f "${X}/${d}" ]] && install -m 0755 "${X}/${d}" "${LIB}/nvidia/wine/${d}"
done
if [[ -d "${X}/ngx-builtins" ]]; then
    rm -rf "${LIB}/nvidia/wine/ngx-builtins"
    cp -a "${X}/ngx-builtins" "${LIB}/nvidia/wine/ngx-builtins"
fi

install -m 0755 "${X}/nvidia-smi" "${STAGE}/usr/bin/nvidia-smi"
install -m 0644 "${X}/nvidia_icd.json" "${STAGE}/usr/share/vulkan/icd.d/nvidia_icd.json"
install -m 0644 "${X}/nvidia_layers.json" "${STAGE}/usr/share/vulkan/implicit_layer.d/nvidia_layers.json"
install -m 0644 "${X}/10_nvidia.json" "${STAGE}/usr/share/glvnd/egl_vendor.d/10_nvidia.json"
for j in "${X}"/[0-9][0-9]_nvidia_*.json; do
    install -m 0644 "$j" "${STAGE}/usr/share/egl/egl_external_platform.d/$(basename "$j")"
done
rm -f "${STAGE}"/usr/share/nvidia/nvidia-application-profiles-*
install -m 0644 "${X}"/nvidia-application-profiles-"${NV_VERSION}"-* "${STAGE}/usr/share/nvidia/"

cp -a "${X}/kernel-open" "${STAGE}/usr/src/nvidia-${NV_VERSION}"
mkdir -p "${STAGE}/lib/firmware/nvidia/${NV_VERSION}"
install -m 0644 "${X}"/firmware/*.bin "${STAGE}/lib/firmware/nvidia/${NV_VERSION}/"

echo "NVIDIA ${NV_VERSION} staged in ${STAGE}"
