#!/usr/bin/env python3
"""Runs a command on the VM's serial console and prints what came back:
sercmd.py "<command>" [seconds to wait]"""
import os
import socket
import sys
import time

S = os.environ.get("QA_SOCK", "/tmp/claude-1000/wq")
s = socket.socket(socket.AF_UNIX)
s.connect(f"{S}/ser")
s.settimeout(1)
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
