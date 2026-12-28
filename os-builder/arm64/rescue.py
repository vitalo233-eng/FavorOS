#!/usr/bin/env python3
"""The recovery of a phone: a small system of its own, taken out of the finished one.

  rescue.py --root ROOTFS --board os-builder/arm64/devices/cupid --output rescue.sqsh [--ssh-key FILE]

It lies in the boot image next to the kernel (trial-image.py --installed --rescue) and holds the
program, what it calls, their libraries, fonts, and the drivers and firmware of this one device.
The folder of the board says what these are: rescue-modules, menu-modules (those of them the menu at
the start needs), usb-modules (those it loads to see USB sticks), rescue-firmware (a name may hold *),
rescue-files (more files and programs of the system) and rescue-start, a script that runs before
the drivers load.
--ssh-key opens SSH by that key: for the builder's own device, never for a published image.
"""
import argparse
import os
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

PROGRAMS = ['usr/bin/favor-rescue', 'usr/bin/curl', 'usr/bin/openssl', 'usr/sbin/iw', 'usr/sbin/wpa_supplicant',
            'usr/sbin/e2fsck', 'usr/sbin/mkfs.ext4', 'usr/bin/aplay', 'usr/bin/alsaucm',
            'usr/bin/unsquashfs', 'usr/bin/mksquashfs', 'usr/bin/tar', 'usr/bin/zstd']
FILES = ['etc/favor-release', 'etc/ssl/certs/ca-certificates.crt', 'etc/ssl/openssl.cnf', 'etc/mke2fs.conf', 'etc/fonts',
         'usr/share/fonts/favoros', 'usr/share/sounds/favoros', 'usr/share/alsa/alsa.conf', 'usr/share/alsa/pcm', 'usr/share/alsa/cards',
         'usr/share/alsa/ucm2/ucm.conf', 'usr/share/alsa/ucm2/lib', 'usr/share/alsa/ucm2/common', 'usr/share/alsa/ucm2/codecs',
         'usr/share/fontconfig', 'usr/share/X11/xkb/rules/evdev']
APPLETS = ['sh', 'modprobe', 'cut', 'wc', 'uptime', 'sync', 'find', 'ls', 'cat', 'dmesg', 'ps', 'mount', 'umount', 'ifconfig', 'ip', 'route', 'dd', 'od', 'df', 'kill', 'sleep', 'grep', 'head', 'tail', 'lsmod', 'cp', 'rm', 'uname', 'reboot']
FONTS = ['Inter-Regular.otf', 'Inter-Medium.otf', 'Inter-SemiBold.otf', 'Inter-Bold.otf', 'NotoSans-Regular.ttf', 'NotoSansCJK-Regular.ttc']
LIBS = 'usr/lib/aarch64-linux-gnu'
DHCP = '''#!/bin/sh
case "$1" in
deconfig) ifconfig "$interface" 0.0.0.0 ;;
bound|renew)
    ifconfig "$interface" "$ip" netmask "${subnet:-255.255.255.0}"
    for r in $router; do route add default gw "$r" dev "$interface"; break; done
    : > /run/resolv.conf
    for d in $dns; do echo "nameserver $d" >> /run/resolv.conf; done ;;
esac
'''


def needed(elf):
    out = subprocess.run(['readelf', '-d', elf], capture_output=True, text=True).stdout
    return re.findall(r'\(NEEDED\).*\[(.+)\]', out)


class Rescue:
    def __init__(self, root, to):
        self.root, self.to = root, to

    def find(self, name):
        """`usr/lib/x` may lie in `lib/x`, `usr/sbin/x` in `sbin/x`: the recovery has one place for both."""
        for n in (name, name.removeprefix('usr/')):
            if (self.root / n).exists() or (self.root / n).is_symlink():
                return self.root / n
        raise SystemExit(f'the system has no {name}')

    def take(self, name):
        """A file or a folder with what its links point to."""
        name = re.sub(r'^(bin|sbin|lib)/', r'usr/\1/', name)
        src, dst = self.find(name), self.to / name
        # A folder may be there already with a part of what is in it: a link led to that part.
        if dst.is_symlink() or (dst.exists() and not (dst.is_dir() and src.is_dir())):
            return
        if src.is_symlink():
            dst.parent.mkdir(parents=True, exist_ok=True)
            target = src.readlink()
            dst.symlink_to(target)
            real = target.relative_to('/') if target.is_absolute() else Path(*self.flat((Path(name).parent / target).parts))
            self.take(str(real))
        elif src.is_dir():
            dst.mkdir(parents=True, exist_ok=True)
            for e in sorted(src.iterdir()):
                self.take(f'{name}/{e.name}')
        else:
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)

    @staticmethod
    def flat(parts):
        out = []
        for p in parts:
            out.pop() if p == '..' else out.append(p)
        return out

    def program(self, name):
        self.take(name)
        self.libraries(self.find(name))

    def libraries(self, elf):
        for lib in needed(elf):
            path = f'{LIBS}/{lib}'
            if lib.startswith('ld-linux'):
                path = f'usr/lib/{lib}'
            if not (self.to / path).exists():
                self.program(path)

    def firmware(self, name):
        base = self.find('usr/lib/firmware')
        found = sorted(base.glob(name))
        if not found:
            raise SystemExit(f'the system has no firmware {name}')
        for f in found:
            self.take(f'usr/lib/firmware/{f.relative_to(base)}')

    def file(self, name):
        self.take(name)
        f = self.find(name)
        if f.is_file() and f.open('rb').read(4) == b'\x7fELF':
            self.libraries(f)

    def modules(self, wanted):
        base = next(p for p in self.find('usr/lib/modules').iterdir() if (p / 'modules.dep').is_file())
        dep = dict(line.split(':', 1) for line in (base / 'modules.dep').read_text().splitlines())
        plain = lambda f: Path(f).name.split('.ko')[0].replace('-', '_')
        by_name = {plain(f): f for f in dep}
        builtin = {plain(f) for f in (base / 'modules.builtin').read_text().split()}
        files, rel = set(), f'usr/lib/modules/{base.name}'
        for name in wanted:
            f = by_name.get(plain(name))
            if not f and plain(name) in builtin:
                continue
            if not f:
                raise SystemExit(f'no driver {name} in {base.name}')
            files |= {f, *dep[f].split()}
        for f in files:
            self.take(f'{rel}/{f}')
        names = {plain(f) for f in files}
        out = self.to / rel
        (out / 'modules.dep').write_text(''.join(f'{f}:{dep[f]}\n' for f in sorted(files)))
        alias = [l for l in (base / 'modules.alias').read_text().splitlines() if l.startswith('alias ') and l.split()[-1].replace('-', '_') in names]
        (out / 'modules.alias').write_text('\n'.join(alias) + '\n')
        (out / 'modules.symbols').write_text('')
        return files


