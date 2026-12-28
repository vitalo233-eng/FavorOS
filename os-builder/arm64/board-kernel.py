#!/usr/bin/env python3
"""Puts the kernel of a board into the system image, for favor-init to install it
(crates/favor-sys/src/board_kernel.rs): Image.gz and kernel.json with what it says of itself."""
import argparse
import gzip
import hashlib
import json
import re
from pathlib import Path

ap = argparse.ArgumentParser(description=__doc__)
ap.add_argument('--kernel', type=Path, required=True, help='gzip of the arm64 Image')
ap.add_argument('--sha256', required=True, help='the kernel that was tried on a device')
ap.add_argument('--compatible', required=True)
ap.add_argument('--state-dir', required=True)
ap.add_argument('--state-partition', action='append', required=True)
ap.add_argument('--output', type=Path, required=True)
a = ap.parse_args()

data = a.kernel.read_bytes()
found = hashlib.sha256(data).hexdigest()
if found != a.sha256:
    raise SystemExit(f'{a.kernel}: {found} has not been tried on a device (that was {a.sha256})')
image = gzip.decompress(data)
if image[56:60] != b'ARM\x64':
    raise SystemExit(f'{a.kernel}: not an arm64 kernel')
version = re.search(rb'Linux version [^\n\0]* #\d[^\n\0]*', image)
if not version:
    raise SystemExit(f'{a.kernel}: no version inside')
a.output.mkdir(parents=True, exist_ok=True)
(a.output / 'Image.gz').write_bytes(data)
(a.output / 'kernel.json').write_text(json.dumps({
    'compatible': a.compatible, 'sha256': found, 'version': version[0].decode(),
    'state_partitions': a.state_partition, 'state_dir': a.state_dir}, indent=1) + '\n')
print(f'  + kernel of {a.compatible}: {version[0].decode()}')
