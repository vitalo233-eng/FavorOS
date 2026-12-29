# SPDX-License-Identifier: GPL-3.0-or-later
"""webp pictures of render.py -> jpg for the program, and one sheet to look at."""
import os, sys
from PIL import Image, ImageDraw
src, dst, sheet = sys.argv[1:4]
os.makedirs(dst, exist_ok=True)
names = sorted(f for f in os.listdir(src) if f.endswith(".webp"))
for i in range(0, len(names), 88):
    part = names[i:i + 88]; s = Image.new("RGB", (8 * 200, 11 * 128)); d = ImageDraw.Draw(s)
    for k, n in enumerate(part):
        im = Image.open(src + "/" + n).convert("RGB"); im.save(dst + "/" + n[:-5] + ".jpg", quality=86, optimize=True)
        s.paste(im.resize((200, 112)), (k % 8 * 200, k // 8 * 128)); d.text((k % 8 * 200 + 2, k // 8 * 128 + 113), n[:-5][:32], fill="white")
    s.save("%s%d.png" % (sheet, i // 88))
print(len(names), sum(os.path.getsize(dst + "/" + f) for f in os.listdir(dst)) // 1024, "KiB")
