#!/usr/bin/env bash
# Xiaomi Pad 8 Pro: files the image needs besides the kernel → build/devices/piano (a root tree).
#   PIANO_PORT      checkout of https://github.com/yzddmr6/xiaomipad-8pro-mainline
#   PIANO_FIRMWARE  root tree with the tablet's own usr/lib/firmware
#   PIANO_SENSORS   root tree with usr/share/piano/sensors (the vendor's sensor settings)
#   PIANO_RPC       https://github.com/linux-msm/hexagonrpc.git at the commit and with the patches of
#                   PIANO_PORT/device/sensors/hexagonrpc/source.json
#   PIANO_DTBO      copy of the tablet's own dtbo partition
# The firmware belongs to Xiaomi, Qualcomm and others: it is not in git. Images and
# updates on our own server carry it; a GitHub release refuses such an image
# (usr/share/favoros/not-redistributable).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${HERE}/../../../.." && pwd)"
BUILD_DIR="$(readlink -f "${ROOT_DIR}/build")"
SYS="${ARM64_ROOT:-${BUILD_DIR}/arm64-root}"
: "${PIANO_DTBO:?}" "${PIANO_PORT:?}" "${PIANO_FIRMWARE:?}" "${PIANO_SENSORS:?}" "${PIANO_RPC:?}"
OUT="${BUILD_DIR}/devices/piano"
rm -rf "${OUT}"; mkdir -p "${OUT}"/{lib/firmware,usr/libexec/piano,usr/lib/favoros/services,usr/share/favoros,usr/share/alsa/ucm2,etc/udev/rules.d}

FW="${PIANO_FIRMWARE}/usr/lib/firmware"
for f in qcom/gen80000_{sqe.fw,gmu.bin,aqe.fw} qcom/sm8750/xiaomi/piano/gen80000_zap.mbn qcom/sm8750/piano/adsp.mdt \
         qcom/sm8750/Xiaomi-Pad-8-Pro-tplg.bin ath12k/WCN7860/hw2.0/amss.bin qca/gngbtfw20.mbn \
         foursemi/piano/fs19xx.fsm novatek/piano/novatek_nt36532_piano_fw_boe.bin nanosic/piano/MCU_Upgrade.bin; do
    [[ -f "${FW}/$f" ]] || { echo "firmware missing: $f" >&2; exit 1; }
done
cp -a "${FW}/." "${OUT}/lib/firmware/"
# What the neural module starts programs with: from the tablet's own dsp partition, the build of its firmware.
"${HERE}/../../npu-shell.py" "${PIANO_PORT}/firmware/npu/fastrpc_shell_unsigned_3" "${OUT}/lib/firmware/qcom/sm8750/piano/cdsp.mdt" "${OUT}/lib/firmware/qcom/sm8750/piano"
echo "lib/firmware: Xiaomi Pad 8 Pro" > "${OUT}/usr/share/favoros/not-redistributable"

T="${BUILD_DIR}/piano-thp"
make -s -C "${PIANO_PORT}/device/piano-thp" OUT="$T" CXX="aarch64-linux-gnu-g++ --sysroot=${SYS}" \
    JSON_INCLUDE="${SYS}/usr/include" SYSTEMD_CFLAGS= SYSTEMD_LIBS="-L${SYS}/usr/lib/aarch64-linux-gnu -lsystemd -Wl,-rpath-link,${SYS}/usr/lib/aarch64-linux-gnu" \
    "$T/piano-thp-live"
aarch64-linux-gnu-strip -o "${OUT}/usr/libexec/piano/piano-thp-live" "$T/piano-thp-live"

cp -a "${PIANO_PORT}/device/audio/ucm2/." "${OUT}/usr/share/alsa/ucm2/"
rm -rf "${OUT}"/usr/share/alsa/ucm2/Qualcomm/sm8750/Piano-Capture-Diag  "${OUT}"/usr/share/alsa/ucm2/conf.d/sm8750/Piano-Capture-Diag.conf
# Nothing protects the speakers here: -15 dB at the amplifiers instead of the port's -9 dB.
sed -i "/Amp Volume/s/ 231\"/ 215\"/" "${OUT}/usr/share/alsa/ucm2/Qualcomm/sm8750/Xiaomi-Pad-8-Pro/HiFi.conf"
[[ "$(grep -c "Amp Volume' 215\"" "${OUT}/usr/share/alsa/ucm2/Qualcomm/sm8750/Xiaomi-Pad-8-Pro/HiFi.conf")" == 4 ]]

# Sensors: settings their processor asks for (favor-init, sensor_hub.rs) and the program that serves
# them: this chip looks below /odm and writes to its registry, which the one of Ubuntu does not do.
S="${OUT}/usr/share/favoros/sensors/xiaomi,piano"
mkdir -p "$S/sensors" "$S/dsp"
cp "${HERE}/sensors/hub" "$S/"; cp -r "${HERE}/sensors/socinfo" "$S/"
cp -rL "${PIANO_SENSORS}/usr/share/piano/sensors/odm" "${PIANO_SENSORS}/usr/share/piano/sensors/vendor" "$S/sensors/"
cp -r "$S/sensors/vendor/config" "$S/sensors/config"
cp "$S/sensors/vendor/sns_reg_config" "$S/sensors/sns_reg.conf"
aarch64-linux-gnu-gcc --sysroot="${SYS}" -O2 -s -D_GNU_SOURCE -I"${PIANO_RPC}/include" -o "${OUT}/usr/libexec/piano/hexagonrpcd" \
    "${PIANO_RPC}"/libhexagonrpc/{,interface/}*.c "${PIANO_RPC}"/hexagonrpcd/{,interface/}*.c

cp "${HERE}"/services/*.service "${OUT}/usr/lib/favoros/services/"
cp "${HERE}"/*.rules "${OUT}/etc/udev/rules.d/"
install -m755 "${HERE}/wlan-region" "${OUT}/usr/libexec/piano/"
# What the boot image is made of (../../phones.sh): the overlays of the tablet.
P="${BUILD_DIR}/phones/piano"
rm -rf "$P"; mkdir -p "$P"
cp "${PIANO_DTBO}" "$P/dtbo.img"
echo sm8750-xiaomi-piano-desktop.dtb > "$P/dtb"
du -sh "${OUT}"
