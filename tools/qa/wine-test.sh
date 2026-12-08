#!/bin/bash
# Windows layer test on the QA VM (the system install-test.sh installed): Wine version, favor-exec doctor, GStreamer in
# Wine's media pipeline (winegstreamer registration with +gstreamer trace), Notepad on screen.
# Results in $OUT (default ~/wili/qa/wine-test).
set -u
Q=$(cd "$(dirname "$0")" && pwd)
OUT=${OUT:-$HOME/wili/qa/wine-test}
export QA_DIR=${QA_DIR:-$HOME/wili/qa} QA_SOCK=${QA_SOCK:-/tmp/claude-1000/wq2}
rm -rf "$OUT"; mkdir -p "$OUT"
log() { echo "[$(date +%T)] $*" | tee -a "$OUT/log.txt"; }
ser() { timeout "${3:-30}" python3 "$Q/sercmd.py" "$1" "${2:-3}" 2>/dev/null; }
shot() { timeout 40 sh "$Q/shot.sh" "$OUT/$1.png" >/dev/null 2>&1; log "shot $1"; }
wait_for() {
    for _ in $(seq 1 "${2:-60}"); do
        ser "pgrep -x $1 >/dev/null && echo UP-\$((40+2))" 2 | grep -q "UP-42" && return 0
        sleep 3
    done
    return 1
}
ENV="XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=favor-0 DISPLAY=:0"

# Runs on the system installed by install-test.sh (a live session keeps everything in RAM,
# too little for a Wine prefix with wine-mono); Wine runs as the desktop user, like in real use.
PASS=${PASS:-test1234}
python3 "$Q/vm.py" stop >/dev/null 2>&1; sleep 2
MEM=${MEM:-6144} python3 "$Q/vm.py" start --disk --noiso --keepvars >/dev/null
wait_for favor-comp 80 || { log "FAIL: no session"; exit 1; }
sleep 12
python3 "$Q/input.py" click 800 831; sleep 1
python3 "$Q/input.py" type "$PASS"; python3 "$Q/input.py" key ret
sleep 8; shot 01-desktop
ENV=""
U="favor-box as-user --"
ser "/opt/favoros/runtime/bin/wine --version; favor-win doctor 2>&1 | tail -25" 15 > "$OUT/doctor.txt"
log "first Wine start (prefix, wine-mono)…"
ser "WINEDEBUG=+gstreamer timeout 240 $U /opt/favoros/runtime/bin/wine regsvr32 winegstreamer.dll > /tmp/gst.log 2>&1; echo RC-\$?; grep -ciE 'gst_init|version|registered|GStreamer' /tmp/gst.log; grep -iE 'err|fail|not found|missing' /tmp/gst.log | head -8; tail -5 /tmp/gst.log" 200 260 > "$OUT/gstreamer.txt"
ser "setsid $U /opt/favoros/runtime/bin/wine notepad >/tmp/np.log 2>&1 &" 2
sleep 20; shot 02-notepad
ser "pgrep -a -f 'notepad|wineserver' | head -5; tail -5 /tmp/np.log" 4 > "$OUT/notepad.txt"
log "done: $OUT"
