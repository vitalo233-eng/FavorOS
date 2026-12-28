#!/usr/bin/env bash
# The kernel of the PC. That of the arm64 devices: os-builder/arm64/build-kernel.sh.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
. "${ROOT_DIR}/os-builder/lib.sh"
KERNEL_VERSION="${KERNEL_VERSION:-7.3.8}"
KERNEL_MAJOR="${KERNEL_VERSION%%.*}"
TARBALL="linux-${KERNEL_VERSION}.tar.xz"
URL="https://cdn.kernel.org/pub/linux/kernel/v${KERNEL_MAJOR}.x/${TARBALL}"
SRC_DIR="${BUILD_DIR}/linux-${KERNEL_VERSION}"
OUT_KERNEL="${BUILD_DIR}/vmlinuz-favoros"

mkdir -p "${BUILD_DIR}"

if [[ ! -f "${BUILD_DIR}/${TARBALL}" ]]; then
    echo "[1/4] Downloading latest stable Linux ${KERNEL_VERSION} from kernel.org..."
    curl -fL --progress-bar "${URL}" -o "${BUILD_DIR}/${TARBALL}"
fi

if [[ ! -d "${SRC_DIR}" ]]; then
    echo "[2/4] Extracting ${TARBALL}..."
    # xt_TCPMSS.c and xt_tcpmss.c are two files: the tree inherits it from the folder it is unpacked in.
    KSRC_TMP="$(mktemp -d "${BUILD_DIR}/ksrc.XXXXXX")"
    case_dir "${KSRC_TMP}"
    tar -xf "${BUILD_DIR}/${TARBALL}" -C "${KSRC_TMP}"
    mv "${KSRC_TMP}"/linux-* "${BUILD_DIR}/"
    rmdir "${KSRC_TMP}"
fi

echo "[3/4] Configuring and compiling FavorOS kernel ${KERNEL_VERSION} (NTSYNC + casefold + DRM/KMS + VirtIO + 1000Hz)..."
cd "${SRC_DIR}"
# FavorOS kernel patches (os-builder/kernel-patches/*.patch, applied once, in name order).
for p in "${ROOT_DIR}"/os-builder/kernel-patches/*.patch; do
    [[ -f "$p" ]] || continue
    if patch -p1 -R --dry-run -s -f < "$p" >/dev/null 2>&1; then
        echo "  = $(basename "$p") (already applied)"
    else
        echo "  + $(basename "$p")"
        patch -p1 -s -f < "$p"
    fi
done
if [[ ! -f .config ]]; then
    make x86_64_defconfig
fi
scripts/kconfig/merge_config.sh -m .config "${ROOT_DIR}/os-builder/config/favor-kernel.fragment" \
    "${ROOT_DIR}/os-builder/config/favor-kernel-pc.fragment"
scripts/config --disable WERROR
make olddefconfig
make -j"$(nproc)" KCFLAGS="-Wno-unterminated-string-initialization" bzImage modules

cp arch/x86/boot/bzImage "${OUT_KERNEL}"

echo "[4/4] Building FavorOS native kernel modules (binfmt_pe.ko + favor_nt.ko) against FavorOS kernel..."
mkdir -p "${BUILD_DIR}/modules"
make -C "${ROOT_DIR}/kernel/binfmt_pe" KDIR="${SRC_DIR}" clean all
cp "${ROOT_DIR}/kernel/binfmt_pe/binfmt_pe.ko" "${BUILD_DIR}/modules/"
make -C "${ROOT_DIR}/kernel/favor_nt" KDIR="${SRC_DIR}" clean all
cp "${ROOT_DIR}/kernel/favor_nt/favor_nt.ko" "${BUILD_DIR}/modules/"

echo "[5/5] Installing stripped kernel modules + NVIDIA 620-open + depmod..."
MOD_STAGE="${BUILD_DIR}/kernel-modules"
empty_case_dir "${MOD_STAGE}"
make -C "${SRC_DIR}" INSTALL_MOD_PATH="${MOD_STAGE}" INSTALL_MOD_STRIP=1 modules_install

NV_SRC_DIR="$(ls -d "${BUILD_DIR}/extra-drivers/usr/src/nvidia-"* 2>/dev/null | head -n 1 || true)"
if [[ -n "${NV_SRC_DIR}" && -d "${NV_SRC_DIR}" ]]; then
    echo "  + Compiling official NVIDIA open kernel modules from ${NV_SRC_DIR}..."
    NV_WORK="${BUILD_DIR}/nvidia-open-build"
    rm -rf "${NV_WORK}"
    cp -a "${NV_SRC_DIR}" "${NV_WORK}"
    make -C "${NV_WORK}" -j"$(nproc)" \
        SYSSRC="${SRC_DIR}" \
        SYSOUT="${SRC_DIR}" \
        IGNORE_CC_MISMATCH=1 \
        modules
    mkdir -p "${MOD_STAGE}/lib/modules/${KERNEL_VERSION}/extra/nvidia"
    for ko in "${NV_WORK}"/*.ko; do
        [[ -f "$ko" ]] || continue
        strip --strip-debug "$ko" || true
        cp "$ko" "${MOD_STAGE}/lib/modules/${KERNEL_VERSION}/extra/nvidia/"
    done
fi
depmod -b "${MOD_STAGE}" "${KERNEL_VERSION}"

echo "Built standalone FavorOS kernel + native modules + NVIDIA open:"
ls -lh "${OUT_KERNEL}" "${BUILD_DIR}/modules/"*.ko "${MOD_STAGE}/lib/modules/${KERNEL_VERSION}/extra/nvidia/"*.ko 2>/dev/null || true