def lines(path):
    text = path.read_text() if path.is_file() else ''
    return [l for l in text.splitlines() if l and not l.startswith('#')]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--root', type=Path, required=True)
    p.add_argument('--board', type=Path, required=True)
    p.add_argument('--busybox', type=Path, required=True, help='the one of the first stage')
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--ssh-key', type=Path)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(dir=a.output.parent) as tmp:
        to = Path(tmp) / 'root'
        r = Rescue(a.root, to)
        for d in ['usr/bin', 'usr/sbin', 'usr/lib', 'usr/libexec', 'proc', 'sys', 'dev', 'run', 'tmp', 'etc', 'root', 'var/lib/favoros']:
            (to / d).mkdir(parents=True)
        for d in ['bin', 'sbin', 'lib']:
            (to / d).symlink_to(f'usr/{d}')
        for name in PROGRAMS + (['usr/sbin/dropbear'] if a.ssh_key else []):
            r.program(name)
        shutil.copy2(a.busybox, to / 'usr/bin/busybox')
        r.libraries(a.busybox)
        for name in FILES:
            if (a.root / name).exists():
                r.take(name)
        for applet in APPLETS:
            (to / 'usr/bin' / applet).symlink_to('busybox')
        fonts = [f for f in sorted((a.root / 'usr/share/fonts').rglob('*')) if f.name in FONTS or re.fullmatch(r'NotoSans[A-Z][a-z]+-Regular\.ttf', f.name)]
        for f in fonts:
            r.take(str(f.relative_to(a.root)))
        wanted = lines(a.board / 'rescue-modules')
        drivers = r.modules(wanted)
        (to / 'etc/favor-rescue').mkdir()
        (to / 'etc/favor-rescue/modules').write_text(''.join(f'{m}\n' for m in wanted))
        for name in ['menu-modules', 'usb-modules']:
            some = lines(a.board / name)
            if not set(some) <= set(wanted):
                raise SystemExit(f'{name} names a driver that rescue-modules does not')
            (to / 'etc/favor-rescue' / name).write_text(''.join(f'{m}\n' for m in some))
        for f in lines(a.board / 'rescue-firmware'):
            r.firmware(f)
        for f in lines(a.board / 'rescue-files'):
            r.file(f)
        if (a.board / 'rescue-start').is_file():
            shutil.copy(a.board / 'rescue-start', to / 'etc/favor-rescue/start')
        board = to / 'usr/share/favoros/boot/boards' / a.board.name
        board.mkdir(parents=True)
        shutil.copy2(a.board / 'board.toml', board)
        dhcp = to / 'usr/libexec/favor-rescue-dhcp'
        dhcp.write_text(DHCP)
        dhcp.chmod(0o755)
        (to / 'etc/resolv.conf').symlink_to('/run/resolv.conf')
        (to / 'etc/passwd').write_text('root:x:0:0:root:/root:/bin/sh\nnobody:x:65534:65534:nobody:/:/bin/false\n')
        (to / 'etc/group').write_text('root:x:0:\nnetdev:x:28:\n')
        (to / 'etc/hosts').write_text('127.0.0.1 localhost\n')
        if a.ssh_key:
            (to / 'etc/dropbear').mkdir()
            ssh = to / 'root/.ssh'
            ssh.mkdir(mode=0o700)
            shutil.copy(a.ssh_key, ssh / 'authorized_keys')
            (ssh / 'authorized_keys').chmod(0o600)
        a.output.unlink(missing_ok=True)
        subprocess.run([os.environ.get('FAVOR_MKSQUASHFS', 'mksquashfs'), to, a.output, '-comp', 'xz', '-Xbcj', 'arm64', '-b', '1M', '-noappend', '-quiet', '-all-root', '-no-progress'], check=True)
    print(f'{a.output}: {a.output.stat().st_size / 1e6:.1f} MB, {len(fonts)} fonts, {len(drivers)} drivers')


if __name__ == '__main__':
    main()
