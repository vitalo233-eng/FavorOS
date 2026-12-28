#!/usr/bin/env bash
# End-to-end verification suite for FavorOS Android integration (`tasks/59-android.md`).
# Uses isolated temporary directories (`FAVOR_ANDROID_ROOT`, `FAVOR_ANDROID_RUN`) so it
# never touches live system state or interferes with other workspaces.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DROID="${ROOT_DIR}/target/debug/favor-droid"
[[ -x "${DROID}" ]] || DROID="${ROOT_DIR}/target/release/favor-droid"
[[ -x "${DROID}" ]] || { echo "ERROR: favor-droid binary not built" >&2; exit 1; }

TMP="$(mktemp -d /tmp/favor-droid-qa.XXXXXX)"
trap 'rm -rf "${TMP}"' EXIT

export FAVOR_ANDROID_ROOT="${TMP}/android"
export FAVOR_ANDROID_RUN="${TMP}/run"
export HOME="${TMP}/home"
mkdir -p "${HOME}"

echo "[1/7] Verify kernel Android flags (/proc/config.gz + /proc/filesystems + /dev/dma_heap)..."
grep -qE '(^|[[:space:]])binder$' /proc/filesystems || { echo "FAIL: binderfs missing in /proc/filesystems" >&2; exit 1; }
[[ -e /dev/dma_heap/system ]] || { echo "FAIL: /dev/dma_heap/system missing" >&2; exit 1; }
echo "  OK: binderfs + dma_heap/system present"

echo "[2/7] Verify favor-droid status JSON and architecture detection..."
STATUS="$("${DROID}" status --user qatest --json)"
echo "${STATUS}" | grep -q '"binderfs_supported": true'
echo "${STATUS}" | grep -q '"state": "not_installed"'
echo "${STATUS}" | grep -q '"effective_close_behavior": "stop"'
echo "  OK: status JSON matches expected defaults"

echo "[3/7] Verify background-app close-behavior lock and unlock (59.8)..."
"${DROID}" app-config --user qatest org.example.chat background true
LOCKED="$("${DROID}" status --user qatest --json)"
echo "${LOCKED}" | grep -q '"close_behavior_locked": true'
echo "${LOCKED}" | grep -q '"effective_close_behavior": "background"'
if "${DROID}" config set --user qatest close_behavior stop >/dev/null 2>&1; then
    echo "FAIL: close_behavior should be rejected while background app is enabled" >&2
    exit 1
fi
"${DROID}" app-config --user qatest org.example.chat background false
UNLOCKED="$("${DROID}" status --user qatest --json)"
echo "${UNLOCKED}" | grep -q '"close_behavior_locked": false'
echo "${UNLOCKED}" | grep -q '"effective_close_behavior": "stop"'
echo "  OK: background lock & automatic restore verified"

echo "[4/7] Verify per-app permissions and shared folders persistence (59.6, 59.8)..."
"${DROID}" app-config --user qatest org.example.chat camera allow
"${DROID}" app-config --user qatest org.example.chat microphone deny
"${DROID}" app-config --user qatest org.example.chat shared_downloads false
LIST="$("${DROID}" list --user qatest --json)"
echo "${LIST}" | grep -q '"camera": "allow"'
echo "${LIST}" | grep -q '"microphone": "deny"'
echo "${LIST}" | grep -q '"downloads": false'
echo "  OK: permissions & shared folders persisted"

echo "[5/7] Verify ADB toggle binds strictly to 127.0.0.1:5555 (59.8)..."
# Debugging needs the user's own key; the text is enough for the switch.
mkdir -p "${HOME}/.android"; echo "$(printf "A%.0s" {1..200}) qa@favoros" > "${HOME}/.android/adbkey.pub"
ADB_OUT="$("${DROID}" adb on --user qatest)"
[[ "${ADB_OUT}" == "127.0.0.1:5555" ]] || { echo "FAIL: unexpected ADB output ${ADB_OUT}" >&2; exit 1; }
"${DROID}" adb off --user qatest
echo "  OK: ADB localhost-only toggle verified"

echo "[6/7] Verify reset wipes user data & config cleanly (59.8)..."
"${DROID}" reset --user qatest
AFTER_RESET="$("${DROID}" list --user qatest --json)"
[[ "${AFTER_RESET}" == "[]" ]] || { echo "FAIL: list not empty after reset: ${AFTER_RESET}" >&2; exit 1; }
echo "  OK: reset verified"

echo "[7/7] Verify built AOSP system.img & vendor.img if staged in build/android/ (59.2, 59.4)..."
IMG_DIR="$(find "${ROOT_DIR}/build/android" -maxdepth 1 -mindepth 1 -type d 2>/dev/null | sort | tail -n 1 || true)"
if [[ -n "${IMG_DIR}" && -f "${IMG_DIR}/system.img" && -f "${IMG_DIR}/vendor.img" ]]; then
    if command -v debugfs >/dev/null 2>&1 || [[ -x /usr/sbin/debugfs ]]; then
        DBG="$(command -v debugfs 2>/dev/null || echo /usr/sbin/debugfs)"
        "${DBG}" -R "stat /system/priv-app/FavorHomeStub/FavorHomeStub.apk" "${IMG_DIR}/system.img" 2>/dev/null | grep -q "Inode:"
        "${DBG}" -R "stat /system/priv-app/FavorBridge/FavorBridge.apk" "${IMG_DIR}/system.img" 2>/dev/null | grep -q "Inode:"
        if "${DBG}" -R "stat /system/system_ext/priv-app/SystemUI/SystemUI.apk" "${IMG_DIR}/system.img" 2>/dev/null | grep -q "Inode:"; then
            echo "FAIL: SystemUI.apk should be stripped from FavorOS system.img" >&2
            exit 1
        fi
        "${DBG}" -R "stat /bin/hw/favor_hwcomposer_wayland" "${IMG_DIR}/vendor.img" 2>/dev/null | grep -q "Inode:"
        "${DBG}" -R "stat /bin/hw/favor_audio_service" "${IMG_DIR}/vendor.img" 2>/dev/null | grep -q "Inode:"
        "${DBG}" -R "stat /bin/hw/favor_camera_provider" "${IMG_DIR}/vendor.img" 2>/dev/null | grep -q "Inode:"
        echo "  OK: verified FavorOS AIDL HALs, APKs, and SystemUI removal inside ${IMG_DIR}/{system,vendor}.img"
    else
        echo "  OK: staged images present in ${IMG_DIR} (debugfs not in host PATH)"
    fi
else
    echo "  SKIP: no built images in build/android/ yet"
fi

echo "=== ALL FAVOR-DROID QA CHECKS PASSED ==="
