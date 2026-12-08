#!/usr/bin/env python3
"""Generates seamless-looping OVI Aurora animated GIF backdrops for FavorOS WezTerm.

Outputs compact 288x162 smooth aurora bokeh ribbons (upscaled cleanly by WezTerm)
for both Dark Glass and Light Frost themes so WezTerm matches FavorOS's live OVI Aurora
desktop aesthetic with silky motion and minimal CPU/RAM overhead.
"""

import math
import os
import sys
from PIL import Image


def render_frame(w: int, h: int, phase: float, dark: bool) -> Image.Image:
    # Precompute smooth 1D trigonometric curves so generation of 36 frames takes < 1.5s
    tau = 2.0 * math.pi
    xs = [x / (w - 1) for x in range(w)]
    ys = [y / (h - 1) for y in range(h)]

    # Ribbon vertical centerlines & thicknesses across x (periodic in phase)
    c1 = [0.34 + 0.14 * math.sin(x * 4.2 + phase) + 0.06 * math.cos(x * 7.5 - phase * 2.0) for x in xs]
    c2 = [0.56 + 0.16 * math.cos(x * 3.6 - phase) + 0.05 * math.sin(x * 6.0 + phase * 2.0) for x in xs]
    c3 = [0.74 + 0.12 * math.sin(x * 2.8 + phase * 2.0 + 1.3) for x in xs]

    # Ambient moving radial glow centers
    gx1, gy1 = 0.24 + 0.14 * math.cos(phase), 0.28 + 0.10 * math.sin(phase)
    gx2, gy2 = 0.78 + 0.12 * math.sin(phase + 0.8), 0.68 + 0.12 * math.cos(phase)

    buf = bytearray(w * h * 3)
    idx = 0

    if dark:
        base_r, base_g, base_b = 7.0, 12.0, 26.0
    else:
        base_r, base_g, base_b = 236.0, 243.0, 253.0

    for y in ys:
        dy1_g = (y - gy1) * 1.15
        dy2_g = (y - gy2) * 1.15
        for xi, x in enumerate(xs):
            # Three silky OVI Aurora silk ribbons
            d1 = (y - c1[xi]) / 0.16
            d2 = (y - c2[xi]) / 0.19
            d3 = (y - c3[xi]) / 0.22
            w1 = math.exp(-d1 * d1)
            w2 = math.exp(-d2 * d2)
            w3 = math.exp(-d3 * d3)

            # Soft glowing nebula orbs
            dx1 = x - gx1
            dx2 = x - gx2
            orb1 = math.exp(-(dx1 * dx1 + dy1_g * dy1_g) / 0.14)
            orb2 = math.exp(-(dx2 * dx2 + dy2_g * dy2_g) / 0.16)

            if dark:
                # Cyan (#22D3EE) + Indigo (#6366F1) + Violet (#A855F7) + Emerald shimmer
                r = base_r + w1 * 28.0 + w2 * 76.0 + w3 * 135.0 + orb1 * 20.0 + orb2 * 95.0
                g = base_g + w1 * 175.0 + w2 * 92.0 + w3 * 62.0 + orb1 * 120.0 + orb2 * 52.0
                b = base_b + w1 * 225.0 + w2 * 220.0 + w3 * 225.0 + orb1 * 185.0 + orb2 * 195.0
            else:
                # Soft airy pastel sky/indigo/violet sheen for light frosted glass
                r = base_r - w1 * 38.0 - w2 * 18.0 + w3 * 8.0 - orb1 * 22.0
                g = base_g - w1 * 6.0 - w2 * 22.0 - w3 * 28.0 - orb2 * 18.0
                b = base_b + w1 * 12.0 + w2 * 10.0 + w3 * 10.0

            buf[idx] = 0 if r < 0 else (255 if r > 255 else int(r))
            buf[idx + 1] = 0 if g < 0 else (255 if g > 255 else int(g))
            buf[idx + 2] = 0 if b < 0 else (255 if b > 255 else int(b))
            idx += 3

    return Image.frombytes("RGB", (w, h), bytes(buf))


def build_animation(out_path: str, dark: bool, frames: int = 36, w: int = 420, h: int = 236):
    imgs = []
    for i in range(frames):
        phase = (2.0 * math.pi * i) / frames
        imgs.append(render_frame(w, h, phase, dark))
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    # 24-bit truecolor animated PNG (APNG) -> silky gradients with ZERO 8-bit palette banding!
    imgs[0].save(
        out_path,
        format="PNG",
        save_all=True,
        append_images=imgs[1:],
        duration=48,  # ~21 fps smooth silky aurora drift
        loop=0,
        compress_level=6,
    )
    print(f"Generated {out_path} ({os.path.getsize(out_path) // 1024} KiB, {frames} frames, 24-bit APNG)")


def main():
    out_dir = sys.argv[1] if len(sys.argv) > 1 else "/tmp"
    build_animation(os.path.join(out_dir, "favor-aurora-dark.png"), dark=True)
    build_animation(os.path.join(out_dir, "favor-aurora-light.png"), dark=False)


if __name__ == "__main__":
    main()
