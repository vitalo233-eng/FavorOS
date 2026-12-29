#!/usr/bin/env python3
"""A network of ncnn put together from the weights its authors publish, without PyTorch.
  recipe.py write WEIGHTS.npz NETWORK.bin RECIPE   find every weight in the converted network, keep what is not one
  recipe.py make  WEIGHTS.npz RECIPE NETWORK.bin   the same network again, byte for byte"""
# SPDX-License-Identifier: GPL-3.0-or-later
import hashlib, json, sys, zlib
import numpy as np


def lay(a, kind):
    a = np.ascontiguousarray(a).astype("<f4")
    if kind == "<f4": return a.tobytes()
    # The smallest numbers become nothing.
    a = np.where(np.abs(a) < 2.0 ** -14, np.copysign(np.float32(0), a), a)
    # Exactly between two numbers: away from nothing, not to the even one.
    bits = np.ascontiguousarray(a).view("<u4")
    return (bits + ((bits & 0x1fff) == 0x1000)).astype("<u4").view("<f4").astype("<f2").tobytes()


def forms(a):
    """The ways a converter may lay a weight down."""
    parts = [("", a)]
    if a.ndim and a.shape[0] % 3 == 0 and a.shape[0] > 3:  # query, key and value in one
        n = a.shape[0] // 3
        parts += [(f"{i}/3", a[i * n:(i + 1) * n]) for i in range(3)]
    for part, p in parts:
        for turn in ("", "t") if p.ndim == 2 else ("", "s") if p.ndim == 4 else ("",):
            q = p.T if turn == "t" else p.swapaxes(0, 1) if turn == "s" else p
            for kind in ("<f2", "<f4"):
                yield [part, turn, kind], lay(q, kind)


def build(a, how):
    part, turn, kind = how
    if part:
        i, n = int(part[0]), a.shape[0] // 3
        a = a[i * n:(i + 1) * n]
    a = a.T if turn == "t" else a.swapaxes(0, 1) if turn == "s" else a
    return lay(a, kind)


if sys.argv[1] == "write":
    w, net = np.load(sys.argv[2]), open(sys.argv[3], "rb").read()
    found, taken = [], np.zeros(len(net), bool)
    for name in sorted(w.files, key=lambda n: -w[n].size):
        if w[name].size < 32: continue
        for how, raw in forms(w[name]):
            at = net.find(raw)
            while at >= 0 and taken[at:at + len(raw)].any(): at = net.find(raw, at + 1)
            if at >= 0:
                taken[at:at + len(raw)] = True
                found.append((at, len(raw), name, how))
    found.sort()
    steps, rest, at = [], b"", 0
    for pos, size, name, how in found + [(len(net), 0, None, None)]:
        if pos > at:
            steps.append(pos - at)
            rest += net[at:pos]
        if name: steps.append([name, *how])
        at = pos + size
    head = json.dumps({"sha256": hashlib.sha256(net).hexdigest(), "steps": steps}, separators=(",", ":")).encode()
    open(sys.argv[4], "wb").write(len(head).to_bytes(4, "little") + head + zlib.compress(rest, 9))
    print(f"{len(found)} weights, {len(rest)} bytes of its own of {len(net)}")
else:
    w, raw = np.load(sys.argv[2]), open(sys.argv[3], "rb").read()
    n = int.from_bytes(raw[:4], "little")
    head, rest, at, out = json.loads(raw[4:4 + n]), zlib.decompress(raw[4 + n:]), 0, []
    for s in head["steps"]:
        if isinstance(s, int):
            out.append(rest[at:at + s])
            at += s
        else:
            out.append(build(w[s[0]], s[1:]))
    net = b"".join(out)
    if hashlib.sha256(net).hexdigest() != head["sha256"]: sys.exit("recipe.py: the network came out different")
    open(sys.argv[4], "wb").write(net)
