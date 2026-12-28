#!/usr/bin/env python3
"""Boot image for a trial start with `fastboot boot`: nothing is written to the device.

The system itself comes over the USB cable (trial-push.py) and stays in memory. With --installed it
is the image for the boot partition of a phone that has the system on a partition of its own. For a
board whose boot loader takes the Android boot header v2 and applies the stock overlays:

  trial-image.py --board cupid --dtb BUILD/dtb/sm8450-xiaomi-cupid.dtb --dtbo dtbo.img \\
      --build BUILD --rootfs BUILD/favor-rootfs.sqsh --dtc DTC --output trial.img

dtbo.img is the device's own dtbo partition (or the one of its Android); it may be given twice.
"""
import argparse
import gzip
import hashlib
import subprocess
import tempfile
from pathlib import Path

import android_boot as ab

# Size of the boot partition, what the board's kernel has to be told, and names in the device tree the
# boot loader looks up besides those of its overlays.
BOARDS = {
    # The idle link of the Wi-Fi chip costs over 1 W without its deepest sleep. The other port
    # found that the link drops under load with ASPM on: not seen here yet, watch for it.
    'cupid': (192 << 20, 'pcie_aspm.policy=powersupersave', {}),
    # The hypervisor marks the timer as one that never stops.
    'piano': (96 << 20, 'msm.separate_gpu_kms=0 bootconfig', {'arch_timer': '/timer'}),
}
# Sizes of the partitions, for --set.
SETS = {'piano': {'boot': 96 << 20, 'init_boot': 8 << 20, 'vendor_boot': 96 << 20}}


def cpio(files):
    """An archive to follow the initial system: compressed already, so as it is."""
    out = b''
    dirs = sorted({str(d) for n, _ in files for d in Path(n).parents if str(d) != '.'})
    for n, d, mode in [*((n, b'', 0o40755) for n in dirs), *((n, d, 0o100644) for n, d in files), ('TRAILER!!!', b'', 0)]:
        fields = (1, mode, 0, 0, 1, 0, len(d), 0, 0, 0, 0, len(n) + 1, 0)
        out += b'070701' + b''.join(b'%08X' % f for f in fields) + n.encode() + b'\0'
        out += b'\0' * (-len(out) % 4) + d
        out += b'\0' * (-len(out) % 4)
    return out


