#!/usr/bin/env python3
"""Joins a Qualcomm firmware split into NAME.mdt and NAME.bNN into the single file the kernel loads.

  pil-squash.py NAME.mdt OUTPUT.mbn
"""
import struct
import sys
from pathlib import Path


def squash(mdt):
    head = mdt.read_bytes()
    if head[:4] != b'\x7fELF':
        raise SystemExit(f'{mdt}: not an ELF file')
    wide = head[4] == 2
    offset, = struct.unpack_from('<Q' if wide else '<I', head, 32 if wide else 28)
    size, count = struct.unpack_from('<2H', head, 54 if wide else 42)
    out, metadata = bytearray(), 0
    for i in range(count):
        at = offset + i * size
        if wide:
            _, flags, start, _, _, length = struct.unpack_from('<2I4Q', head, at)
        else:
            _, start, _, _, length, _, flags = struct.unpack_from('<7I', head, at)
        if not length:
            continue
        part = mdt.with_suffix(f'.b{i:02d}')
        if part.is_file():
            data = part.read_bytes()
        elif flags >> 24 & 7 == 2:  # the hash table: also in the .mdt, after the headers
            data = head[metadata:metadata + length]
        else:
            raise SystemExit(f'{part} is missing')
        if len(data) != length:
            raise SystemExit(f'{part}: {len(data)} bytes, the header says {length}')
        if i == 0:
            metadata = length
        out.extend(b'\0' * (start + length - len(out)))
        out[start:start + length] = data
    return bytes(out)


if __name__ == '__main__':
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    Path(sys.argv[2]).write_bytes(squash(Path(sys.argv[1])))
