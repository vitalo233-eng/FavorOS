#!/bin/sh
# shot.sh OUT.png — screenshot made by the compositor inside the VM (favor-ctl), copied out over
# the serial console + QEMU user networking (the VM reaches the host as 10.0.2.2).
D=$(dirname "$0")
OUT="$1"
python3 - "$OUT" <<'PY' &
import socket, sys
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("0.0.0.0", 9999)); s.listen(1); s.settimeout(30)
c, _ = s.accept(); d = b""
while True:
    b = c.recv(1 << 20)
    if not b:
        break
    d += b
open(sys.argv[1], "wb").write(d)
PY
sleep 0.4
python3 "$D/sercmd.py" "XDG_RUNTIME_DIR=/run/user/0 favor-ctl screenshot /tmp/s.png >/dev/null; nc -q1 10.0.2.2 9999 < /tmp/s.png || nc 10.0.2.2 9999 < /tmp/s.png" 5 >/dev/null
wait
