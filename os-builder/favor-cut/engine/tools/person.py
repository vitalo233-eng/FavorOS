#!/usr/bin/env python3
# person.py RVM-SOURCES rvm_mobilenetv3.pth OUT-FOLDER : Robust Video Matting (GPL-3.0, Peter Lin and others) as an ncnn model.
# The last step is left to our shader: the network gives eight numbers for every small pixel, with which the full-size picture is cut out.
# Needs torch, torchvision, pnnx. SPDX-License-Identifier: GPL-3.0-or-later
import os, sys
import torch, pnnx
import torch.nn.functional as F
src, weights, out = (os.path.abspath(v) for v in sys.argv[1:4])
sys.path.insert(0, src)
from model import MattingNetwork
from model import decoder

def up(self, x, f, s, r):                       # sides are multiples of 32 here: nothing to cut off
    x = self.upsample(x)
    x = self.conv(torch.cat([x, f, s], dim=1))
    a, b = x.split(self.out_channels // 2, dim=1)
    b, r = self.gru(b, r)
    return torch.cat([a, b], dim=1), r
decoder.UpsamplingBlock.forward = up
def last(self, x, s): return self.conv(torch.cat([self.upsample(x), s], dim=1))
decoder.OutputBlock.forward = last

class Person(torch.nn.Module):
    def __init__(self):
        super().__init__()
        self.net = MattingNetwork("mobilenetv3").eval()
        self.net.load_state_dict(torch.load(weights, map_location="cpu", weights_only=True))
    def forward(self, src, r1, r2, r3, r4):
        n = self.net
        f1, f2, f3, f4 = n.backbone(src)
        hid, r1, r2, r3, r4 = n.decoder(src, f1, f2, f3, n.aspp(f4), r1, r2, r3, r4)
        y = n.project_mat(hid)
        g = n.refiner
        x = torch.cat([src, src.mean(1, keepdim=True)], dim=1)
        mx, my = g.box_filter(x), g.box_filter(y)
        a = g.conv(torch.cat([g.box_filter(x * y) - mx * my, g.box_filter(x * x) - mx * mx, hid], dim=1))
        return torch.cat([a, my - a * mx], dim=1), r1, r2, r3, r4

m = Person().eval()
def inputs(w, h): return tuple(torch.rand(1, c, h // k, w // k) for c, k in ((3, 1), (16, 2), (20, 4), (40, 8), (64, 16)))
if __name__ == "__main__":
    os.makedirs(out + "/tmp", exist_ok=True); os.chdir(out + "/tmp")
    pnnx.export(m, "person.pt", inputs(512, 288), inputs(320, 192), fp16=True)
    for a, b in (("person.ncnn.param", "person.param"), ("person.ncnn.bin", "person.bin")): os.replace(a, os.path.join(out, b))
    print(open(out + "/person.param").read()[:200])
