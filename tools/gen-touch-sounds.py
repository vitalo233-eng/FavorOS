#!/usr/bin/env python3
"""Clicks of touches for the FavorOS sound theme: keys of the on-screen keyboard, choices, gestures.

Heard at once, over before the finger is up. Everything is generated from this file (no samples),
so the sounds are ours (GPL-3.0). Needs only the standard library.

    python3 tools/gen-touch-sounds.py [out-dir]
"""
import math
import os
import random
import struct
import sys
import wave

RATE = 48000
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "..", "assets", "sounds", "favoros")


def click(name, body, level, length):
    """`body`: (frequency, gain, decay in seconds). A breath of noise at the start makes it a
    knock and not a beep."""
    rng = random.Random(3)
    soft = 1 - math.exp(-2 * math.pi * 5200.0 / RATE)
    n = int(length * RATE)
    fade = int(0.008 * RATE)
    breath, out = 0.0, []
    for i in range(n):
        t = i / RATE
        breath += soft * (rng.uniform(-1.7, 1.7) - breath)
        s = sum(g * math.sin(2 * math.pi * f * t) * math.exp(-t / d) for f, g, d in body)
        s += 0.5 * breath * math.exp(-t / 0.0012)
        s *= min(1.0, t / 0.0004) * min(1.0, (n - 1 - i) / fade)
        out.append(s)
    top = max(abs(s) for s in out)
    pcm = b"".join(struct.pack("<hh", v, v) for v in (int(s / top * level * 32767) for s in out))
    path = os.path.join(OUT, "stereo", name + ".wav")
    with wave.open(path, "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(pcm)
    print(path)


click("touch-key", [(1750.0, 1.0, 0.0045), (820.0, 0.55, 0.008)], 0.5, 0.035)
click("touch-key-big", [(1180.0, 1.0, 0.006), (560.0, 0.7, 0.011)], 0.55, 0.045)
click("touch-tap", [(1320.0, 1.0, 0.007), (2640.0, 0.18, 0.003), (660.0, 0.35, 0.010)], 0.42, 0.045)
click("touch-toggle", [(1568.0, 1.0, 0.009), (784.0, 0.45, 0.012)], 0.42, 0.055)
click("touch-go", [(880.0, 1.0, 0.014), (1320.0, 0.4, 0.010), (440.0, 0.35, 0.018)], 0.42, 0.08)
