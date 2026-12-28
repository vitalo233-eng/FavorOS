#!/usr/bin/env python3
"""Renders the built-in account pictures: assets/avatars/NN.png (256x256, round-ready squares).

    python3 tools/avatars.py [NotoColorEmoji.ttf]

Each picture is an emoji on a soft two-colour gradient with a top glass highlight, in the
FavorOS palette. Settings → Users offers them; the chosen one is copied to system/avatar.png.
"""
import math
import sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter, ImageFont

S = 256
ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "assets/avatars"
font = ImageFont.truetype(sys.argv[1] if len(sys.argv) > 1 else
                          "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf", 109)

SET = [
    ("🦊", "#FDBA74", "#F43F5E"), ("🐼", "#A7F3D0", "#0EA5E9"), ("🦉", "#C4B5FD", "#6366F1"),
    ("🐱", "#FDE68A", "#F97316"), ("🚀", "#38BDF8", "#A855F7"), ("🌸", "#FBCFE8", "#EC4899"),
    ("🎧", "#67E8F9", "#3B82F6"), ("🌊", "#7DD3FC", "#1D4ED8"), ("⚽", "#BBF7D0", "#16A34A"),
    ("🍀", "#D9F99D", "#059669"), ("🐧", "#BAE6FD", "#475569"), ("🦄", "#F5D0FE", "#8B5CF6"),
    ("🐶", "#FED7AA", "#B45309"), ("🌙", "#818CF8", "#1E1B4B"), ("🎮", "#F0ABFC", "#7C3AED"),
    ("☕", "#FDE68A", "#92400E"),
]


def hex2rgb(h):
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4))


def gradient(a, b):
    a, b = hex2rgb(a), hex2rgb(b)
    img = Image.new("RGBA", (S, S))
    px = img.load()
    for y in range(S):
        for x in range(S):
            t = (x + y) / (2 * (S - 1))           # 135° diagonal
            t = t * t * (3 - 2 * t)
            px[x, y] = tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3)) + (255,)
    return img


def render(emoji, a, b):
    img = gradient(a, b)
    # Soft light from the top-left, like the app icons.
    glow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(glow).ellipse((-S * 0.3, -S * 0.45, S * 0.9, S * 0.45), fill=(255, 255, 255, 70))
    img = Image.alpha_composite(img, glow.filter(ImageFilter.GaussianBlur(28)))
    big = Image.new("RGBA", (160, 160), (0, 0, 0, 0))
    ImageDraw.Draw(big).text((8, 8), emoji, font=font, embedded_color=True)
    g = big.crop(big.getbbox())
    k = (S * 0.56) / max(g.size)
    g = g.resize((round(g.width * k), round(g.height * k)), Image.LANCZOS)
    x, y = (S - g.width) // 2, (S - g.height) // 2 + 6
    # Drop shadow under the emoji.
    sh = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    alpha = g.split()[3].point(lambda v: v * 0.35)
    sh.paste((0, 0, 0, 255), (x, y + 8), alpha)
    img = Image.alpha_composite(img, sh.filter(ImageFilter.GaussianBlur(9)))
    img.alpha_composite(g, (x, y))
    return img


OUT.mkdir(parents=True, exist_ok=True)
for i, (e, a, b) in enumerate(SET):
    render(e, a, b).convert("RGB").save(OUT / f"{i + 1:02d}.png", optimize=True)
print(f"{len(SET)} avatars -> {OUT}")
