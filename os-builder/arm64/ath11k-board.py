#!/usr/bin/env python3
"""Adds board data to an ath11k board-2.bin: every other entry stays as it is.

    ath11k-board.py OUT DATA NAME [BASE]
    ath11k-board.py --root ROOT

BASE is an existing board-2.bin (plain or .zst); without it OUT has the one entry.
--root: a device brings its data as lib/firmware/ath11k/CHIP/VERSION/boards/NAME; each goes into the
board-2.bin.zst next to that folder, and the folder is removed.
Container: "QCA-ATH11K-BOARD\\0" padded to 4, then elements of u32 type, u32 length and data padded
to 4. A board element (type 0) holds its names (type 0) and its data (type 1).
"""
import shutil
import struct
import subprocess
import sys
from pathlib import Path

MAGIC = b"QCA-ATH11K-BOARD\0"


def pad(b):
    return b + b"\0" * (-len(b) % 4)


def ie(kind, data):
    return struct.pack("<II", kind, len(data)) + pad(data)


def elements(b):
    at = 0
    while at + 8 <= len(b):
        kind, size = struct.unpack_from("<II", b, at)
        if at + 8 + size > len(b):
            sys.exit("board-2.bin: an element is longer than the file")
        yield kind, b[at + 8:at + 8 + size]
        at += 8 + size + (-size % 4)


def names(board):
    return [d.decode() for k, d in elements(board) if k == 0]


def add(base, name, data):
    if base and not base.startswith(MAGIC):
        sys.exit("not an ath11k board-2.bin")
    head = base[:20] or pad(MAGIC)
    old = [(k, d) for k, d in elements(base[len(head):])] if base else []
    if any(k == 0 and name in names(d) for k, d in old):
        sys.exit(f"{name}: is there already")
    return head + b"".join(ie(k, d) for k, d in old) + ie(0, ie(0, name.encode()) + ie(1, data))


def read(path):
    if str(path).endswith(".zst"):
        return subprocess.run(["zstd", "-dcq", str(path)], check=True, stdout=subprocess.PIPE).stdout
    return open(path, "rb").read()


def into_root(root):
    for folder in sorted(Path(root).glob("lib/firmware/ath11k/*/*/boards")):
        to = folder.parent / "board-2.bin.zst"
        b = read(to) if to.is_file() else b""
        for f in sorted(folder.iterdir()):
            b = add(b, f.name, f.read_bytes())
            print(f"{to}: {f.name}")
        # The kernel refuses a file that does not say how long its contents are; from a pipe zstd has to be told.
        packed = subprocess.run(["zstd", "-19", "-cq", f"--stream-size={len(b)}"], input=b, check=True, stdout=subprocess.PIPE).stdout
        to.unlink(missing_ok=True)
        to.write_bytes(packed)
        shutil.rmtree(folder)


def main():
    if sys.argv[1:2] == ["--root"]:
        return into_root(sys.argv[2])
    out, data, name, *rest = sys.argv[1:]
    base = read(rest[0]) if rest else b""
    done = add(base, name, open(data, "rb").read())
    open(out, "wb").write(done)
    print(f"{out}: {sum(1 for k, _ in elements(done[20:]) if k == 0)} boards")


if __name__ == "__main__":
    main()
