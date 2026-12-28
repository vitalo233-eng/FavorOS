#!/usr/bin/env python3
"""Runs a command on the VM's serial console and prints what came back:
sercmd.py "<command>" [seconds to wait]
QA_PASS: the administrator's password of an installed system."""
import os
import socket
import sys
import time

S = os.environ.get("QA_SOCK", "/tmp/favor-qa")
s = socket.socket(socket.AF_UNIX)
s.connect(f"{S}/ser")
s.settimeout(1)
# Only Enter until the prompt is there: a console that is still opening drops letters, and
# "pgrep -x ..." became "grep -x ...", which waits for input for ever.
s.sendall(b"\n")
seen, end = b"", time.time() + 8
# An installed system asks for the administrator's password first (QA_PASS).
password, asked = os.environ.get("QA_PASS", ""), False
while not seen.rstrip().endswith((b">", b"$", b"#")):
    if time.time() > end:
        sys.exit("no prompt on the serial console")
    if password and not asked and seen.rstrip().endswith(b"password:"):
        s.sendall(password.encode() + b"\n")
        asked, seen = True, b""
        continue
    try:
        seen += s.recv(65536)
    except OSError:
        if not seen.rstrip().endswith(b"password:"):
            s.sendall(b"\n")
s.sendall((sys.argv[1] + "\n").encode())
time.sleep(float(sys.argv[2]) if len(sys.argv) > 2 else 3)
out = b""
try:
    while True:
        c = s.recv(65536)
        if not c:
            break
        out += c
except OSError:
    pass
print(out.decode(errors="replace").replace("\r", ""))
