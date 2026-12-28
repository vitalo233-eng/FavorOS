#!/usr/bin/env python3
"""The record a verifying boot loader looks for at the end of a boot image.

An unlocked boot loader starts an image with a key it does not know, but not one whose record is
broken: with the maker's footer left at the end of the partition and our kernel where it points to,
the whole slot is refused. So the image gets a sound record of its own (Android Verified Boot 1.0:
a hash of the image, signed). The key is made for this one image and thrown away: it proves nothing
and has nothing to protect.

  avb.py --image boot.img --partition boot --rollback 0 [--word favoros.recovery] --output boot.avb

The record goes right after the image (whole blocks of 4096), its last 64 bytes to the very end of
the partition (favor-sys, phone_boot.rs). --word: the word that is added to the command line there.
"""
import argparse
import hashlib
import os
import struct
import subprocess
import tempfile
from pathlib import Path

BITS, RELEASE, BLOCK = 4096, b'favoros', 4096


def up(n, to):
    return -(-n // to) * to


def with_word(image, word):
    """As phone_boot::write_with does it."""
    end = image.index(b'\0', 64)
    if end + 1 + len(word) >= 576:
        raise SystemExit('no room on the command line of the boot image')
    return image[:end] + b' ' + word.encode() + image[end + 1 + len(word):]


def key(folder):
    pem = folder / 'key.pem'
    subprocess.run(['openssl', 'genrsa', '-out', pem, str(BITS)], check=True, capture_output=True)
    text = subprocess.run(['openssl', 'rsa', '-in', pem, '-noout', '-modulus'], check=True, capture_output=True, text=True).stdout
    n = int(text.strip().split('=')[1], 16)
    r = 1 << 32
    public = struct.pack('>II', BITS, r - pow(n, -1, r)) + n.to_bytes(BITS // 8, 'big') + pow(1 << BITS, 2, n).to_bytes(BITS // 8, 'big')
    return pem, public


def prop(key, value):
    body = struct.pack('>QQ', len(key), len(value)) + key + b'\0' + value + b'\0'
    body += b'\0' * (-len(body) % 8)
    return struct.pack('>QQ', 0, len(body)) + body


def record(image, partition, rollback, props=()):
    """What follows the image, and the footer for the end of the partition."""
    name, salt = partition.encode(), os.urandom(32)
    digest = hashlib.sha256(salt + image).digest()
    body = struct.pack('>Q32sIIII60x', len(image), b'sha256', len(name), len(salt), len(digest), 0) + name + salt + digest
    body += b'\0' * (-len(body) % 8)
    descriptor = struct.pack('>QQ', 2, len(body)) + body
    descriptor += b''.join(prop(f'com.android.build.{partition}.{k}'.encode(), v.encode()) for k, v in props)
    with tempfile.TemporaryDirectory() as d:
        pem, public = key(Path(d))
        aux = descriptor + public
        aux += b'\0' * (-len(aux) % 64)
        auth = up(32 + BITS // 8, 64)
        head = struct.pack('>4sIIQQIQQQQQQQQQQQII48s80x', b'AVB0', 1, 0, auth, len(aux), 2, 0, 32, 32, BITS // 8,
                           len(descriptor), len(public), len(descriptor) + len(public), 0, 0, len(descriptor), rollback, 0, 0, RELEASE)
        assert len(head) == 256
        signed = subprocess.run(['openssl', 'dgst', '-sha256', '-sign', pem], input=head + aux, check=True, capture_output=True).stdout
    vbmeta = head + (hashlib.sha256(head + aux).digest() + signed).ljust(auth, b'\0') + aux
    at = up(len(image), BLOCK)
    footer = struct.pack('>4sIIQQQ28x', b'AVBf', 1, 0, len(image), at, len(vbmeta))
    return vbmeta.ljust(up(len(vbmeta), BLOCK), b'\0') + footer


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--image', type=Path, required=True)
    p.add_argument('--partition', required=True)
    p.add_argument('--rollback', type=int, required=True)
    p.add_argument('--word', default='')
    p.add_argument('--prop', action='append', default=[], metavar='NAME=VALUE', help='what the record of the maker says about the partition')
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    image = a.image.read_bytes()
    a.output.write_bytes(record(with_word(image, a.word) if a.word else image, a.partition, a.rollback, [q.split('=', 1) for q in a.prop]))


if __name__ == '__main__':
    main()
