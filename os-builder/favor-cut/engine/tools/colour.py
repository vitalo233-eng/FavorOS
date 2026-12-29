#!/usr/bin/env python3
"""colour.py IN.npz OUT.npz : the weights of DDColor (Apache-2.0) as the network of Favor Cut uses them. IN comes from pth.py.
The same network, written plainly: spectral norms and batch norms worked into the weights, positions worked out beforehand, and the last
step done on two channels, not on 256."""
# SPDX-License-Identifier: GPL-3.0-or-later
import sys
import numpy as np


def main(source, target):
    s, o = np.load(source), {}
    f = lambda k: s[k].astype(np.float64)

    def put(k, v):
        o[k] = np.ascontiguousarray(v).astype(np.float32)

    def spectral(k):
        w = f(k + ".weight_orig")
        return w / (f(k + ".weight_u") @ (w.reshape(w.shape[0], -1) @ f(k + ".weight_v")))

    def same(new, old, names=("weight", "bias")):
        for n in names:
            put(f"{new}.{n}", f(f"{old}.{n}"))

    e, d, c = "encoder.arch", "decoder", "decoder.color_decoder"
    for i in range(4):
        same(f"down.{i}." + ("0" if i == 0 else "1"), f"{e}.downsample_layers.{i}." + ("0" if i == 0 else "1"))
        same(f"down.{i}." + ("1.l" if i == 0 else "0.l"), f"{e}.downsample_layers.{i}." + ("1" if i == 0 else "0"))
        same(f"nm.{i}.l", f"{e}.norm{i}")
        for j in range((3, 3, 9, 3)[i]):
            a, b = f"st.{i}.{j}", f"{e}.stages.{i}.{j}"
            same(a + ".d", b + ".dwconv")
            same(a + ".n.l", b + ".norm")
            g = f(b + ".gamma")
            put(a + ".a.weight", f(b + ".pwconv1.weight")[..., None, None])
            put(a + ".a.bias", f(b + ".pwconv1.bias"))
            put(a + ".b.weight", (f(b + ".pwconv2.weight") * g[:, None])[..., None, None])
            put(a + ".b.bias", f(b + ".pwconv2.bias") * g)
    norm = ("weight", "bias", "running_mean", "running_var")
    for i in range(3):
        a, b = f"up.{i}", f"{d}.layers.{i}"
        n = b + ".shuf.conv.1"
        g = f(n + ".weight") / np.sqrt(f(n + ".running_var") + 1e-5)
        put(a + ".s.c.weight", spectral(b + ".shuf.conv.0") * g[:, None, None, None])
        put(a + ".s.c.bias", f(n + ".bias") - f(n + ".running_mean") * g)
        same(a + ".bn", b + ".bn", norm)
        put(a + ".c.weight", spectral(b + ".conv.0"))
        same(a + ".cn", b + ".conv.2", norm)
        put(f"pr.{i}.weight", f(f"{c}.input_proj.{i}.weight"))
        put(f"pr.{i}.bias", f(f"{c}.input_proj.{i}.bias") + f(f"{c}.level_embed.weight")[i])
        z = 16 << i
        at = np.arange(1, z + 1) / (z + 1e-6) * 2 * np.pi
        t = 10000.0 ** (2 * (np.arange(128) // 2) / 128)
        p = at[:, None] / t
        p[:, 0::2], p[:, 1::2] = np.sin(p[:, 0::2]), np.cos(p[:, 1::2])
        put(f"p{i}", np.concatenate([np.repeat(p[:, None], z, 1), np.repeat(p[None], z, 0)], 2).reshape(1, z * z, 256))
    put("last.weight", spectral(d + ".last_shuf.conv.0"))
    put("last.bias", f(d + ".last_shuf.conv.0.bias"))
    put("qe", f(c + ".query_embed.weight")[None])
    put("qf", f(c + ".query_feat.weight")[None])
    for i in range(9):
        for new, old, way in (("ca", "cross", "multihead_attn"), ("sa", "self", "self_attn")):
            b = f"{c}.transformer_{old}_attention_layers.{i}"
            for j, k in enumerate("qkv"):
                put(f"{new}.{i}.{k}.weight", f(f"{b}.{way}.in_proj_weight")[j * 256:j * 256 + 256])
                put(f"{new}.{i}.{k}.bias", f(f"{b}.{way}.in_proj_bias")[j * 256:j * 256 + 256])
            same(f"{new}.{i}.o", f"{b}.{way}.out_proj")
            same(f"{new[0]}n.{i}", b + ".norm")
        b = f"{c}.transformer_ffn_layers.{i}"
        same(f"ff.{i}.0", b + ".linear1")
        same(f"ff.{i}.2", b + ".linear2")
        same(f"fn.{i}", b + ".norm")
    same("dn", c + ".decoder_norm")
    for i in range(3):
        same(f"em.{2 * i}", f"{c}.color_embed.layers.{i}")
    w = spectral("refine_net.0.0")
    put("w", w[None, :, :100, 0, 0])
    put("x.weight", w[:, 100:])
    put("x.bias", f("refine_net.0.0.bias"))
    np.savez(target, **o)


main(*sys.argv[1:3])
