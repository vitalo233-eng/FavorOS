#!/usr/bin/env bash
# FavorOS kernel for arm64: one Image with every supported board's device tree and drivers.
# Base: Linux from kernel.org, the version of the PC kernel, then os-builder/kernel-patches
# (kernel-patches/sm*: chips and boards it does not have) and the same FavorOS options as on
# x86_64. A board adds devices/NAME/{kernel.config,*.dts}.
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUILD_DIR="${ROOT_DIR}/build"
. "${ROOT_DIR}/os-builder/lib.sh"
KERNEL_VERSION="${KERNEL_VERSION:-7.3.8}"
KERNEL_SHA256="${KERNEL_SHA256:-92e118f37ec9971bb20f91144cc5907fac4af7899f60109681ce2462e0e22eec}"
TARBALL="${KERNEL_TARBALL:-${BUILD_DIR}/linux-${KERNEL_VERSION}.tar.xz}"
SRC_DIR="${KERNEL_SRC:-${BUILD_DIR}/linux-arm64}"
OUT="${BUILD_DIR}/linux-arm64-out"
MOD_STAGE="${BUILD_DIR}/kernel-modules"
export ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu-

# The sources hold names that differ only in case (xt_ECN.h, xt_ecn.h).
case_dir "${SRC_DIR}" "${OUT}"
# In this order: a later chip changes files that an earlier one has changed. sm-last: for every
# chip, on top of what the patches of the chips add.
PATCHES=("${ROOT_DIR}"/os-builder/kernel-patches/{,sm/,sm8450/,sm8850/,sm8750/,sm8650/,sm-last/}*.patch)
# The sources are unpacked again when the version or a patch changes; only files that come out
# different are touched, so the build goes on from where it was.
STAMP="$({ echo "${KERNEL_VERSION} ${KERNEL_SHA256}"; cat "${PATCHES[@]}"; } | sha256sum | cut -d' ' -f1)"
if [[ "$(cat "${SRC_DIR}/.favor-patches" 2>/dev/null)" != "${STAMP}" ]]; then
    if [[ -n "$(ls -A "${SRC_DIR}")" && "$(make -s -C "${SRC_DIR}" kernelversion 2>/dev/null)" != "${KERNEL_VERSION}" ]]; then
        echo "${SRC_DIR} holds other kernel sources than ${KERNEL_VERSION}" >&2; exit 1
    fi
    [[ -f "${TARBALL}" ]] || curl -fL --progress-bar -o "${TARBALL}" \
        "https://cdn.kernel.org/pub/linux/kernel/v${KERNEL_VERSION%%.*}.x/linux-${KERNEL_VERSION}.tar.xz"
    echo "${KERNEL_SHA256}  ${TARBALL}" | sha256sum -c --quiet
    empty_case_dir "${SRC_DIR}.new"
    tar -xf "${TARBALL}" -C "${SRC_DIR}.new" --strip-components=1
    for p in "${PATCHES[@]}"; do
        echo "  + ${p#"${ROOT_DIR}"/os-builder/kernel-patches/}"
        patch -d "${SRC_DIR}.new" -p1 -s -f --no-backup-if-mismatch < "$p"
    done
    rm -f "${SRC_DIR}/.favor-patches"
    rsync -rlpc --delete "${SRC_DIR}.new/" "${SRC_DIR}/"
    rm -rf "${SRC_DIR}.new"
    echo "${STAMP}" > "${SRC_DIR}/.favor-patches"
