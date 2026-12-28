#!/usr/bin/env python3
"""FavorOS sign-in sound (desktop-login) and the variants it was chosen from: short, warm, not
ringing. Deterministic (fixed seed, every variant consumes it in the same order), so the chosen
file is reproduced exactly.

    python3 tools/gen-login-sound.py /tmp/login-variants
    cp /tmp/login-variants/login-C1-clicks-breath-lower2.wav assets/sounds/favoros/stereo/desktop-login.wav

Chosen: C1, two soft clicks (a latch), then a breath-like swell of a soft major-ninth chord two
whole tones below the first draft, a low body and a few faint glassy grains.
"""
import os
import sys
import wave

import numpy as np

RATE = 48000
OUT = sys.argv[1]
rng = np.random.default_rng(7)


def hz(name):
    notes = {"C": -9, "C#": -8, "D": -7, "D#": -6, "E": -5, "F": -4, "F#": -3, "G": -2, "G#": -1, "A": 0, "A#": 1, "B": 2}
    return 440.0 * 2 ** ((notes[name[:-1]] + 12 * (int(name[-1]) - 4)) / 12)


def lowpass(x, cutoff):
    cutoff = np.broadcast_to(np.asarray(cutoff, dtype=float), x.shape)
    a = np.exp(-2 * np.pi * cutoff / RATE)
    y = np.empty_like(x)
    acc = 0.0
    for i in range(len(x)):
        acc = a[i] * acc + (1 - a[i]) * x[i]
        y[i] = acc
    return y


def soft_voice(freq, dur, attack, decay, harm=(1.0, 0.5, 0.3, 0.16, 0.08, 0.04), detune=0.0):
    """Warm, rounded tone: harmonic partials only (no bell), upper ones fade fast."""
    t = np.arange(int(dur * RATE)) / RATE
    s = np.zeros_like(t)
    for k, amp in enumerate(harm, start=1):
        for d in ((-detune, 0.5), (detune, 0.5)) if detune else ((0.0, 1.0),):
            f = freq * k * 2 ** (d[0] / 1200)
            s += amp * d[1] * np.sin(2 * np.pi * f * t + 0.3 * k) * np.exp(-t * decay * (1 + 0.35 * (k - 1)))
    env = 1 - np.exp(-t / attack)
    return s * env


def room(x, wet=0.12, length=0.9):
    n = int(length * RATE)
    t = np.arange(n) / RATE
    ir = rng.standard_normal(n) * np.exp(-t * 6.5)
    ir = lowpass(ir, 3000)
    ir /= np.sqrt((ir ** 2).sum())
    size = 1 << int(np.ceil(np.log2(len(x) + n)))
    w = np.fft.irfft(np.fft.rfft(x, size) * np.fft.rfft(ir, size), size)[: len(x)]
    return x + wet * w


