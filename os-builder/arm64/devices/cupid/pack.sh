#!/usr/bin/env bash
# Xiaomi 12: files the image needs besides the kernel → build/devices/cupid (a root tree).
#   CUPID_DUMP  what was read from a phone: vendor/firmware, vendor/firmware_mnt/image, vendor/dsp and
#               vendor/etc/sensors, vendor/etc/acdbdata as they are under /vendor of its Android (adb root; adb pull);
#               parts/dtbo_a.img, parts/dtbo_b.img: copies of those partitions
# The firmware belongs to Xiaomi, Qualcomm and others: it is not in git. Images and updates on our
# own server carry it; a GitHub release refuses such an image (usr/share/favoros/not-redistributable).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${HERE}/../../../.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
: "${CUPID_DUMP:?}"
VENDOR="${CUPID_DUMP}/vendor/firmware"
SOC="${CUPID_DUMP}/vendor/firmware_mnt/image"
OUT="${BUILD_DIR}/devices/cupid"
OWN="${OUT}/lib/firmware/qcom/sm8450/cupid"
rm -rf "${OUT}"; mkdir -p "${OWN}" "${OUT}/usr/share/favoros"

# Processors of the chip: sound and charging, computing, sensors, modem.
for f in adsp cdsp slpi modem ipa_fws; do
    "${HERE}/../../pil-squash.py" "${SOC}/${f}.mdt" "${OWN}/${f}.mbn"
done
cp "${SOC}"/{adsp,cdsp,slpi,modem}*.jsn "${SOC}/battmgr.jsn" "${OWN}/"
cp -r "${SOC}/modem_pr" "${OWN}/"
# What the neural module starts programs with: it has to be from the build of its firmware.
"${HERE}/../../npu-shell.py" "${CUPID_DUMP}/vendor/dsp/cdsp/fastrpc_shell_unsigned_3" "${OWN}/cdsp.mbn" "${OWN}"
# Graphics.
cp "${VENDOR}"/{a730_sqe.fw,a730_zap.mbn,gmu_gen70000.bin} "${OUT}/lib/firmware/qcom/"
# Video decoder and encoder.
"${HERE}/../../pil-squash.py" "${VENDOR}/vpu20_4v.mdt" "${OWN}/vpu20_4v.mbn"
# Machine vision.
cp "${VENDOR}/evass.mbn" "${OWN}/evass.mbn"
# Touch screen, vibration, stabiliser of the main camera.
cp "${VENDOR}"/{st_fts_l3.ftb,stm_fts_production_limits.csv,aw8697_haptic.bin} "${OUT}/lib/firmware/"
cp "${VENDOR}"/cupid_imx766_bu24618_ois.{prog,coeff,mem} "${OWN}/"

# Wi-Fi: this phone's settings for its antennas; with the common ones 5 GHz is not even seen. They
# go with Xiaomi's firmware or the newer common one (nfa765), hw2.1/amss.bin crashes on them. Xiaomi's
# keeps a part of itself in the memory of the phone and fetches it over the PCIe link, so with the
# link down in a sleep it wakes the phone every few seconds (WOW_REASON_PAGE_FAULT): not used.
# A unit with androidboot.hwc=GL, hwversion 2.19.0 hardly sends with bdwlang.elf (-60 dBm, loss),
# with bdwlan.elf it is all right (-38 dBm).
WLAN="${OUT}/lib/firmware/ath11k/WCN6855"
mkdir -p "${WLAN}/hw2.1/cupid" "${WLAN}/hw2.0/boards"
for f in amss m3; do ln -s "../nfa765/$f.bin.zst" "${WLAN}/hw2.1/cupid/$f.bin.zst"; done
cp "${SOC}/regdb.bin" "${WLAN}/hw2.1/cupid/"
cp "${SOC}/bdwlan.elf" "${WLAN}/hw2.0/boards/bus=pci,vendor=17cb,device=1103,subsystem-vendor=17cb,subsystem-device=0108,qmi-chip-id=18,qmi-board-id=255,variant=Xiaomi_cupid"

# Sound: the scheme for the sound processor (built from topology/) and the card's profiles.
cp "${HERE}/topology/Xiaomi-12-tplg.bin" "${OUT}/lib/firmware/qcom/sm8450/"
mkdir -p "${OUT}/usr/share/alsa/ucm2"
cp -r "${HERE}/ucm2/." "${OUT}/usr/share/alsa/ucm2/"
# Calls: what the sound processor does by the earpiece and by the loudspeaker.
VOICE="$(mktemp -d)"
for way in handset:earpiece speaker:speaker; do
    python3 -I "${HERE}/voice/voicecall.py" build "${CUPID_DUMP}"/vendor/etc/acdbdata/*/*_cal.acdb \
        "${HERE}/voice/names.json" "${VOICE}/${way#*:}" "${way%:*}" no-ecns > /dev/null
    python3 -I "${HERE}/voice/voicecall.py" firmware "${VOICE}/${way#*:}" "${OWN}/voice-${way#*:}.bin" > /dev/null
done
rm -r "${VOICE}"
cp "${HERE}/call-sound" "${OUT}/usr/share/favoros/"
# Protection of the speakers: the program of the amplifiers, its settings for the upper (T) and the lower one.
mkdir -p "${OUT}/lib/firmware/cirrus"
PROT="${OUT}/lib/firmware/cirrus/cs35l41-dsp1-spk-prot-xiaomi-cupid"
cp "${VENDOR}/cs35l41-dsp1-spk-prot.wmfw" "${PROT}.wmfw"
cp "${VENDOR}/T-cs35l41-dsp1-spk-prot.bin" "${PROT}-spkrleft.bin"
cp "${VENDOR}/B-cs35l41-dsp1-spk-prot.bin" "${PROT}-spkrright.bin"
cp "${HERE}/speaker-protection" "${OUT}/usr/share/favoros/"
# Cameras: black levels and colours.
mkdir -p "${OUT}/usr/share/libcamera/ipa/simple"
cp "${HERE}"/libcamera/*.yaml "${OUT}/usr/share/libcamera/ipa/simple/"
# Sensors: settings their processor asks for (favor-init, sensor_hub.rs).
SENSORS="${OUT}/usr/share/favoros/sensors/xiaomi,cupid"
mkdir -p "${SENSORS}/sensors" "${SENSORS}/dsp"
cp "${HERE}/sensors/hub" "${SENSORS}/"
cp -r "${HERE}/sensors/socinfo" "${SENSORS}/"
cp -r "${CUPID_DUMP}/vendor/etc/sensors/config" "${SENSORS}/sensors/"
cp "${CUPID_DUMP}/vendor/etc/sensors/sns_reg_config" "${SENSORS}/sensors/sns_reg.conf"

# The panel shows its own memory; under the resting clock 60 Hz save about 15 mA.
echo "/sys/module/panel_l3_42_02_0a_dsc/parameters/refresh_rate 60 120" > "${OUT}/usr/share/favoros/panel-rate"

# What the boot image is made of (../../phones.sh): the overlays of both slots of the phone.
mkdir -p "${BUILD_DIR}/phones/cupid"
cp "${CUPID_DUMP}"/parts/dtbo_[ab].img "${BUILD_DIR}/phones/cupid/"
echo sm8450-xiaomi-cupid.dtb > "${BUILD_DIR}/phones/cupid/dtb"

find "${OUT}" -type f -exec chmod 0644 {} +
echo "lib/firmware: Xiaomi 12" > "${OUT}/usr/share/favoros/not-redistributable"
du -sh "${OUT}"
