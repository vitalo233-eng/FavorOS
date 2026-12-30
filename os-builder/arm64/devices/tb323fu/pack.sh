#!/usr/bin/env bash
# Lenovo Legion Y700 Gen 5 (TB323FU): what the common arm64 image needs besides → build/devices/tb323fu
# (a root tree), and what its boot_a is made of → build/phones/tb323fu.
#   TB323FU_FIRMWARE  a folder with lib/firmware as read from a tablet: ath12k/WCN7860, qca, novatek,
#                     qcom/gen80200_*, qcom/kaanapali/lenovo/baldur/*.mbn|*.jsn, aw882xx_acf.bin;
#                     and sensors/{dsp/adsp,sensors/config,sensors/sns_reg.conf}: what the sensor
#                     processor asks for, without the calibration of a tablet
# The firmware belongs to Lenovo, Qualcomm and others: it is not in git. Images and updates on our
# own server carry it; a GitHub release refuses such an image (usr/share/favoros/not-redistributable).
set -euo pipefail
: "${TB323FU_FIRMWARE:?}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${HERE}/../../../.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
SYS="${ARM64_ROOT:-${BUILD_DIR}/arm64-root}"
DEV="${ROOT_DIR}/os-builder/devices/tb323fu"
OUT="${BUILD_DIR}/devices/tb323fu"
mkdir -p "${BUILD_DIR}/devices"
rm -rf "${OUT:?}"
mkdir -p "${OUT}"/{etc/tb323fu,etc/udev/rules.d,lib/firmware/qcom/kaanapali,usr/sbin,usr/libexec/tb323fu} \
         "${OUT}"/usr/share/{alsa/ucm2,pipewire/pipewire.conf.d,wireplumber/wireplumber.conf.d,libcamera,polkit-1/rules.d}

