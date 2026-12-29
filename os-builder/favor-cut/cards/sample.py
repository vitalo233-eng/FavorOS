# SPDX-License-Identifier: GPL-3.0-or-later
"""The picture on the cards of effects: balloons over mountains and a wood at sunset. Drawn here, so it is ours."""
import math, random, sys
w, h = 640, 360
def c(a): return "#%02x%02x%02x" % tuple(int(v) for v in a)
def mix(a, b, k): return tuple(x + (y - x) * k for x, y in zip(a, b))
def poly(pts, fill): return '<polygon fill="%s" points="%s"/>' % (c(fill), " ".join("%.1f,%.1f" % p for p in pts))
def scene(move=0.0, night=False):
    o = ['<svg xmlns="http://www.w3.org/2000/svg" width="640" height="360" viewBox="0 0 640 360"><defs>']
    sky = [(38, 58, 122), (126, 98, 168), (244, 142, 120), (255, 214, 150)] if not night else [(8, 14, 40), (18, 40, 84), (24, 84, 120), (70, 160, 160)]
    o.append('<linearGradient id="s" x1="0" y1="0" x2="0" y2="1">' + "".join('<stop offset="%.2f" stop-color="%s"/>' % (i / 3 * .68, c(v)) for i, v in enumerate(sky)) + "</linearGradient>")
    sun = (255, 244, 214) if not night else (225, 238, 250)
    o.append('<radialGradient id="g"><stop offset="0" stop-color="%s" stop-opacity=".75"/><stop offset="1" stop-color="%s" stop-opacity="0"/></radialGradient></defs>' % (c(sun), c(sun)))
    o.append('<rect width="640" height="360" fill="url(#s)"/>')
    cx, cy, r = w * .70, h * .45, h * .085
    o.append('<circle cx="%f" cy="%f" r="%f" fill="url(#g)"/><circle cx="%f" cy="%f" r="%f" fill="%s"/>' % (cx, cy, 4 * r, cx, cy, r, c(sun)))
    rnd = random.Random(5)
    def ridge(base, high, rough, col, snow=None):
        pts, amp = [(0, base), (w, base - high * .2)], high
        for _ in range(7):
            new = []
            for a, b in zip(pts, pts[1:]): new += [a, ((a[0] + b[0]) / 2, (a[1] + b[1]) / 2 + rnd.uniform(-1, 1) * amp)]
            pts = new + [pts[-1]]; amp *= rough
        o.append(poly(pts + [(w, h), (0, h)], col))
        if snow:
            for a, b in zip(pts, pts[1:]):
                if b[1] > a[1]: o.append(poly([a, b, (b[0] + 2, b[1] + 16), (a[0] - 3, a[1] + 11)], snow))
    A, B, C = ((112, 92, 150), (74, 66, 122), (36, 44, 84)) if not night else ((30, 60, 96), (20, 42, 74), (10, 24, 48))
    ridge(h * .60, h * .16, .5, A, mix(A, (255, 200, 180), .38)); ridge(h * .70, h * .11, .52, B); ridge(h * .81, h * .05, .5, C)
    for i in range(70):
        x, y, t = rnd.uniform(0, w), h * .87 + rnd.uniform(0, h * .16), rnd.uniform(.10, .22) * h
        col = mix((14, 34, 46), (34, 78, 78), rnd.random())
        for k in range(5): o.append(poly([(x, y - t + k * t * .16), (x - t * (.09 + k * .045), y - t + (k + 1.7) * t * .16), (x + t * (.09 + k * .045), y - t + (k + 1.7) * t * .16)], col))
    def balloon(x, y, r, cols):
        x, y, r, n = x * w, y * h, r * h, 9
        side = lambda u: [(x - u * r * math.sin(q), y - r * 1.05 * math.cos(q) * (1 if q < 1.57 else 1.35)) for q in [j * 2.72 / 24 for j in range(25)]]
        for i in range(n):
            o.append(poly(side(math.cos(math.pi * i / n)) + side(math.cos(math.pi * (i + 1) / n))[::-1], mix(cols[i % len(cols)], (20, 10, 40), .34 * i / n)))
        for s in (-1, 1): o.append('<line x1="%f" y1="%f" x2="%f" y2="%f" stroke="#2a1e28"/>' % (x + s * r * .36, y + r * 1.28, x + s * r * .14, y + r * 1.72))
        o.append('<rect x="%f" y="%f" width="%f" height="%f" fill="#784828"/>' % (x - r * .16, y + r * 1.70, r * .32, r * .26))
    balloon(.30 + move, .33, .20, [(235, 64, 72), (255, 206, 84), (250, 244, 230)])
    balloon(.58 + move * .6, .20, .085, [(50, 170, 200), (250, 244, 230)]); balloon(.90 - move, .33, .055, [(255, 160, 60), (150, 60, 160)])
    return "".join(o) + "</svg>"
o = sys.argv[1]
open(o + "/other.svg", "w").write(scene(night=True))
for i in range(40): open(o + "/f%03d.svg" % i, "w").write(scene((i - 20) * .004))
