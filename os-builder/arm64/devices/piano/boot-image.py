#!/usr/bin/env python3
"""Xiaomi Pad 8 Pro: boot image for a trial start of FavorOS with `fastboot boot`.

Nothing is written to the tablet's boot partitions: the image (Android boot header v2: kernel,
initramfs, device tree) goes into memory. The system comes over the USB cable and stays in memory
(--rootfs, ../../trial-push.py), or favor-init takes it from a directory of another system's
partition (favoros.trial=PARTITION:DIRECTORY).

  boot-image.py --build BUILD --reference-dtb FILE --rootfs favor-rootfs.sqsh --output FILE
  boot-image.py --build BUILD --reference-dtb FILE --trial linux_data:/some/favoros --output FILE

--firmware: root tree with lib/firmware/qcom/gen80000*, which the display driver asks for before the
system is there (build/devices/piano).

The tablet's boot loader applies the stock overlays to the device tree it is given. They refer to
symbols of the stock tree, so ours needs these symbols, all leading to one disabled node (method
of https://github.com/yzddmr6/xiaomipad-8pro-mainline, prepare-boot-dtb.py). The names and the
board numbers come from a tree that already boots: piano-boot.dtb of that port's kernel package.
"""
import argparse
import gzip
import hashlib
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from android_boot import boot_image, pad  # noqa: E402

BOOT_PARTITION = 96 * 1024 * 1024  # the boot loader refuses larger images
SINK = '/firmware/piano-stock-overlay'


def cpio(files):
    """An archive to follow the initial system. (name, None) is a directory."""
    out = b''
    for i, (name, data) in enumerate([*files, ('TRAILER!!!', b'')]):
        mode = 0o40755 if data is None else 0o100644
        fields = (i + 1, mode, 0, 0, 1, 0, len(data or b''), 0, 0, 0, 0, len(name) + 1, 0)
        out += b'070701' + b''.join(b'%08X' % f for f in fields) + name.encode() + b'\0'
        out += b'\0' * (-len(out) % 4) + (data or b'')
        out += b'\0' * (-len(out) % 4)
    return out


def gpu_firmware(tree):
    found = sorted(p for p in (tree / 'lib/firmware/qcom').rglob('gen80000*') if p.is_file())
    if not found:
        raise SystemExit(f'no gen80000* in {tree}')
    dirs = sorted({d for p in found for d in p.relative_to(tree).parents if str(d) != '.'})
    return cpio([(str(d), None) for d in dirs] + [(str(p.relative_to(tree)), p.read_bytes()) for p in found])


def run(*cmd):
    return subprocess.run([str(c) for c in cmd], check=True, capture_output=True, text=True).stdout


def get(dtb, node, prop, kind='x'):
    return run('fdtget', '-t', kind, dtb, node, prop).split()


def props(dtb, node):
    return run('fdtget', '-p', dtb, node).split()


def phandles(dtb):
    """node path → phandle, from the decompiled tree."""
    out, path = {}, []
    for line in run('dtc', '-q', '-I', 'dtb', '-O', 'dts', dtb).splitlines():
        t = line.strip()
        if t.endswith('{'):
            path.append(t[:-1].strip())
        elif t == '};':
            path.pop()
        elif t.startswith('phandle = <'):
            out['/' + '/'.join(path[1:])] = int(t[len('phandle = <'):-2], 16)
    return out


def prepare_dtb(source, reference, out):
    if get(source, '/', 'compatible', 's')[0] != 'xiaomi,piano':
        raise SystemExit('not the piano device tree')
    out.write_bytes(source.read_bytes())
    handles = phandles(source)
    free = max(handles.values()) + 1
    for name in ('qcom,msm-id', 'qcom,board-id'):
        run('fdtput', '-t', 'x', out, '/', name, *get(reference, '/', name))
    run('fdtput', '-c', out, SINK, SINK + '/target')
    run('fdtput', '-t', 's', out, SINK, 'status', 'disabled')
    run('fdtput', '-t', 'x', out, SINK + '/target', 'phandle', f'{free:x}')
    if '/timer' not in handles:
        run('fdtput', '-t', 'x', out, '/timer', 'phandle', f'{free + 1:x}')
    run('fdtput', '-c', out, '/__symbols__')
    names = props(reference, '/__symbols__')
    for name in names:
        want = get(reference, '/__symbols__', name, 's')[0]
        if want not in (SINK + '/target', '/timer'):
            raise SystemExit(f'unexpected symbol {name} → {want}')
        run('fdtput', '-t', 's', out, '/__symbols__', name, want)
    # What was added is all that differs from our tree.
    extra = set(run('dtc', '-q', '-s', '-I', 'dtb', '-O', 'dts', source).splitlines()) - \
        set(run('dtc', '-q', '-s', '-I', 'dtb', '-O', 'dts', out).splitlines())
    lost = [x for x in extra if 'qcom,msm-id' not in x and 'qcom,board-id' not in x]
    if lost:
        raise SystemExit(f'the hardware description changed: {lost[:3]}')
    return len(names)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--build', type=Path, required=True)
    p.add_argument('--reference-dtb', type=Path, required=True)
    p.add_argument('--firmware', type=Path)
    where = p.add_mutually_exclusive_group(required=True)
    where.add_argument('--trial', metavar='PARTITION:DIRECTORY')
    where.add_argument('--rootfs', type=Path, help='the system that will come over USB')
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--cmdline-extra', default='', help='more kernel options, for looking for a fault')
    a = p.parse_args()
    a.output.parent.mkdir(parents=True, exist_ok=True)
    dtb = a.output.with_suffix('.dtb')
    n = prepare_dtb(a.build / 'dtb/sm8750-xiaomi-piano-desktop.dtb', a.reference_dtb, dtb)
    kernel = gzip.compress((a.build / 'vmlinuz-favoros').read_bytes(), 9, mtime=0)
    trial = a.trial
    if a.rootfs:
        with a.rootfs.open('rb') as f:
            trial = f"usb:{hashlib.file_digest(f, 'sha256').hexdigest()}"
    # The modules arrive over USB after a minute: drivers keep waiting for each other that long.
    cmdline = ('rdinit=/init console=tty0 loglevel=6 log_buf_len=2M panic=15 msm.separate_gpu_kms=0 bootconfig '
               f'deferred_probe_timeout=180 favoros.trial={trial} {a.cmdline_extra}').strip()
    ramdisk = (a.build / 'favor-initramfs.cpio.gz').read_bytes()
    if a.firmware:
        ramdisk = pad(ramdisk) + gpu_firmware(a.firmware)
    image = boot_image(kernel, ramdisk, dtb.read_bytes(), cmdline, BOOT_PARTITION)
    a.output.write_bytes(image)
    print(f'{a.output}: {len(image) / 1e6:.1f} MB, {n} symbols\n{cmdline}\nsha256 {hashlib.sha256(image).hexdigest()}')


if __name__ == '__main__':
    main()
