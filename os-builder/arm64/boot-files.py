#!/usr/bin/env python3
"""Images of Favor Boot for the installer on a computer (crates/favor-boot-installer).

  boot-files.py --boards DIR --version V --output OUT [--before LIST]

DIR is usr/share/favoros/boot/boards of a finished image (phones.sh). OUT gets NAME/PARTITION-SUM.img.gz and
list.json: the devices, and for each its images in the order of writing, the kernel last. A partition whose
boot loader verifies it (PARTITION.avb) gets a whole image with the signature in the last bytes.
devices/NAME/computer.json: `tablet`; `product`, what the boot loader calls the device where that is not
NAME; `unlock`, the maker's page about unlocking it. Devices of the list before that this image has nothing for stay as they are.
"""
import argparse
import gzip
import hashlib
import json
import os
import re

HERE = os.path.dirname(os.path.abspath(__file__))
# Whole partitions; the installer compares them with the device.
SIZES = {"boot": 96 << 20, "init_boot": 8 << 20, "vendor_boot": 96 << 20}
# What the system needs in `userdata`.
ROOM = 24 << 30
FOOTER = 64


def whole(image, tail, size):
    """As phone_boot.rs puts them on the device: the signature after the image, its footer at the very end."""
    if tail[-FOOTER:-FOOTER + 4] != b"AVBf":
        raise SystemExit("a wrong .avb")
    out = image + b"\0" * (-len(image) % 4096) + tail[:-FOOTER]
    if len(out) + FOOTER > size:
        raise SystemExit("an image is larger than its partition")
    return out + b"\0" * (size - len(out) - FOOTER) + tail[-FOOTER:]


def value(text, name):
    m = re.search(rf'^{name} *= *"(.*)"', text, re.M)
    return m.group(1) if m else ""


def main():
    a = argparse.ArgumentParser()
    for n in ("boards", "version", "output"):
        a.add_argument(f"--{n}", required=True)
    a.add_argument("--before")
    a = a.parse_args()
    devices = []
    for board_name in sorted(os.listdir(a.boards)):
        d = os.path.join(a.boards, board_name)
        # A board without Favor Boot in its image has none.
        if not os.path.isfile(os.path.join(d, "board.toml")) or not os.path.isfile(os.path.join(d, "boot.img")):
            continue
        board = open(os.path.join(d, "board.toml"), encoding="utf-8").read()
        more = os.path.join(HERE, "devices", board_name, "computer.json")
        more = json.load(open(more, encoding="utf-8")) if os.path.exists(more) else {}
        os.makedirs(os.path.join(a.output, board_name), exist_ok=True)
        parts = []
        for part in value(board, "with").split() + [value(board, "boot")]:
            data = open(os.path.join(d, f"{part}.img"), "rb").read()
            tail = os.path.join(d, f"{part}.avb")
            signed = os.path.exists(tail)
            if signed:
                data = whole(data, open(tail, "rb").read(), SIZES[part])
            if len(data) > SIZES[part]:
                raise SystemExit(f"{board_name}: {part} is too large")
            sha = hashlib.sha256(data).hexdigest()
            name = f"{board_name}/{part}-{sha[:16]}.img.gz"
            packed = gzip.compress(data, 9, mtime=0)
            open(os.path.join(a.output, name), "wb").write(packed)
            parts.append({"partition": part, "file": name, "packed": len(packed), "size": len(data), "sha256": sha, "whole": signed})
        devices.append({"product": more.get("product", board_name), "name": value(board, "name"), "tablet": bool(more.get("tablet")),
                        **({"unlock": more["unlock"]} if "unlock" in more else {}), "room": ROOM, "parts": parts})
        print(f"  {value(board, 'name')}: " + ", ".join(f"{p['partition']} {p['packed'] >> 20} MiB" for p in parts))
    if not devices:
        raise SystemExit("no device with Favor Boot in this image")
    if a.before:
        here = {d["product"] for d in devices}
        for d in json.load(open(a.before, encoding="utf-8"))["devices"]:
            if d["product"] not in here:
                devices.append(d)
                print(f"  {d['name']}: stays as it was")
    with open(os.path.join(a.output, "list.json"), "w", encoding="utf-8") as f:
        json.dump({"format": 1, "version": a.version, "devices": devices}, f, ensure_ascii=False, indent=1)
        f.write("\n")


if __name__ == "__main__":
    main()
