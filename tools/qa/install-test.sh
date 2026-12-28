#!/bin/bash
# Full install test on the QA VM: boots the ISO, goes through the installer (Russian, one disk,
# user Alex with a live avatar and the test password), reboots from the disk, signs in and
# collects screenshots and checks into $OUT (default ~/wili/qa/install-test).
# Coordinates are for the 1600×1000 guest screen.
set -u
Q=$(cd "$(dirname "$0")" && pwd)
OUT=${OUT:-$HOME/wili/qa/install-test}
PASS=${PASS:-test1234}
export QA_DIR=${QA_DIR:-$HOME/wili/qa} QA_SOCK=${QA_SOCK:-/tmp/favor-qa
rm -rf "$OUT"; mkdir -p "$OUT"
log() { echo "[$(date +%T)] $*" | tee -a "$OUT/log.txt"; }
ser() { timeout 20 python3 "$Q/sercmd.py" "$1" "${2:-3}" 2>/dev/null; }
shot() { timeout 40 sh "$Q/shot.sh" "$OUT/$1.png" >/dev/null 2>&1; log "shot $1"; }
click() { python3 "$Q/input.py" click "$1" "$2"; sleep "${3:-1.5}"; }
wait_for() { # wait_for <process> <tries>
    for _ in $(seq 1 "${2:-60}"); do
        # The answer is computed ($((…))), so the echoed command line never matches it.
        ser "pgrep -x $1 >/dev/null && echo UP-\$((40+2))" 2 | grep -q "UP-42" && return 0
        sleep 3
    done
    return 1
}

python3 "$Q/vm.py" stop >/dev/null 2>&1; sleep 2
rm -f "$QA_DIR/nvme0.img" "$QA_DIR/nvme1.img"
MEM=${MEM:-6144} python3 "$Q/vm.py" start --disk >/dev/null
log "VM: live ISO"
wait_for favor-install 80 || { log "FAIL: installer did not start"; shot fail
    ser "ps ax | tail -40; dmesg | tail -60" 6 >"$OUT/fail.txt"; exit 1; }
sleep 5; shot 01-language
click 1495 915; shot 02-disk
click 1495 915; shot 03-user-empty
# The first live picture is preselected; the fields sit below the two picture sections.
click 615 409; python3 "$Q/input.py" type "Alex"
click 610 484; python3 "$Q/input.py" type "$PASS"
click 1218 484; python3 "$Q/input.py" type "$PASS"
shot 04-user-filled
click 1495 915; shot 05-review
click 1477 915 3
log "installing…"
# The installer writes /run/favor-install.done (or .failed) when the install has really ended.
sleep 30; shot 06-progress
state=""
for _ in $(seq 1 240); do
    # The console echoes the command: match only the marker as printed (ST-/run/…), not the echo.
    state=$(ser "ls /run/favor-install.done /run/favor-install.failed 2>/dev/null | sed s,^,ST-," 2 | grep -o "ST-/run/favor-install\.[a-z]*" | head -1 | sed 's,.*/,,')
    [[ -n "$state" ]] && break
    sleep 5
done
[[ "$state" == "favor-install.done" ]] || { shot 07-failed; log "FAIL: install did not finish ($state)"; exit 1; }
sleep 20; shot 07-finished
# What the install left behind (kernel messages, mounts, unwritten data) for a failed first boot.
ser "dmesg | tail -40; grep -E 'Dirty|Writeback:' /proc/meminfo; grep favor /proc/mounts" 5 > "$OUT/after-install.txt"

log "reboot from the disk"
export QA_PASS="$PASS"   # the installed system's serial console asks for it
python3 "$Q/vm.py" stop >/dev/null 2>&1; sleep 3
MEM=${MEM:-6144} python3 "$Q/vm.py" start --disk --noiso --keepvars >/dev/null
wait_for favor-comp 80 || { log "FAIL: no session after reboot"; exit 1; }
sleep 15; shot 08-lock
python3 "$Q/input.py" click 800 831; sleep 1
python3 "$Q/input.py" type "$PASS"; python3 "$Q/input.py" key ret
sleep 8; shot 09-desktop

log "checks"
ser "echo SH=\$(readlink -f /bin/sh); bash --version | head -1; ls /bin/busybox 2>&1 | head -1; pgrep -a dhcpcd; ip -4 -o addr show | grep -v ' lo '; cat /etc/resolv.conf; grep -E '^(root|alex):' /etc/shadow | cut -c1-20; grep -E '^(root|alex):' /etc/passwd; date; cat /run/favoros/timesync | head -3; ls -la /etc/localtime; cat /proc/sys/vm/vfs_cache_pressure; ls /usr/share/licenses | wc -l" 8 > "$OUT/checks.txt"
log "done: $OUT"