# Programs from Ubuntu the common image has no use for: sensors, speaker protection, cameras, the
# switches of the USB-C ports (tb323fu-usb-port calls gpiodetect and gpioset). The last three are libraries of the sensor service on the tablet's own volume: nothing in the image
# is linked against them, so they have to be named.
for pkg in iio-sensor-proxy polkitd hexagonrpcd qrtr-tools swh-plugins alsa-utils libcamera-ipa libspa-0.2-libcamera gpiod \
           libqmi-glib5 libqrtr-glib0 libmbim-glib4; do
    list="${SYS}/var/lib/dpkg/info/${pkg}.list"
    [[ -f "$list" ]] || list="${SYS}/var/lib/dpkg/info/${pkg}:arm64.list"
    [[ -f "$list" ]] || { echo "ERROR: ${pkg} is not in the arm64 root (run make-root.sh again)" >&2; exit 1; }
    while IFS= read -r f; do
        case "$f" in */systemd/*|/usr/share/doc/*|/usr/share/man/*|/usr/share/lintian/*|/usr/share/locale/*) continue ;; esac
        # Directories come with their files.
        if [[ -L "${SYS}$f" || -f "${SYS}$f" ]]; then (cd "${SYS}" && cp -a --parents ".$f" "${OUT}/"); fi
    done < "$list"
done

cp -a "${DEV}/alsa/ucm2/." "${OUT}/usr/share/alsa/ucm2/"
cp -a "${DEV}/pipewire/pipewire.conf.d/." "${OUT}/usr/share/pipewire/pipewire.conf.d/"
cp -a "${DEV}/wireplumber/wireplumber.conf.d/." "${OUT}/usr/share/wireplumber/wireplumber.conf.d/"
cp -a "${DEV}/libcamera/." "${OUT}/usr/share/libcamera/"
cp -a "${DEV}/udev/." "${OUT}/etc/udev/rules.d/"
cp -a "${DEV}/etc/tb323fu/." "${OUT}/etc/tb323fu/"
install -m 0755 "${DEV}"/libexec/* "${OUT}/usr/libexec/tb323fu/"
install -m 0755 "${DEV}/android/back-to-android" "${OUT}/usr/sbin/back-to-android"
mkdir -p "${OUT}/usr/share/doc/tb323fu"
cp -r "${DEV}/NOTICE" "${DEV}/LICENSES" "${OUT}/usr/share/doc/tb323fu/"
# The tablet's own firmware: the processors of the chip, Wi-Fi, Bluetooth, the screen's touch, the GPU,
# the speakers. The sound topology is free software (firmware/audio, NOTICE).
cp -a "${TB323FU_FIRMWARE}/lib/firmware/." "${OUT}/lib/firmware/"
# The Xiaomi Pad 8 Pro has the same Wi-Fi chip with firmware of its own under the same names: this one
# lies apart, and only this tablet looks there first.
mkdir -p "${OUT}/lib/firmware/tb323fu" "${OUT}/usr/libexec/tb323fu"
mv "${OUT}/lib/firmware/ath12k" "${OUT}/lib/firmware/tb323fu/"
install -m 0644 "${HERE}/10-tb323fu-wlan.rules" "${OUT}/etc/udev/rules.d/"
install -m 0755 "${HERE}/wlan-firmware" "${OUT}/usr/libexec/tb323fu/"
find "${OUT}/lib/firmware" \( -name '*.orig' -o -name 'regulatory.db*' \) -delete  # the image has the rules of the air
# Sensors: settings their processor asks for (favor-init, sensor_hub.rs). Its calibration comes from
# `persist` of each tablet. They are served by the program of the Pad 8 Pro: this processor, too,
# stops when it cannot write to its registry.
S="${OUT}/usr/share/favoros/sensors/lenovo,baldur"
mkdir -p "$S/sensors"
cp "${HERE}/sensors/hub" "$S/"; cp -r "${HERE}/sensors/socinfo" "$S/"
[[ ! -e "${TB323FU_FIRMWARE}/sensors/sensors/registry" ]] || { echo "ERROR: ${TB323FU_FIRMWARE}/sensors has the calibration of one tablet" >&2; exit 1; }
cp -r "${TB323FU_FIRMWARE}/sensors/dsp" "$S/"
cp -r "${TB323FU_FIRMWARE}/sensors/sensors/config" "${TB323FU_FIRMWARE}/sensors/sensors/sns_reg.conf" "$S/sensors/"
# The device tree asks for the GPU's one in Lenovo/, for the rest in lenovo/.
K="${OUT}/lib/firmware/qcom/kaanapali"
if ! ls "$K" | grep -qx Lenovo; then
    mkdir -p "$K/Lenovo/baldur"
    ls "$K" | grep -qx Lenovo || { echo "ERROR: ${OUT} does not tell Lenovo from lenovo (a case-insensitive folder)" >&2; exit 1; }
    ln -s ../../lenovo/baldur/gen80200_zap.mbn "$K/Lenovo/baldur/gen80200_zap.mbn"
fi
install -m 0644 "${DEV}/firmware/audio/LENOVO-TB323FU-tplg.bin" "${OUT}/lib/firmware/qcom/kaanapali/"
for f in qcom/kaanapali/lenovo/baldur/adsp.mbn qcom/kaanapali/lenovo/baldur/cdsp.mbn tb323fu/ath12k/WCN7860/hw2.0/amss.bin \
         qcom/gen80200_sqe.fw qcom/kaanapali/Lenovo/baldur/gen80200_zap.mbn novatek/novatek_ts_fw.bin; do
    [[ -f "${OUT}/lib/firmware/$f" ]] || { echo "ERROR: ${TB323FU_FIRMWARE} has no lib/firmware/$f" >&2; exit 1; }
done
# What the neural module starts programs with, from the tablet's own dsp partition.
"${HERE}/../../npu-shell.py" --may-lack --proven "${HERE}/npu-shell.sha256" "${TB323FU_FIRMWARE}/npu/fastrpc_shell_unsigned_3" "$K/lenovo/baldur/cdsp.mbn" "$K/lenovo/baldur"
mkdir -p "${OUT}/usr/share/favoros"
find "${OUT}/lib/firmware" -type f -exec chmod 0644 {} +
echo "lib/firmware: Lenovo Legion Y700 Gen 5" > "${OUT}/usr/share/favoros/not-redistributable"
install -m 0644 "${HERE}/50-favor-sensors.rules" "${OUT}/usr/share/polkit-1/rules.d/"
aarch64-linux-gnu-gcc -O2 -Wall -Wextra -o "${OUT}/usr/libexec/tb323fu/keyhold" "${DEV}/src/keyhold.c"

# Which partitions may hold a system, and where the choice between them is kept (favor-sys, systems.rs).
install -Dm 0644 "${HERE}/systems.json" "${OUT}/usr/share/favoros/boot/boards/tb323fu/systems.json"

# boot_a with Favor Boot is made by ../../phones.sh (favor-boot-image.py) from what is left here in
# build/phones/tb323fu: the kernel linked for this tablet by boot-kernel.sh and its firmware for Favor Boot.
# One kernel that does not reach its own initial system cannot be taken back without a PC, so only a kernel
# that has started on a tablet goes to everyone: its checksum is written into kernel.sha256 by hand, after
# that start. systems.json goes into the same folder there.
KERNEL="${TB323FU_KERNEL:-${BUILD_DIR}/boards/tb323fu/Image.gz}"
PHONE="${BUILD_DIR}/phones/tb323fu"
rm -rf "${PHONE:?}"
if [[ -s "${HERE}/kernel.sha256" ]]; then
    [[ -f "${KERNEL}" ]] || { echo "ERROR: ${KERNEL} is missing (the kernel of kernel.sha256)" >&2; exit 1; }
    (cd "$(dirname "${KERNEL}")" && sha256sum -c --quiet <(sed "s|  .*|  $(basename "${KERNEL}")|" "${HERE}/kernel.sha256")) \
        || { echo "ERROR: ${KERNEL} is not the kernel of kernel.sha256" >&2; exit 1; }
    # Its modules are those of the image: it was linked from the common kernel of this configuration.
    (cd "${BUILD_DIR}/linux-arm64-out" && sha256sum -c --quiet "${HERE}/kernel.common-config.sha256") \
        || { echo "ERROR: the common kernel is not the one the TB323FU kernel was linked from (boot-kernel.sh)" >&2; exit 1; }
    mkdir -p "${PHONE}"
    cp "${KERNEL}" "${PHONE}/Image.gz"
    # Favor Boot is of one device: there the Wi-Fi firmware lies where the driver looks.
    mkdir -p "${PHONE}/firmware/lib/firmware"
    cp -a "${OUT}/lib/firmware/tb323fu/ath12k" "${PHONE}/firmware/lib/firmware/"
else
    echo "  ! no kernel has been started on a TB323FU yet: the tablets keep theirs"
fi
