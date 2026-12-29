#!/usr/bin/env python3
# depth.py DEPTH-ANYTHING-V2-SOURCES depth_anything_v2_vits.pth OUT-FOLDER : Depth Anything V2 Small (Apache-2.0) as an ncnn model for wide pictures;
# upright ones are given to it with other numbers of points. Needs torch, torchvision, pnnx. SPDX-License-Identifier: GPL-3.0-or-later
import os, sys
from unittest.mock import MagicMock
import torch, pnnx
import torch.nn.functional as F
src, weights, out = (os.path.abspath(v) for v in sys.argv[1:4])
sys.modules["cv2"] = MagicMock()
sys.path.insert(0, src)
os.environ["XFORMERS_DISABLED"] = "1"
from depth_anything_v2.dpt import DepthAnythingV2

class Attention(torch.nn.Module):                # said in the words the converter knows
    def __init__(self, a):
        super().__init__()
        self.n, d = a.num_heads, a.qkv.in_features
        self.parts = torch.nn.ModuleList(torch.nn.Linear(d, d) for _ in range(3))
        for i, l in enumerate(self.parts):
            l.weight.data, l.bias.data = a.qkv.weight.data[i * d:(i + 1) * d].clone(), a.qkv.bias.data[i * d:(i + 1) * d].clone()
        self.proj = a.proj
    def forward(self, x, attn_bias=None):
        q, k, v = (l(x).reshape(1, -1, self.n, x.shape[2] // self.n).transpose(1, 2) for l in self.parts)
        return self.proj(F.scaled_dot_product_attention(q, k, v).transpose(1, 2).reshape(1, -1, x.shape[2]))

class Depth(torch.nn.Module):
    def __init__(self, w, h):
        super().__init__()
        self.net = DepthAnythingV2(encoder="vits", features=64, out_channels=[48, 96, 192, 384])
        self.net.load_state_dict(torch.load(weights, map_location="cpu", weights_only=True))
        for b in self.net.pretrained.blocks: b.attn = Attention(b.attn)
        self.net.eval()
        self.pw, self.ph = w // 14, h // 14
        v = self.net.pretrained
        with torch.no_grad():
            x = torch.zeros(1, self.pw * self.ph + 1, 384)
            v.pos_embed = torch.nn.Parameter(v.interpolate_pos_encoding(x, w, h) if False else v.interpolate_pos_encoding(x, h, w))
        v.interpolate_pos_encoding = lambda x, a, b: v.pos_embed
        self.register_buffer("mean", torch.tensor([0.485, 0.456, 0.406]).view(1, 3, 1, 1))
        self.register_buffer("std", torch.tensor([0.229, 0.224, 0.225]).view(1, 3, 1, 1))
    def forward(self, x):
        x = (x - self.mean) / self.std
        f = self.net.pretrained.get_intermediate_layers(x, [2, 5, 8, 11], return_class_token=True)
        return F.relu(self.net.depth_head(f, self.ph, self.pw))
if __name__ == "__main__":
    os.makedirs(out + "/tmp", exist_ok=True); os.chdir(out + "/tmp")
    for name, w, h in (("depth", 518, 294), ("depth_tall", 294, 518)):
        m = Depth(w, h).eval(); x = torch.rand(1, 3, h, w)
        pnnx.export(m, name + ".pt", x, fp16=True)
        y = m(x); print(name, tuple(y.shape), float(y.min()), float(y.max()))
        for e in ("param", "bin"): os.replace(f"{name}.ncnn.{e}", f"{out}/{name}.{e}")
    # Only the places of the points differ: the upright one keeps nothing else of its own.
    a, b, at, n = open(out + "/depth.bin", "rb").read(), open(out + "/depth_tall.bin", "rb").read(), 384 * 4, 778 * 384 * 4
    assert a[:at] == b[:at] and a[at + n:] == b[at + n:]
    open(out + "/depth-tall.bin", "wb").write(b[at:at + n]); os.remove(out + "/depth_tall.bin"); os.replace(out + "/depth_tall.param", out + "/depth-tall.param")
