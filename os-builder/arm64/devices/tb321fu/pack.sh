#!/usr/bin/env bash
# Lenovo Legion Y700 Gen 3 (TB321FU): what the common arm64 image needs besides → build/devices/tb321fu
# (a root tree), and what its boot_a is made of → build/phones/tb321fu.
#   TB321FU_FIRMWARE  the unpacked firmware-lenovo-tb321fu (https://github.com/enij90/firmware-lenovo-tb321fu):
#                     usr/lib/firmware and usr/share/qcom/sm8650/Lenovo/tb321fu (sensors, no calibration)
#   TB321FU_GPU       a folder with qcom/gen70900_sqe.fw and qcom/gmu_gen70900.bin, unpacked
#                     (Ubuntu's linux-firmware-qualcomm-graphics)
# The firmware belongs to Lenovo, Qualcomm and others: it is not in git. Images and updates on our
# own server carry it; a GitHub release refuses such an image (usr/share/favoros/not-redistributable).
set -euo pipefail
: "${TB321FU_FIRMWARE:?}" "${TB321FU_GPU:?}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${HERE}/../../../.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
OUT="${BUILD_DIR}/devices/tb321fu"
IN="${TB321FU_FIRMWARE}/usr/lib/firmware"
OWN="${OUT}/lib/firmware/qcom/sm8650/lenovo/tb321fu"
FROM="${IN}/qcom/sm8650/lenovo/tb321fu"
rm -rf "${OUT:?}"; mkdir -p "${OWN}" "${OUT}"/{etc/udev/rules.d,usr/libexec/tb321fu,usr/share/favoros,usr/share/alsa/ucm2,lib/firmware/qca}