def finish(name, x, dur, peak=0.42):
    n = int(dur * RATE)
    x = np.pad(x, (0, max(0, n - len(x))))[:n]
    x = room(x)
    fade = int(0.12 * RATE)
    x[-fade:] *= np.linspace(1, 0, fade) ** 2
    x *= peak / np.abs(x).max()
    # Slight stereo width: a few samples of delay on one side.
    d = int(0.0012 * RATE)
    st = np.stack([x, np.concatenate([np.zeros(d), x[:-d]])], axis=1)
    with wave.open(os.path.join(OUT, name), "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes((np.clip(st, -1, 1) * 32767).astype("<i2").tobytes())


def mix(parts, dur):
    out = np.zeros(int(dur * RATE))
    for at, sig in parts:
        i = int(at * RATE)
        n = min(len(sig), len(out) - i)
        out[i:i + n] += sig[:n]
    return out


os.makedirs(OUT, exist_ok=True)

# A. «Тёплый аккорд»: one soft chord that blooms (filter opens) and settles. Fmaj9 voicing.
dur = 1.25
chord = sum(soft_voice(hz(n), dur, attack=0.035, decay=2.6, detune=4.0) * g
            for n, g in (("F3", 0.8), ("C4", 0.65), ("E4", 0.55), ("A4", 0.5), ("G4", 0.35), ("C5", 0.3), ("E5", 0.18)))
t = np.arange(len(chord)) / RATE
a = lowpass(chord, 1400 + 4600 * (1 - np.exp(-t / 0.10)) * np.exp(-t * 0.8))
finish("login-A-warm-chord.wav", a, dur)

# B. «Два тона»: a low warm note, then its fifth and octave a moment later — up, calm.
dur = 1.2
b = mix([
    (0.00, soft_voice(hz("D4"), dur, 0.012, 3.2, detune=3.0) * 0.9),
    (0.00, soft_voice(hz("D3"), dur, 0.02, 3.0, harm=(1.0, 0.1)) * 0.5),
    (0.11, soft_voice(hz("A4"), dur, 0.012, 3.4, detune=3.0) * 0.7),
    (0.11, soft_voice(hz("D5"), dur, 0.015, 3.6, detune=3.0) * 0.5),
    (0.11, soft_voice(hz("F#5"), dur, 0.02, 4.0, harm=(1.0, 0.2)) * 0.22),
], dur)
b = lowpass(b, 6000)
finish("login-B-two-tones.wav", b, dur)

# C. «Вздох»: an airy swell — a soft major-ninth pad rising in and fading, a hint of breath.
dur = 1.1
t = np.arange(int(dur * RATE)) / RATE
swell = np.sin(np.pi * np.clip(t / 0.95, 0, 1)) ** 1.6
pad = sum(soft_voice(hz(n), dur, 0.05, 0.6, harm=(1.0, 0.25, 0.08), detune=6.0) * g
          for n, g in (("A#3", 0.8), ("F4", 0.6), ("A4", 0.45), ("C5", 0.4), ("D5", 0.3)))
breath = lowpass(lowpass(rng.standard_normal(len(t)), 1500), 1500) * 0.035
c = lowpass((pad + breath) * swell, 1600 + 4400 * swell)
finish("login-C-breath.wav", c, dur, peak=0.38)
print("done")


# ---- «Вздох» with clicks and more life ----
TRANSPOSE = 2 ** (-4 / 12)  # two whole tones lower than the first «Вздох»
def click(level=1.0, tone=1900.0, body=0.010):
    """Soft tactile click: a tiny filtered tick plus a short wooden «tock» (no sharp edge)."""
    n = int(0.05 * RATE)
    t = np.arange(n) / RATE
    tick = rng.standard_normal(n) * np.exp(-t / 0.0009)
    tick = lowpass(tick, 4500) - lowpass(tick, 900)
    tock = np.sin(2 * np.pi * tone * t) * np.exp(-t / body) * (1 - np.exp(-t / 0.0004))
    s = 0.6 * tick / max(np.abs(tick).max(), 1e-9) + 0.5 * tock
    return s * level


def thump(freq=70.0, dur=0.35, level=1.0):
    """Low soft body under the chord (felt more than heard)."""
    t = np.arange(int(dur * RATE)) / RATE
    f = freq * (1 + 0.25 * np.exp(-t / 0.04))
    return np.sin(2 * np.pi * np.cumsum(f) / RATE) * np.exp(-t * 9) * (1 - np.exp(-t / 0.006)) * level


def particles(dur, count, lo, hi, level):
    """Faint, very short glassy grains: life, not ringing (die in ~25 ms, low-passed)."""
    out = np.zeros(int(dur * RATE))
    notes = [hz(n) * TRANSPOSE for n in ("F5", "A5", "C6", "D6", "F6")]
    for _ in range(count):
        at = rng.uniform(lo, hi)
        f = notes[rng.integers(len(notes))]
        n = int(0.06 * RATE)
        t = np.arange(n) / RATE
        g = np.sin(2 * np.pi * f * t) * np.exp(-t / 0.018) * (1 - np.exp(-t / 0.002))
        i = int(at * RATE)
        m = min(n, len(out) - i)
        out[i:i + m] += g[:m] * rng.uniform(0.5, 1.0)
    return lowpass(out, 5000) * level


def breath_pad(dur, swell_end):
    t = np.arange(int(dur * RATE)) / RATE
    swell = np.sin(np.pi * np.clip(t / swell_end, 0, 1)) ** 1.6
    pad = sum(soft_voice(hz(n) * TRANSPOSE, dur, 0.05, 0.6, harm=(1.0, 0.25, 0.08), detune=6.0) * g
              for n, g in (("A#3", 0.8), ("F4", 0.6), ("A4", 0.45), ("C5", 0.4), ("D5", 0.3)))
    br = lowpass(lowpass(rng.standard_normal(len(t)), 1500), 1500) * 0.035
    return lowpass((pad + br) * swell, 1600 + 4400 * swell), swell


# C1: two soft clicks (like a latch opening), then the breath swells, a low thump under it and a
# few faint grains as it blooms.
dur = 1.2
pad, sw = breath_pad(dur - 0.06, 0.95)
c1 = mix([
    (0.000, click(0.55, 2100)),
    (0.055, click(0.42, 1650)),
    (0.06, pad),
    (0.10, thump(68, 0.4, 0.55)),
    (0.0, particles(dur, 7, 0.22, 0.62, 0.10)),
], dur)
finish("login-C1-clicks-breath-lower2.wav", c1, dur, peak=0.4)

# C2: a soft rhythmic «ignition» — three clicks speeding up, the breath swells on the third,
# grains ripple across the top and settle.
dur = 1.25
pad, sw = breath_pad(dur - 0.13, 0.95)
c2 = mix([
    (0.000, click(0.35, 1500)),
    (0.075, click(0.45, 1800)),
    (0.125, click(0.6, 2200, body=0.014)),
    (0.13, pad),
    (0.13, thump(62, 0.45, 0.6)),
    (0.0, particles(dur, 11, 0.25, 0.85, 0.09)),
], dur)
finish("login-C2-ignition-lower2.wav", c2, dur, peak=0.4)
print("done C")
