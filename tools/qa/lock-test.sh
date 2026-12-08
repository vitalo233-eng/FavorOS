#!/bin/bash
# Lock screen test on the QA VM (live session): lock with Super+L, then open Wayland and X11
# (Wine) windows and a notification while locked; screenshots before and after unlocking go to
# $OUT (default ~/wili/qa/lock-test).
set -u
Q=$(cd "$(dirname "$0")" && pwd)
OUT=${OUT:-$HOME/wili/qa/lock-test}
export QA_DIR=${QA_DIR:-$HOME/wili/qa} QA_SOCK=${QA_SOCK:-/tmp/claude-1000/wq2}
rm -rf "$OUT"; mkdir -p "$OUT"
log() { echo "[$(date +%T)] $*" | tee -a "$OUT/log.txt"; }
ser() { timeout 20 python3 "$Q/sercmd.py" "$1" "${2:-3}" 2>/dev/null; }
shot() { timeout 40 sh "$Q/shot.sh" "$OUT/$1.png" >/dev/null 2>&1; log "shot $1"; }
wait_for() {
    for _ in $(seq 1 "${2:-60}"); do
        ser "pgrep -x $1 >/dev/null && echo UP-\$((40+2))" 2 | grep -q "UP-42" && return 0
        sleep 3
    done
    return 1
}
ENV="XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=favor-0 DISPLAY=:0"

python3 "$Q/vm.py" stop >/dev/null 2>&1; sleep 2
python3 "$Q/vm.py" start >/dev/null
wait_for favor-install 80 || { log "FAIL: no installer"; exit 1; }
sleep 4
python3 "$Q/input.py" click 470 915            # try without installing
sleep 15; shot 01-desktop
python3 "$Q/input.py" key super-l; sleep 3; shot 02-locked
log "opening windows while locked"
ser "$ENV setsid favor-text >/dev/null 2>&1 & $ENV setsid favor-calc >/dev/null 2>&1 & $ENV setsid favor-files >/dev/null 2>&1 &" 2
ser "$ENV setsid favor-exec run notepad >/dev/null 2>&1 &" 2
ser "$ENV setsid favor-exec run /nonexistent.exe >/dev/null 2>&1 &" 2
sleep 20; shot 03-locked-with-windows
ser "pgrep -a 'favor-text|favor-calc|favor-files|notepad|wine' | head" 3 > "$OUT/processes.txt"
log "unlock"
python3 "$Q/input.py" click 800 831; sleep 1; python3 "$Q/input.py" key ret
sleep 4; shot 04-unlocked
log "done: $OUT"
