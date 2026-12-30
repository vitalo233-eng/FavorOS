#!/usr/bin/env python3
"""AuraFace from ONNX to ncnn, weights in half precision: convert.py auraface.onnx OUT  -> OUT.param, OUT.bin
Knows only what this network is made of and stops at anything else."""
import struct
import sys


def fields(b):
    i, n = 0, len(b)

    def var():
        nonlocal i
        r = s = 0
        while True:
            c = b[i]
            i += 1
            r |= (c & 127) << s
            s += 7
            if c < 128:
                return r

    while i < n:
        key = var()
        kind = key & 7
        if kind == 0:
            yield key >> 3, var()
        else:
            size = {1: 8, 5: 4}.get(kind) or var()
            yield key >> 3, b[i:i + size]
            i += size


def ints(v):
    if isinstance(v, int):
        return [v]
    out, r, s = [], 0, 0
    for c in v:
        r |= (c & 127) << s
        s += 7
        if c < 128:
            out.append(r)
            r = s = 0
    return out


def text(v):
    return bytes(v).decode()


def node(b):
    n = {"in": [], "out": [], "kind": "", "how": {}}
    for f, v in fields(b):
        if f == 1:
            n["in"].append(text(v))
        elif f == 2:
            n["out"].append(text(v))
        elif f == 4:
            n["kind"] = text(v)
        elif f == 5:
            name, value, many = "", None, []
            for k, x in fields(v):
                if k == 1:
                    name = text(x)
                elif k == 2:
                    value = struct.unpack("<f", x)[0]
                elif k == 3:
                    value = x
                elif k == 8:
                    many += ints(x)
            n["how"][name] = many or value
    return n


def weight(b):
    shape, kind, name, raw = [], 0, "", b""
    for f, v in fields(b):
        if f == 1:
            shape += ints(v)
        elif f == 2:
            kind = v
        elif f == 8:
            name = text(v)
        elif f == 9:
            raw = v
    return name, (shape, kind, raw)


model = memoryview(open(sys.argv[1], "rb").read())
graph = next(v for f, v in fields(model) if f == 7)
nodes = [node(v) for f, v in fields(graph) if f == 1]
weights = dict(weight(v) for f, v in fields(graph) if f == 5)
result = next(text(next(x for k, x in fields(v) if k == 1)) for f, v in fields(graph) if f == 12)

uses = {}
for n in nodes:
    for i in n["in"]:
        uses[i] = uses.get(i, 0) + 1
lines, names, waiting = [], 0, {}
out = open(sys.argv[2] + ".bin", "wb")


def new():
    global names
    names += 1
    return f"b{names}"


def layer(kind, taken, blob, args=""):
    global names
    mine = "in" if kind == "Input" else "out" if blob == result else new()
    names += mine in ("in", "out")
    lines.append(f"{kind} l{len(lines)} {len(taken)} 1 {' '.join(taken + [mine])}{args}")
    if uses.get(blob, 0) > 1:
        waiting[blob] = [new() for _ in range(uses[blob])]
        lines.append(f"Split l{len(lines)} 1 {uses[blob]} {mine} {' '.join(waiting[blob])}")
    else:
        waiting[blob] = [mine]


def count(shape):
    n = 1
    for s in shape:
        n *= s
    return n


def raw(name):
    shape, kind, data = weights[name]
    assert kind == 1 and len(data) == 4 * count(shape), name
    return data


def half(name):
    data = raw(name)
    out.write(struct.pack("<I", 0x01306B47))
    step = 1 << 20
    for at in range(0, len(data), step):
        part = data[at:at + step]
        n = len(part) // 4
        out.write(struct.pack(f"<{n}e", *struct.unpack(f"<{n}f", part)))
    if len(data) // 2 % 4:
        out.write(b"\0\0")


layer("Input", [], next(i for i in nodes[0]["in"] if i not in weights), " 0=112 1=112 2=3")
for n in nodes:
    kind, how = n["kind"], n["how"]
    taken = [waiting[i].pop(0) for i in n["in"] if i not in weights]
    own = [i for i in n["in"] if i in weights]
    shape = weights[own[0]][0] if own else []
    args = ""
    if kind == "Conv":
        (k, k2), (s, s2), pads = how["kernel_shape"], how["strides"], how["pads"]
        assert k == k2 and s == s2 and len(set(pads)) == 1 and how["group"] == 1 and set(how["dilations"]) == {1}
        half(own[0])
        out.write(raw(own[1]))
        name, args = "Convolution", f" 0={shape[0]} 1={k} 3={s} 4={pads[0]} 5=1 6={count(shape)}"
    elif kind == "BatchNormalization":
        for i in (0, 2, 3, 1):
            out.write(raw(own[i]))
        name, args = "BatchNorm", f" 0={shape[0]} 1={how['epsilon']:.8e}"
    elif kind == "PRelu":
        out.write(raw(own[0]))
        name, args = "PReLU", f" 0={count(shape)}"
    elif kind == "Add" and not own:
        name, args = "BinaryOp", " 0=0"
    elif kind == "Flatten":
        name = "Flatten"
    elif kind == "Gemm":
        assert how["transB"] == 1 and how["alpha"] == how["beta"] == 1.0
        half(own[0])
        out.write(raw(own[1]))
        name, args = "InnerProduct", f" 0={shape[0]} 1=1 2={count(shape)}"
    else:
        raise SystemExit(f"unknown: {kind}")
    layer(name, taken, n["out"][0], args)
out.close()
with open(sys.argv[2] + ".param", "w") as f:
    f.write(f"7767517\n{len(lines)} {names}\n" + "\n".join(lines) + "\n")