def check_overlays(dtb, overlays, fdtoverlay):
    before = ab.without_sink(dtb)
    with tempfile.TemporaryDirectory() as d:
        base, over, out = (Path(d) / n for n in ('base', 'over', 'out'))
        base.write_bytes(dtb)
        for i, o in enumerate(overlays):
            over.write_bytes(o)
            r = subprocess.run([fdtoverlay, '-i', base, '-o', out, over], capture_output=True, text=True)
            if r.returncode:
                raise SystemExit(f'overlay {i} does not apply: {r.stderr.strip()}')
            after = ab.without_sink(out.read_bytes())
            changed = [p for p in before if before[p] != after.get(p)] + [p for p in after if p not in before]
            # The model of the phone and its numbers are set by the overlay itself.
            changed = [p for p in changed if p != '/']
            if changed:
                print(f'overlay {i} also changes: {" ".join(changed[:8])}')
            root = {k for k in {**before['/'], **after['/']} if before['/'].get(k) != after['/'].get(k)}
            if 'compatible' in root:
                print(f'overlay {i} renames the board')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--board', choices=BOARDS, required=True)
    p.add_argument('--dtb', type=Path, required=True)
    p.add_argument('--dtbo', type=Path, action='append', default=[])
    p.add_argument('--build', type=Path, help='folder with vmlinuz-favoros and favor-initramfs.cpio.gz')
    p.add_argument('--kernel', type=Path)
    p.add_argument('--initramfs', type=Path)
    where = p.add_mutually_exclusive_group(required=True)
    where.add_argument('--rootfs', type=Path, help='the system that will come over USB')
    where.add_argument('--installed', metavar='PARTITION', help='the system lies on this partition (ext4, label favoros)')
    p.add_argument('--recovery', action='store_true', help='for the recovery partition: never starts the system by itself')
    p.add_argument('--loud', action='store_true', help='kernel messages on the screen, for --installed')
    p.add_argument('--rescue', type=Path, help='the recovery (rescue.py), for --installed')
    p.add_argument('--look', action='store_true', help='for trying the recovery with `fastboot boot`: it opens no partition for writing')
    p.add_argument('--firmware', type=Path, metavar='ROOT', help='system with the firmware the drivers in the kernel ask for before it is there (devices/BOARD/early-firmware)')
    p.add_argument('--dtc', type=Path, required=True, help='dtc of the kernel build; fdtoverlay lies next to it')
    p.add_argument('--output', type=Path, required=True, help='boot.img; with --set the others go next to it')
    p.add_argument('--set', action='store_true', help='for a boot loader that starts installed systems only from three partitions (header v4): boot, init_boot, vendor_boot')
    a = p.parse_args()
    partition, extra, keep = BOARDS[a.board]
    if not a.build and not (a.kernel and a.initramfs):
        p.error('--build or both --kernel and --initramfs')
    vmlinuz = a.kernel or a.build / 'vmlinuz-favoros'
    initramfs = a.initramfs or a.build / 'favor-initramfs.cpio.gz'
    dtb = a.dtb.read_bytes()
    overlays = [o for f in a.dtbo for o in ab.dtbo_entries(f.read_bytes())]
    if overlays:
        names = ab.wanted_symbols(overlays)
        dtb = ab.absorb_overlays(dtb, names, a.dtc, keep)
        check_overlays(dtb, overlays, a.dtc.with_name('fdtoverlay'))
        print(f'{len(overlays)} stock overlays, {len(names)} symbols')
    else:
        print('no dtbo: only for a device whose dtbo partition is empty')
    if a.installed:
        system = f'favoros.installed=name:{a.installed}' + ' favoros.recovery' * a.recovery + ' favoros.look' * a.look
    else:
        with a.rootfs.open('rb') as f:
            system = f"favoros.trial=usb:{hashlib.file_digest(f, 'sha256').hexdigest()}"
    # An installed system starts as on a PC (QUIET_ARGS in favor-install): no console over the
    # animation nor between two sessions. A trial tells on the screen how it goes.
    told = 'loglevel=6'
    if a.installed and not a.loud:
        told = 'quiet loglevel=0 rd.udev.log_level=0 vt.global_cursor_default=0 fbcon=vc:2-6 udev.log_priority=3'
    # the modules arrive over USB after a minute: drivers keep waiting for each other that long
    cmdline = (f'rdinit=/init console=tty0 {told} log_buf_len=2M panic=30 deferred_probe_timeout=180 '
               f'{extra} {system}')
    ramdisk = initramfs.read_bytes()
    early = Path(__file__).parent / 'devices' / a.board / 'early-firmware'
    if a.firmware and early.is_file():
        base = a.firmware / 'lib/firmware'
        files = [f for l in early.read_text().splitlines() if l and not l.startswith('#') for f in sorted(base.glob(l))]
        if not files:
            raise SystemExit(f'{base} has no firmware of {early}')
        ramdisk = ab.pad(ramdisk) + cpio([(f'lib/firmware/{f.relative_to(base)}', f.read_bytes()) for f in files])
    if a.rescue:
        ramdisk = ab.pad(ramdisk) + cpio([('rescue.sqsh', a.rescue.read_bytes())])
    if a.set:
        for name, image in ab.boot_set(vmlinuz.read_bytes(), ramdisk, dtb, cmdline, SETS[a.board]).items():
            a.output.with_name(f'{name}.img').write_bytes(image)
            print(f'{name}: {len(image) / 1e6:.1f} MB')
        print(cmdline)
        return
    kernel = gzip.compress(vmlinuz.read_bytes(), 9, mtime=0)
    image = ab.boot_image(kernel, ramdisk, dtb, cmdline, partition)
    a.output.write_bytes(image)
    print(f'{a.output}: {len(image) / 1e6:.1f} MB\n{cmdline}')


if __name__ == '__main__':
    main()