fi
cd "${SRC_DIR}"
DTS=arch/arm64/boot/dts/qcom
for f in "${ROOT_DIR}"/os-builder/arm64/devices/*/*.dts; do
    n="$(basename "$f" .dts)"
    cmp -s "$f" "${DTS}/${n}.dts" || cp "$f" "${DTS}/"
    grep -q " ${n}.dtb$" "${DTS}/Makefile" || printf 'dtb-$(CONFIG_ARCH_QCOM)\t+= %s.dtb\n' "$n" >> "${DTS}/Makefile"
done
mkdir -p "${OUT}"
make -s O="${OUT}" defconfig
# What the devices share, boards, then FavorOS (x86-only options do not exist here and are
# dropped by olddefconfig), then what differs on arm64.
BOARDS=("${ROOT_DIR}"/os-builder/arm64/devices/*/kernel.config)
scripts/kconfig/merge_config.sh -m -O "${OUT}" "${OUT}/.config" \
    "${ROOT_DIR}/os-builder/config/favor-kernel-arm64-devices.fragment" "${BOARDS[@]}" \
    "${ROOT_DIR}/os-builder/config/favor-kernel.fragment" \
    "${ROOT_DIR}/os-builder/config/favor-kernel-arm64.fragment" > "${OUT}/merge.log"
scripts/config --file "${OUT}/.config" --set-str LOCALVERSION -favoros --disable LOCALVERSION_AUTO --disable WERROR
make -s O="${OUT}" LOCALVERSION= olddefconfig
# A board's option that did not make it (a driver renamed, a dependency missing).
while IFS= read -r l; do
    grep -qxF "$l" "${OUT}/.config" || { echo "kernel option of a board is not in effect: $l" >&2; exit 1; }
done < <(grep -hE '^CONFIG_' "${ROOT_DIR}"/os-builder/arm64/devices/*/kernel.config)
# What Android cannot do without: a renamed or dropped option must not go unnoticed.
for o in ANDROID_BINDER_IPC ANDROID_BINDERFS SECURITY_SELINUX MEMCG PSI CGROUP_BPF NET_CLS_BPF NF_TABLES VETH DMABUF_HEAPS_SYSTEM \
         INET_UDP_DIAG INET_DIAG_DESTROY IPV6_ROUTER_PREF IPV6_MULTIPLE_TABLES DUMMY TUN; do
    grep -qE "^CONFIG_${o}=[ym]" "${OUT}/.config" || { echo "kernel option ${o} is off" >&2; exit 1; }
done
make O="${OUT}" LOCALVERSION= -j"$(nproc)" Image dtbs modules
REL="$(make -s O="${OUT}" LOCALVERSION= kernelrelease)"
cp "${OUT}/arch/arm64/boot/Image" "${BUILD_DIR}/vmlinuz-favoros"

mkdir -p "${BUILD_DIR}/modules"
for m in binfmt_pe favor_nt; do
    make -C "${ROOT_DIR}/kernel/${m}" KDIR="${OUT}" clean all
    cp "${ROOT_DIR}/kernel/${m}/${m}.ko" "${BUILD_DIR}/modules/"
done
empty_case_dir "${MOD_STAGE}"  # xt_TCPMSS.ko and xt_tcpmss.ko are two modules
make -s O="${OUT}" LOCALVERSION= INSTALL_MOD_PATH="${MOD_STAGE}" INSTALL_MOD_STRIP=1 modules_install
depmod -b "${MOD_STAGE}" "${REL}"
rm -rf "${BUILD_DIR}/dtb"; mkdir -p "${BUILD_DIR}/dtb"
for f in "${ROOT_DIR}"/os-builder/arm64/devices/*/*.dts; do cp "${OUT}/${DTS}/$(basename "$f" .dts).dtb" "${BUILD_DIR}/dtb/"; done
# The trees that come with a kernel patch.
for d in "${ROOT_DIR}"/os-builder/arm64/devices/*/; do cp "${OUT}/${DTS}"/*-"$(basename "$d")"*.dtb "${BUILD_DIR}/dtb/" 2>/dev/null || true; done
echo "${REL}" > "${BUILD_DIR}/kernel-release"
echo "arm64 kernel ${REL}:"; ls -lh "${BUILD_DIR}/vmlinuz-favoros" "${BUILD_DIR}/dtb" "${BUILD_DIR}/modules"
