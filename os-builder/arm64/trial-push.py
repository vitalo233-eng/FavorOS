#!/usr/bin/env python3
"""Sends the system to a device started with trial-image.py and saves its kernel log.

  trial-push.py --rootfs favor-rootfs.sqsh [--log kernel.log] [--device FILE]… [--model TEXT] [--skip-port 1-4]…

--device puts a file into the trial's `device` directory; authorized_keys among them opens SSH for
that key: ssh root@fe80::fa:70ff:fe05:1%INTERFACE. The protocol is in favor-init/src/trial_usb.rs.

All devices have the same addresses. With more than one on USB name the ports of the others
(--skip-port, as in /sys/bus/usb/devices) and the model that must stand in the kernel log (--model).
"""
import argparse
import socket
import struct
import sys
import time
from pathlib import Path

PORT = 7019
PC_MAC = '02:fa:70:05:00:02'
DEVICE = 'fe80::fa:70ff:fe05:1'
IMAGE = 'live/favor-rootfs.sqsh'


def interface(skip):
    found = []
    for i in Path('/sys/class/net').iterdir():
        try:
            if (i / 'address').read_text().strip() == PC_MAC and not set(skip) & set((i / 'device').resolve().parts):
                found.append(i.name)
        except OSError:
            pass
    if len(found) > 1:
        raise SystemExit(f'several devices: {" ".join(found)}; leave out the others with --skip-port')
    return found[0] if found else None


def connect(seconds, skip=()):
    said, until = None, time.monotonic() + seconds
    while time.monotonic() < until:
        name = interface(skip)
        if name is None:
            now = 'waiting for the device on USB'
        else:
            try:
                s = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)
                s.settimeout(3)
                s.connect((DEVICE, PORT, 0, socket.if_nametoindex(name)))
                s.settimeout(60)
                print(f'connected over {name}')
                return s
            except OSError as e:
                now = f'{name}: {e.strerror or e}'
        if now != said:
            print(now, flush=True)
            said = now
        time.sleep(1)
    raise SystemExit('the device did not answer')


def exactly(s, n):
    b = bytearray()
    while len(b) < n:
        part = s.recv(n - len(b))
        if not part:
            raise SystemExit('the device closed the connection')
        b += part
    return bytes(b)


def send(s, name, path):
    size, done, start = path.stat().st_size, 0, time.monotonic()
    s.sendall(struct.pack('>H', len(name)) + name.encode() + struct.pack('>Q', size))
    with path.open('rb') as f:
        while part := f.read(1 << 20):
            s.sendall(part)
            done += len(part)
            if sys.stdout.isatty():
                print(f'\r{name}: {done * 100 // size}%', end='', flush=True)
    print(f'\r{name}: {size / 1e6:.0f} MB in {time.monotonic() - start:.0f} s')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--rootfs', type=Path, required=True)
    p.add_argument('--log', type=Path, default=Path('trial-kernel.log'))
    p.add_argument('--device', type=Path, action='append', default=[])
    p.add_argument('--wait', type=int, default=180)
    p.add_argument('--skip-port', action='append', default=[])
    p.add_argument('--model')
    a = p.parse_args()
    s = connect(a.wait, a.skip_port)
    if exactly(s, 11) != b'FAVORTRIAL1':
        raise SystemExit('not a trial start')
    a.log.write_bytes(exactly(s, struct.unpack('>I', exactly(s, 4))[0]))
    print(f'kernel log of the device: {a.log}')
    if a.model and a.model not in a.log.read_text(errors='replace'):
        raise SystemExit(f'another device: no "{a.model}" in its kernel log')
    try:
        for f in a.device:
            send(s, f'device/{f.name}', f)
        send(s, IMAGE, a.rootfs)
        s.sendall(b'\0\0')
    except (BrokenPipeError, ConnectionResetError):
        pass  # the reason is in its answer
    answer = s.makefile().readline().strip()
    print(f'device: {answer or "no answer"}')
    raise SystemExit(answer != 'ok')


if __name__ == '__main__':
    main()
