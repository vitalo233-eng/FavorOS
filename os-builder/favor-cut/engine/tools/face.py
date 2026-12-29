#!/usr/bin/env python3
# face.py OUT.png OPEN(0…1) [DX DY] : a drawn portrait with its eyes open or closed; for the card of Smooth Cut and its test.
# SPDX-License-Identifier: GPL-3.0-or-later
import sys, math
from PIL import Image, ImageDraw, ImageFilter
out, op = sys.argv[1], float(sys.argv[2])
dx, dy = (float(v) for v in (sys.argv[3:5] or (0, 0)))
W, H, K = 1280, 720, 2
im = Image.new("RGB", (W * K, H * K))
for y in range(H * K):
    f = y / (H * K)
    ImageDraw.Draw(im).line([(0, y), (W * K, y)], fill=(int(38 + 150 * f), int(44 + 70 * f), int(92 + 40 * f)))
def layer(paint, blur=0):
    global im
    m = Image.new("L", im.size, 0); c = paint(ImageDraw.Draw(m))
    if blur: m = m.filter(ImageFilter.GaussianBlur(blur * K))
    im.paste(Image.new("RGB", im.size, c), (0, 0), m)
def oval(x, y, rx, ry, c, a=255, blur=0, move=True):
    x, y = (x + dx, y + dy) if move else (x, y)
    layer(lambda d: (d.ellipse([(x - rx) * K, (y - ry) * K, (x + rx) * K, (y + ry) * K], fill=a), c)[1], blur)
def curve(x, y, rx, bend, wide, c, a=255, blur=0.6):
    pts = [((x + dx + rx * t / 20) * K, (y + dy + bend * (1 - (t / 20) ** 2)) * K) for t in range(-20, 21)]
    layer(lambda d: (d.line(pts, fill=a, width=int(wide * K), joint="curve"), c)[1], blur)
oval(1010, 190, 150, 150, (255, 214, 160), 210, 26, False)          # a lamp behind
oval(180, 330, 90, 90, (120, 150, 230), 120, 30, False)
hair, skin, dark = (52, 30, 34), (236, 184, 156), (196, 128, 108)
oval(640, 390, 235, 320, hair)                                       # hair behind
oval(640, 820, 330, 190, (58, 104, 150))                             # shoulders
oval(640, 610, 70, 120, dark, 255, 3)
oval(640, 375, 158, 208, skin, 255, 1.5)
oval(735, 400, 70, 170, dark, 90, 30)                                # shade
oval(560, 455, 42, 26, (240, 140, 128), 110, 14); oval(720, 455, 42, 26, (240, 140, 128), 110, 14)
layer(lambda d: (d.pieslice([(640 + dx - 185) * K, (330 + dy - 205) * K, (640 + dx + 185) * K, (330 + dy + 170) * K], 196, 344, fill=255), hair)[1], 3)
for x in (570, 710):
    curve(x, 312 - 5 * op, 40, -14, 8, hair, 235)                    # brows
    if op > 0.03:
        h = 23 * op
        eye = Image.new("L", im.size, 0); ImageDraw.Draw(eye).ellipse([(x + dx - 36) * K, (362 + dy - h) * K, (x + dx + 36) * K, (362 + dy + h) * K], fill=255)
        ball = Image.new("RGB", im.size, (250, 248, 246)); d = ImageDraw.Draw(ball)
        for r, c in ((21, (46, 96, 120)), (17, (72, 150, 176)), (9, (14, 18, 24))): d.ellipse([(x + dx - r) * K, (362 + dy - r) * K, (x + dx + r) * K, (362 + dy + r) * K], fill=c)
        d.ellipse([(x + dx + 4) * K, (352 + dy) * K, (x + dx + 12) * K, (360 + dy) * K], fill=(255, 255, 255))
        im.paste(ball, (0, 0), eye.filter(ImageFilter.GaussianBlur(K)))
        curve(x, 362, 38, -h - 1, 6, hair)
    else:
        curve(x, 360, 38, 14, 6, hair)
curve(640, 440, 16, 8, 5, dark, 200, 1.5)
curve(640, 505, 48, 16, 11, (196, 78, 88), 255, 1.5)
im.resize((W, H), Image.LANCZOS).save(out)