# The processors of the chip: sound, sensors and charging; computing. Each with its device tree.
for f in adsp adsp_dtb cdsp cdsp_dtb; do "${HERE}/../../pil-squash.py" "${FROM}/$f.mdt" "${OWN}/$f.mbn"; done
# What the neural module starts programs with, from the tablet's own dsp partition.
"${HERE}/../../npu-shell.py" --may-lack --proven "${HERE}/npu-shell.sha256" "${TB321FU_FIRMWARE}/npu/fastrpc_shell_unsigned_3" "${OWN}/cdsp.mbn" "${OWN}"
cp "${FROM}"/*.jsn "${FROM}"/{gen70900_zap.mbn,vpu33_p4.mbn,novatek_ts_csot_fw.bin,novatek_ts_boe_fw.bin} "${OWN}/"
# Speakers and vibration: the names other devices have files under, so they lie in the tablet's folder.
cp "${IN}"/{aw882xx_acf.bin,haptic_ram.bin,haptic_click.bin} "${OWN}/"
cp "${TB321FU_GPU}"/qcom/{gen70900_sqe.fw,gmu_gen70900.bin} "${OUT}/lib/firmware/qcom/"
cp "${IN}/updates/qca/hmtnv20_Kirby_row.bin" "${OUT}/lib/firmware/qca/"
cp "${IN}/updates/qca/hmtbtfw20.tlv" "${OUT}/lib/firmware/qca/hmtbtfw20_Kirby.tlv"
# Wi-Fi: the chip is a common one, its settings for the antennas are not. Only this tablet looks there first.
mkdir -p "${OUT}/lib/firmware/tb321fu"
cp -r "${IN}/updates/ath12k" "${OUT}/lib/firmware/tb321fu/"
# The part of it that is the same everywhere, for Favor Boot, which has only this folder.
zstd -dqf "${ARM64_ROOT:-${BUILD_DIR}/arm64-root}/lib/firmware/ath12k/WCN7850/hw2.0/m3.bin.zst" -o "${OUT}/lib/firmware/tb321fu/ath12k/WCN7850/hw2.0/m3.bin"
install -m 0644 "${HERE}/10-tb321fu-wlan.rules" "${OUT}/etc/udev/rules.d/"
install -m 0755 "${HERE}/wlan-firmware" "${OUT}/usr/libexec/tb321fu/"

# Sound. The scheme names the lanes of the speakers' line with a word our driver does not send to the
# amplifiers' side (256); the word that opens the output (263) takes its place, the value stays 1.
python3 -I - "${IN}/qcom/sm8650/Lenovo-Y700-TB321FU-tplg.bin" "${OUT}/lib/firmware/qcom/sm8650/Lenovo-Y700-TB321FU-tplg.bin" <<'P'
import struct, sys
data = open(sys.argv[1], 'rb').read()
was = struct.pack('<4I', 253, 1, 256, 1)
if data.count(was) != 1:
    raise SystemExit(f'the scheme of the sound is another one: {data.count(was)} places to change')
open(sys.argv[2], 'wb').write(data.replace(was, struct.pack('<4I', 253, 1, 263, 1)))
P
cp -r "${HERE}/ucm2/." "${OUT}/usr/share/alsa/ucm2/"
BOARD="${OUT}/usr/share/favoros/board/lenovo,tb321fu"
mkdir -p "${BOARD}/usr/share/wireplumber/wireplumber.conf.d"
cp "${HERE}/wireplumber/tb321fu-sound.conf" "${BOARD}/usr/share/wireplumber/wireplumber.conf.d/60-tb321fu-sound.conf"

# Sensors: settings their processor asks for (favor-init, sensor_hub.rs); its calibration comes from
# `persist` of each tablet. They are served by the program of the Pad 8 Pro, which lets it write.
S="${OUT}/usr/share/favoros/sensors/lenovo,tb321fu"
mkdir -p "$S/sensors" "$S/dsp"
cp "${HERE}/sensors/hub" "$S/"; cp -r "${HERE}/sensors/socinfo" "$S/"
[[ ! -e "${TB321FU_FIRMWARE}/usr/share/qcom/sm8650/Lenovo/tb321fu/sensors/registry" ]] || { echo "ERROR: ${TB321FU_FIRMWARE} has the calibration of one tablet" >&2; exit 1; }
cp -r "${TB321FU_FIRMWARE}"/usr/share/qcom/sm8650/Lenovo/tb321fu/sensors/{config,sns_reg.conf} "$S/sensors/"

find "${OUT}/lib/firmware" "${OUT}/usr/share" -type f -exec chmod 0644 {} +
echo "lib/firmware: Lenovo Legion Y700 Gen 3" > "${OUT}/usr/share/favoros/not-redistributable"
mkdir -p "${OUT}/usr/share/doc/tb321fu"; cp "${HERE}/NOTICE" "${OUT}/usr/share/doc/tb321fu/"
install -Dm 0644 "${HERE}/systems.json" "${OUT}/usr/share/favoros/boot/boards/tb321fu/systems.json"

# boot_a with Favor Boot is made by ../../phones.sh (favor-boot-image.py) from what is left in
# build/phones/tb321fu: the kernel linked for this tablet by boot-kernel.sh and its Wi-Fi firmware.
# Only a kernel that has started on a tablet goes to everyone: its checksum is written into
# kernel.sha256 by hand after that start. TB321FU_UNPROVEN=1: for the tablet it is to be tried on.
KERNEL="${TB321FU_KERNEL:-${BUILD_DIR}/boards/tb321fu/Image.gz}"
PHONE="${BUILD_DIR}/phones/tb321fu"
rm -rf "${PHONE:?}"
if [[ -s "${HERE}/kernel.sha256" ]]; then
    [[ -f "${KERNEL}" && "$(sha256sum < "${KERNEL}" | cut -d' ' -f1)" == "$(cut -d' ' -f1 "${HERE}/kernel.sha256")" ]] \
        || { echo "ERROR: ${KERNEL} is not the kernel of kernel.sha256" >&2; exit 1; }
    (cd "${BUILD_DIR}/linux-arm64-out" && sha256sum -c --quiet "${HERE}/kernel.common-config.sha256") \
        || { echo "ERROR: the common kernel is not the one the TB321FU kernel was linked from (boot-kernel.sh)" >&2; exit 1; }
elif [[ -z "${TB321FU_UNPROVEN:-}" ]]; then
    echo "  ! no kernel has been started on a TB321FU yet: the image has none for it"
    exit 0
fi
[[ -f "${KERNEL}" ]] || { echo "ERROR: ${KERNEL} is missing" >&2; exit 1; }
mkdir -p "${PHONE}/firmware/lib/firmware"
cp "${KERNEL}" "${PHONE}/Image.gz"
cp -a "${OUT}/lib/firmware/tb321fu/ath12k" "${PHONE}/firmware/lib/firmware/"
