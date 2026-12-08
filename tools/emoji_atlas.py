#!/usr/bin/env python3
"""Renders crates/favor-clip/data/emoji.tsv into a sprite atlas for the emoji panel.

    python3 tools/emoji_atlas.py [NotoColorEmoji.ttf]

Writes crates/favor-clip/ui/emoji-atlas.png: CELL x CELL sprites, COLS per row, in the order
of the TSV (the panel computes the clip rectangle from the index).
"""
import sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

CELL = 64
COLS = 20
ROOT = Path(__file__).resolve().parent.parent
font_path = sys.argv[1] if len(sys.argv) > 1 else "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf"
font = ImageFont.truetype(font_path, 109)
rows = [l.split("\t")[0] for l in (ROOT / "crates/favor-clip/data/emoji.tsv").read_text().splitlines()
        if l.strip() and not l.startswith("#")]
n_rows = (len(rows) + COLS - 1) // COLS
atlas = Image.new("RGBA", (COLS * CELL, n_rows * CELL), (0, 0, 0, 0))
for i, e in enumerate(rows):
    big = Image.new("RGBA", (160, 160), (0, 0, 0, 0))
    ImageDraw.Draw(big).text((8, 8), e, font=font, embedded_color=True)
    box = big.getbbox()
    if not box:
        print("no glyph for", repr(e), file=sys.stderr)
        continue
    g = big.crop(box)
    s = (CELL - 4) / max(g.size)
    g = g.resize((max(1, round(g.width * s)), max(1, round(g.height * s))), Image.LANCZOS)
    x = (i % COLS) * CELL + (CELL - g.width) // 2
    y = (i // COLS) * CELL + (CELL - g.height) // 2
    atlas.alpha_composite(g, (x, y))
out = ROOT / "crates/favor-clip/ui/emoji-atlas.png"
atlas.save(out, optimize=True)
print(f"{len(rows)} emoji -> {out} {atlas.size}")
