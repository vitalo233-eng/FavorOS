#!/usr/bin/env python3
"""boot_a of the TB323FU with Favor Boot in it (tasks/89).

The boot loader of this tablet takes only the kernel from boot_a and hands it a device tree and a command
line of Android, so the kernel carries its own (boot-kernel.sh) and no ramdisk is passed. What the phones
have in the ramdisk lies here after the kernel, where the boot loader does not look: the kernel's first
stage (initramfs/init, favor_boot) reads it from the partition and hands over to the common one.

  header v4 | kernel (Image.gz) | table | favor-initramfs.cpio.gz | rescue.sqsh      each from a 4 KiB page

The table is one page of text: "FAVORBOOT 1", then "initramfs AT LENGTH" and "rescue AT LENGTH", AT in
pages after the table's own. The header's command line is not read by this kernel; it marks the image as
one of FavorOS for favor-sys (phone_boot::ours), and `favoros.sum=`, of all that follows the header, tells
one image from another (phone_boot::same_head). Not `favoros.set=`: that one is looked for on the command
line of the running system too, where nothing of this header comes (slot_mark.rs). The record for the boot loader comes after (avb.py).

  favor-boot-image.py --kernel Image.gz --initramfs favor-initramfs.cpio.gz --rescue rescue.sqsh \\
      [--firmware DIR] --output boot.img

--firmware: a root with lib/firmware of the tablet, added to Favor Boot (the image's own has none of it).
"""
import argparse
import hashlib
import os
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path

PAGE = 4096
PARTITION = 96 << 20
# The record of avb.py: the vbmeta block and the footer, with room to spare.
RECORD = 4 * PAGE
WORDS = b'favoros.installed=name:userdata'
# What Lenovo's record says of boot (devices/tb323fu/avb): Android 16, patch 2025-06.
OS_VERSION = (16 << 25) | ((2025 - 2000) << 4) | 6


def pad(b):
    return b + b'\0' * (-len(b) % PAGE)


def header(kernel_size, rest):
    words = WORDS + b' favoros.sum=' + hashlib.sha256(rest).hexdigest()[:32].encode()
    h = b'ANDROID!' + struct.pack('<4I', kernel_size, 0, OS_VERSION, 1584) + b'\0' * 16 + struct.pack('<I', 4)
    assert len(words) < 1536
    h += words.ljust(1536, b'\0') + struct.pack('<I', 0)
    assert len(h) == 1584
    return pad(h)


def with_firmware(rescue, firmware, out):
    """Favor Boot with the tablet's firmware below usr/lib/firmware, packed as rescue.py packs it."""
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        root = Path(tmp) / 'root'
        subprocess.run(['unsquashfs', '-q', '-n', '-d', root, rescue], check=True, stdout=subprocess.DEVNULL)
        shutil.copytree(firmware / 'lib/firmware', root / 'usr/lib/firmware', dirs_exist_ok=True)
        packed = Path(tmp) / 'rescue.sqsh'
        subprocess.run([os.environ.get('FAVOR_MKSQUASHFS', 'mksquashfs'), root, packed, '-comp', 'xz', '-Xbcj', 'arm64', '-b', '1M',
                        '-noappend', '-quiet', '-all-root', '-no-progress'], check=True)
        return packed.read_bytes()


def image(kernel, initramfs, rescue):
    if kernel[:2] != b'\x1f\x8b':
        raise SystemExit('the kernel is not a gzip of Image')
    parts, at = [], 0
    for name, data in (('initramfs', initramfs), ('rescue', rescue)):
        parts.append(f'{name} {at} {len(data)}\n')
        at += len(pad(data)) // PAGE
    table = pad(('FAVORBOOT 1\n' + ''.join(parts)).encode())
    rest = pad(kernel) + table + pad(initramfs) + pad(rescue)
    out = header(len(kernel), rest) + rest
    if len(out) + RECORD > PARTITION:
        raise SystemExit(f'{len(out) / 1e6:.1f} MB and the record do not fit into boot_a ({PARTITION >> 20} MiB)')
    return out


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--kernel', type=Path, required=True)
    p.add_argument('--initramfs', type=Path, required=True)
    p.add_argument('--rescue', type=Path, required=True)
    p.add_argument('--firmware', type=Path)
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    rescue = with_firmware(a.rescue, a.firmware, a.output) if a.firmware else a.rescue.read_bytes()
    out = image(a.kernel.read_bytes(), a.initramfs.read_bytes(), rescue)
    a.output.write_bytes(out)
    print(f'{a.output}: {len(out) / 1e6:.1f} MB of {PARTITION / 1e6:.1f}, Favor Boot {len(rescue) / 1e6:.1f} MB')


if __name__ == '__main__':
    main()
