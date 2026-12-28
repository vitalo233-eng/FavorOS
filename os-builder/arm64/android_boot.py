"""Android boot images (header v2, or v4 in three partitions) and the device tree a phone's boot loader accepts."""
import gzip
import hashlib
import struct
import subprocess

PAGE = 4096
KERNEL_ADDR, RAMDISK_ADDR, TAGS_ADDR, DTB_ADDR = 0x8000, 0x1000000, 0x100, 0x1F00000
SINK = '/firmware/stock-overlay'


def pad(b):
    return b + b'\0' * (-len(b) % PAGE)


def boot_image(kernel, ramdisk, dtb, cmdline, partition):
    cmd = cmdline.encode()
    if len(cmd) > 511:  # the boot loader drops the extra_cmdline field
        raise SystemExit(f'the command line is {len(cmd)} bytes, at most 511 fit')
    digest = hashlib.sha1()
    for part in (kernel, ramdisk, b'', b'', dtb):
        digest.update(part + struct.pack('<I', len(part)))
    header = struct.pack('<8s10I16s512s32s1024sIQIIQ', b'ANDROID!', len(kernel), KERNEL_ADDR, len(ramdisk), RAMDISK_ADDR,
                         0, 0, TAGS_ADDR, PAGE, 2, 0, b'favoros', cmd, digest.digest(), b'', 0, 0, 1660, len(dtb), DTB_ADDR)
    assert len(header) == 1660
    image = pad(header) + pad(kernel) + pad(ramdisk) + pad(dtb)
    if len(image) >= partition:
        raise SystemExit(f'the image is {len(image)} bytes, the boot partition {partition}')
    return image


def boot_set(kernel, ramdisk, dtb, cmdline, sizes):
    """The same in the three images of header v4, {partition: image}: the kernel as it is, an empty
    generic ramdisk, and everything else. `sizes`: {partition: bytes}."""
    # The trailer alone: the boot loader wants a ramdisk there and puts it after the other one.
    fields = (0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 11, 0)
    empty = b'070701' + b''.join(b'%08X' % f for f in fields) + b'TRAILER!!!\0'
    empty = gzip.compress(empty + b'\0' * (-len(empty) % 4), 9, mtime=0)
    ramdisk += b'\0' * (-len(ramdisk) % 4)
    # What tells this set from another one: the header has no checksum of its own.
    digest = hashlib.sha256()
    for part in (kernel, empty, ramdisk, dtb):
        digest.update(struct.pack('<Q', len(part)) + part)
    cmd = f'{cmdline} favoros.set={digest.hexdigest()[:32]}'.encode()
    if len(cmd) > 1535:
        raise SystemExit(f'the command line is {len(cmd)} bytes, at most 1535 fit')

    def head(k, r, line):
        return pad(struct.pack('<8s4I16xI1536sI', b'ANDROID!', k, r, 0, 1584, 4, line, 0))
    table = struct.pack('<3I32s64x', len(ramdisk), 0, 1, b'')
    vendor = struct.pack('<8s5I2048sI16s2IQ4I', b'VNDRBOOT', 4, PAGE, KERNEL_ADDR, RAMDISK_ADDR, len(ramdisk), b'',
                         TAGS_ADDR, b'', 2128, len(dtb), DTB_ADDR, len(table), 1, len(table), 0)
    assert len(vendor) == 2128 and len(table) == 108
    images = {'boot': head(len(kernel), 0, cmd) + pad(kernel),
              'init_boot': head(0, len(empty), b'') + pad(empty),
              'vendor_boot': pad(vendor) + pad(ramdisk) + pad(dtb) + pad(table)}
    for name, image in images.items():
        # The record of a verifying boot loader goes behind it (avb.py).
        if len(image) + 16 * PAGE > sizes[name]:
            raise SystemExit(f'{name}: the image is {len(image)} bytes, the partition {sizes[name]}')
    return images


def dtbo_entries(data):
    """Overlays of a dtbo partition (table 0xd7b7ab1e)."""
    magic, _, _, size, count, first, _, _ = struct.unpack('>8I', data[:32])
    if magic != 0xD7B7AB1E:
        raise SystemExit('not a dtbo image')
    for i in range(count):
        length, offset = struct.unpack('>2I', data[first + i * size:first + i * size + 8])
        yield data[offset:offset + length]


def nodes(fdt):
    """(path, {property: bytes}) of a flattened tree, children after their parent."""
    magic, _, off, strings = struct.unpack('>4I', fdt[:16])
    if magic != 0xD00DFEED:
        raise SystemExit('not a device tree')
    path, props, out = [], [], []
    while True:
        token, = struct.unpack('>I', fdt[off:off + 4])
        off += 4
        if token == 1:
            end = fdt.index(b'\0', off)
            path.append(fdt[off:end].decode())
            props.append({})
            out.append(('/'.join(path) or '/', props[-1]))
            off = (end + 4) & ~3
        elif token == 2:
            path.pop()
            props.pop()
        elif token == 3:
            length, name = struct.unpack('>2I', fdt[off:off + 8])
            name = fdt[strings + name:fdt.index(b'\0', strings + name)].decode()
            props[-1][name] = fdt[off + 8:off + 8 + length]
            off = (off + 8 + length + 3) & ~3
        elif token == 9:
            return out


def wanted_symbols(overlays):
    """Names the overlays look up in the tree they are applied to."""
    return sorted({n for o in overlays for p, props in nodes(o) if p == '/__fixups__' for n in props})


def absorb_overlays(dtb, names, dtc, keep=None):
    """The boot loader applies the stock overlays to the tree it is given and gives up on a symbol
    that is missing. Every name they use leads to one disabled node, so they apply and change
    nothing of the hardware description. `keep`: names that lead to the real node instead."""
    top, keep = 0, keep or {}
    if set(keep) & set(names):
        raise SystemExit(f'the stock overlays change {sorted(set(keep) & set(names))}')
    for _, props in nodes(dtb):
        if 'phandle' in props:
            top = max(top, struct.unpack('>I', props['phandle'])[0])

    def run(kind_in, kind_out, data):
        return subprocess.run([dtc, '-q', '-I', kind_in, '-O', kind_out, '-'],
                              input=data, capture_output=True, check=True).stdout
    text = run('dtb', 'dts', dtb).decode()
    parent, leaf = SINK.strip('/').split('/')
    text += f'\n/ {{ {parent} {{ {leaf} {{ status = "disabled"; target {{ phandle = <{top + 1:#x}>; }}; }}; }};\n__symbols__ {{\n'
    text += ''.join(f'{n} = "{SINK}/target";\n' for n in names)
    text += ''.join(f'{n} = "{at}";\n' for n, at in keep.items()) + '}; };\n'
    have = dict(nodes(dtb))
    for i, at in enumerate(sorted(set(keep.values()))):
        if 'phandle' not in have[at]:
            text += f'/ {{ {at.strip("/")} {{ phandle = <{top + 2 + i:#x}>; }}; }};\n'
    return run('dts', 'dtb', text.encode())


def without_sink(dtb):
    """The tree without what absorb_overlays() and the overlays put into it."""
    return {p: v for p, v in nodes(dtb)
            if not p.startswith((SINK, '/__symbols__')) and p != SINK.rsplit('/', 1)[0]}
