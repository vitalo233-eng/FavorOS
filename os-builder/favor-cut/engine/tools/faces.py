#!/usr/bin/env python3
# faces.py face_detection_yunet_2023mar.onnx OUT-BASE : YuNet (MIT, Shiqi Yu) as an ncnn model for a picture of any size. Needs onnx.
# SPDX-License-Identifier: GPL-3.0-or-later
import struct, sys, onnx, numpy as np
from onnx import numpy_helper as nh
g = onnx.load(sys.argv[1]).graph
W = {t.name: nh.to_array(t) for t in g.initializer}
for n in g.node:
    if n.op_type == "Constant": W[n.output[0]] = nh.to_array(n.attribute[0].t)
alias, lines, raw = {}, [], open(sys.argv[2] + ".bin", "wb")
real = lambda b: real(alias[b]) if b in alias else b
def at(n): return {a.name: onnx.helper.get_attribute_value(a) for a in n.attribute}
for n in g.node:
    a, i, o = at(n), [real(x) for x in n.input], n.output[0]
    if n.op_type == "Conv":
        w, b, k = W[n.input[1]], W[n.input[2]] if len(n.input) > 2 else None, a.get("group", 1)
        kind = "Convolution" if k == 1 else "ConvolutionDepthWise"
        s = f"0={w.shape[0]} 1={w.shape[3]} 11={w.shape[2]} 3={a['strides'][0]} 4={a['pads'][0]} 5={int(b is not None)} 6={w.size}" + ("" if k == 1 else f" 7={k}")
        d = w.astype("<f2").tobytes()
        raw.write(struct.pack("<I", 0x01306B47) + d + b"\0" * (-len(d) % 4) + (b.astype("<f4").tobytes() if b is not None else b""))
        lines.append((kind, i[:1], o, s))
    elif n.op_type == "Relu": lines.append(("ReLU", i, o, ""))
    elif n.op_type == "Sigmoid": lines.append(("Sigmoid", i, o, ""))
    elif n.op_type == "Add": lines.append(("BinaryOp", i, o, "0=0"))
    elif n.op_type == "MaxPool": lines.append(("Pooling", i, o, f"0=0 1={a['kernel_shape'][0]} 2={a['strides'][0]} 5=1"))
    elif n.op_type == "Resize": lines.append(("Interp", i[:1], o, "0=1 1=2.0 2=2.0"))
    elif n.op_type in ("Transpose", "Reshape"): alias[o] = i[0]
    elif n.op_type != "Constant": sys.exit("unknown " + n.op_type)
final = {real(o.name): o.name for o in g.output}
uses = {}
for l in lines:
    for x in l[1]: uses[x] = uses.get(x, 0) + 1
out, taken, blobs = [], {}, 0
def split(b):
    global blobs
    if uses.get(b, 0) > 1:
        out.append(f"Split s_{len(out)} 1 {uses[b]} {b} " + " ".join(f"{b}_{k}" for k in range(uses[b]))); blobs += uses[b]
def take(b):
    if uses[b] == 1: return b
    taken[b] = taken.get(b, -1) + 1
    return f"{b}_{taken[b]}"
name = g.input[0].name
out.append(f"Input in 0 1 {name}"); blobs += 1; split(name)
for kind, i, o, s in lines:
    out.append(f"{kind} l{len(out)} {len(i)} 1 {' '.join(take(x) for x in i)} {final.get(o, o)} {s}".rstrip()); blobs += 1; split(o)
open(sys.argv[2] + ".param", "w").write(f"7767517\n{len(out)} {blobs}\n" + "\n".join(out) + "\n")
