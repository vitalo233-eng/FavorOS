#!/usr/bin/env python3
"""Brings into an image every library its programs and plugins are linked against.

    image-libs.py ROOTFS LIBDIR…

ldd is run on what build-image.sh names; plugins copied as whole folders (scanners, cameras,
GStreamer, picture loaders) are not, and a plugin without its library is silently absent. LIBDIR…
are searched in order for what is missing. What is found nowhere is listed; the plugin stays, but
for a GIO module: every GTK program would print "Failed to load module".
"""
import os
import shutil
import struct
import sys


def needed(path):
    """Names in DT_NEEDED of a 64-bit little-endian ELF file, and the folders of its own it looks in."""
    with open(path, "rb") as f:
        head = f.read(64)
        if len(head) < 64 or head[:6] != b"\x7fELF\x02\x01":
            return [], []
        phoff, = struct.unpack_from("<Q", head, 32)
        phsize, phnum = struct.unpack_from("<HH", head, 54)
        f.seek(phoff)
        table = f.read(phsize * phnum)
        loads, dynamic = [], None
        for i in range(phnum):
            kind, _, offset, vaddr, _, filesz = struct.unpack_from("<IIQQQQ", table, i * phsize)
            if kind == 1:
                loads.append((vaddr, offset, filesz))
            elif kind == 2:
                dynamic = (offset, filesz)
        if dynamic is None:
            return [], []
        f.seek(dynamic[0])
        data = f.read(dynamic[1])
        names, paths, strings = [], [], None
        for pos in range(0, len(data) - 15, 16):
            tag, value = struct.unpack_from("<qQ", data, pos)
            if tag == 0:
                break
            if tag == 1:
                names.append(value)
            elif tag == 5:
                strings = value
            elif tag in (15, 29):  # DT_RPATH, DT_RUNPATH
                paths.append(value)
        for vaddr, offset, filesz in loads:
            if strings is not None and vaddr <= strings < vaddr + filesz:
                f.seek(offset + strings - vaddr)
                blob = f.read(filesz - (strings - vaddr))
                text = lambda n: blob[n:blob.index(b"\0", n)].decode()
                return [text(n) for n in names], [d for n in paths for d in text(n).split(":") if d]
    return [], []


def main():
    root, sources = sys.argv[1], sys.argv[2:]
    triplet = os.path.basename(sources[-1])
    libdirs = [f"usr/lib/{triplet}", f"lib/{triplet}", "usr/lib", "lib", "lib64"]
    target = os.path.join(root, libdirs[0])
    # Programs that bring libraries of their own (Wine, Firefox) find them by themselves.
    queue = []
    for top in ("usr/bin", "usr/sbin", "usr/libexec", "usr/lib", "sbin", "bin"):
        for folder, dirs, files in os.walk(os.path.join(root, top)):
            if folder == os.path.join(root, "usr/lib"):
                dirs[:] = [d for d in dirs if d != "favoros"]
            queue += [os.path.join(folder, n) for n in files]
    have = {n for d in libdirs if os.path.isdir(os.path.join(root, d)) for n in os.listdir(os.path.join(root, d))}
    missing, added = {}, []
    while queue:
        path = queue.pop()
        if os.path.islink(path) or not os.path.isfile(path):
            continue
        names, own = needed(path)
        here = os.path.dirname(path)
        own = [here] + [d.replace("${ORIGIN}", here).replace("$ORIGIN", here) if "ORIGIN" in d
                        else os.path.join(root, d.lstrip("/")) for d in own]
        for name in names:
            if name in have or any(os.path.exists(os.path.join(d, name)) for d in own):
                continue
            source = next((os.path.join(d, name) for d in sources if os.path.isfile(os.path.join(d, name))), None)
            if source is None:
                missing.setdefault(name, []).append(os.path.relpath(path, root))
                continue
            shutil.copyfile(source, os.path.join(target, name))
            have.add(name)
            added.append(name)
            queue.append(os.path.join(target, name))
    if added:
        print(f"  + {len(added)} libraries of plugins: {' '.join(sorted(added))}")
    for name, users in sorted(missing.items()):
        for user in [u for u in users if "/gio/modules/" in u]:
            print(f"  - GIO module {os.path.basename(user)} needs {name}, which there is not: removed")
            if os.path.exists(os.path.join(root, user)):
                os.remove(os.path.join(root, user))
            users.remove(user)
        if not users:
            continue
        print(f"  ! no {name} for {', '.join(sorted(users)[:4])}{' …' if len(users) > 4 else ''}", file=sys.stderr)


if __name__ == "__main__":
    main()
