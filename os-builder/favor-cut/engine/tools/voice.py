#!/usr/bin/env python3
"""voice.py MODEL.tar.gz OUT.bin: the weights of DeepFilterNet3 (MIT or Apache-2.0) from the authors' ONNX files, as half floats, in the
order in which the network uses them. Only the standard library."""
import struct
import sys
import tarfile


def varint(b, i):
    n = s = 0
    while True:
        c = b[i]
        i += 1
        n |= (c & 127) << s
        s += 7
        if c < 128:
            return n, i


def fields(b):
    i = 0
    while i < len(b):
        key, i = varint(b, i)
        kind = key & 7
        if kind == 0:
            v, i = varint(b, i)
        elif kind == 2:
            n, i = varint(b, i)
            v, i = b[i:i + n], i + n
        else:
            n = 4 if kind == 5 else 8
            v, i = b[i:i + n], i + n
        yield key >> 3, v


def numbers(tensor):
    t = {}
    for a, b in fields(tensor):
        t.setdefault(a, []).append(b)
    if t.get(2) != [1]:  # not floats
        return None, None
    raw = t[9][0] if 9 in t else b"".join(x if isinstance(x, bytes) else struct.pack("<I", x) for x in t.get(4, []))
    return t.get(8, [b""])[0].decode(), struct.unpack(f"<{len(raw) // 4}f", raw)


def tensors(model):
    graph = next(v for k, v in fields(model) if k == 7)
    held, out = {}, []
    for k, v in fields(graph):
        if k == 5:
            name, v = numbers(v)
            if v:
                held[name] = v
        elif k == 1:  # some weights are constants among the steps
            step = list(fields(v))
            if (4, b"Constant") in step:
                for a, b in step:
                    value = next((y for x, y in fields(b) if x == 5), None) if a == 5 else None
                    v = numbers(value)[1] if value else None
                    if v and len(v) > 1:
                        held[next(y for x, y in step if x == 2).decode()] = v
    for k, v in fields(graph):
        if k == 1:
            for a, b in fields(v):
                if a == 1 and b.decode() in held:
                    out.append(held[b.decode()])
    return out


def main(source, target):
    with tarfile.open(source) as t, open(target, "wb") as out:
        for part in ("enc", "erb_dec", "df_dec"):
            name = next(n for n in t.getnames() if n.endswith(f"/{part}.onnx"))
            for v in tensors(t.extractfile(name).read()):
                out.write(struct.pack(f"<{len(v)}e", *v))


main(*sys.argv[1:3])
