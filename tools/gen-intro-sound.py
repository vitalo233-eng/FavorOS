#!/usr/bin/env python3
"""Soundtrack of the release intro scene (crates/favor-comp/src/release_intro.frag), synthesized
to its timeline: no samples, so it is ours (GPL-3.0).

Writes assets/sounds/release-intro/uno.wav (whole scene) and uno-end.wav (from the skip point,
SKIP_TO in release_intro.rs, for when the person skips).

    python3 tools/gen-intro-sound.py [out-dir]
"""
import os
import sys
import wave

import numpy as np

RATE = 48000
LENGTH = 12.2
SKIP_TO = 9.4
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "..", "assets", "sounds", "release-intro")
rng = np.random.default_rng(1)
N = int(LENGTH * RATE)
T = np.arange(N) / RATE
mix = np.zeros((N, 2))


def hz(name):
    notes = {"C": -9, "C#": -8, "D": -7, "D#": -6, "E": -5, "F": -4, "F#": -3, "G": -2, "G#": -1, "A": 0, "A#": 1, "B": 2}
    return 440.0 * 2 ** ((notes[name[:-1]] + 12 * (int(name[-1]) - 4)) / 12)


def place(sig, at, pan=0.0, gain=1.0):
    """Adds a mono (or stereo) signal at `at` seconds, panned -1 (left) … 1 (right)."""
    i = int(at * RATE)
    if i >= N:
        return
    if sig.ndim == 1:
        l, r = np.cos((pan + 1) * np.pi / 4), np.sin((pan + 1) * np.pi / 4)
        sig = np.stack([sig * l, sig * r], axis=1) * np.sqrt(2)
    n = min(len(sig), N - i)
    mix[i:i + n] += sig[:n] * gain


def env_adsr(n, a, d_rate):
    t = np.arange(n) / RATE
    return (1 - np.exp(-t / max(a, 1e-3))) * np.exp(-t * d_rate)


def lowpass(x, cutoff):
    """One-pole low-pass; `cutoff` may be an array (sweeps)."""
    cutoff = np.broadcast_to(np.asarray(cutoff, dtype=float), x.shape)
    a = np.exp(-2 * np.pi * cutoff / RATE)
    y = np.empty_like(x)
    acc = 0.0
    for i in range(len(x)):
        acc = a[i] * acc + (1 - a[i]) * x[i]
        y[i] = acc
    return y


def bandnoise(dur, f_from, f_to, width=0.6):
    """Noise through a band that sweeps from f_from to f_to (a whoosh)."""
    n = int(dur * RATE)
    x = rng.standard_normal(n)
    f = f_from * (f_to / f_from) ** np.linspace(0, 1, n)
    # Two-pole edges on both sides: a band, not hiss.
    hi = lowpass(lowpass(x, f * (1 + width)), f * (1 + width))
    lo = lowpass(lowpass(x, f * (1 - width * 0.6)), f * (1 - width * 0.6))
    b = hi - lo
    return b / max(np.abs(b).max(), 1e-9)


def bell(freq, dur, decay=2.5, bright=1.0):
    """Glassy chime: inharmonic partials that die faster than the fundamental."""
    t = np.arange(int(dur * RATE)) / RATE
    s = np.sin(2 * np.pi * freq * t) * np.exp(-t * decay)
    for ratio, amp, dk in ((2.0, 0.35, 2.2), (2.76, 0.18 * bright, 3.5), (5.4, 0.08 * bright, 6.0)):
        s += amp * np.sin(2 * np.pi * freq * ratio * t) * np.exp(-t * decay * dk)
    return s * (1 - np.exp(-t / 0.003))


def pad_voice(freq, dur, attack, release_at, release):
    """Warm pad voice: three detuned soft saws (sum of a few harmonics) slowly breathing."""
    t = np.arange(int(dur * RATE)) / RATE
    s = np.zeros_like(t)
    for det in (-0.25, 0.0, 0.3):
        f = freq * 2 ** (det / 12 * 0.1)
        for h in range(1, 6):
            s += np.sin(2 * np.pi * f * h * t + rng.uniform(0, 6.28)) / h ** 1.6
    s *= 0.25 * (1 + 0.15 * np.sin(2 * np.pi * 0.23 * t))
    env = np.clip(t / attack, 0, 1) ** 2 * np.where(t < release_at, 1.0, np.exp(-(t - release_at) / release))
    return s * env


# 0.0–0.8 the screen darkens: a soft falling breath and a low drone coming in.
place(bandnoise(1.4, 1600, 250, 0.4) * env_adsr(int(1.4 * RATE), 0.25, 2.2), 0.0, gain=0.10)
drone = sum(pad_voice(hz(n), 10.4, 2.5, 8.6, 0.9) for n in ("A1", "E2"))
place(drone, 0.2, gain=0.20)

# 0.9–2.2 the star flickers: crystal pings, left and right.
for at, n, pan in ((0.95, "E6", -0.2), (1.22, "B6", 0.25), (1.48, "E7", -0.1), (1.78, "A6", 0.15), (2.05, "C#7", 0.0)):
    place(bell(hz(n), 2.5, decay=2.8), at, pan, gain=0.10)

# 1.7–3.0 the «1» flies in: a rising whoosh and a gliding tone.
rise = bandnoise(1.35, 180, 3800, 0.35) * np.linspace(0, 1, int(1.35 * RATE)) ** 2.2
place(rise, 1.68, gain=0.16)
tg = np.arange(int(1.35 * RATE)) / RATE
glide = np.sin(2 * np.pi * np.cumsum(110 * 2 ** (tg / 1.35 * 1.0)) / RATE) * (tg / 1.35) ** 2
place(glide, 1.68, gain=0.10)

# 3.0 arrival: a deep boom, a bright chord and the shock ring's shimmer.
tb = np.arange(int(2.2 * RATE)) / RATE
boom = np.sin(2 * np.pi * np.cumsum(62 * np.exp(-tb * 1.6) + 30) / RATE) * np.exp(-tb * 2.0) * (1 - np.exp(-tb / 0.004))
place(boom, 3.0, gain=0.55)
for n, pan in (("A3", -0.3), ("C#4", 0.3), ("E4", -0.1), ("A4", 0.1), ("B4", -0.2), ("E5", 0.2)):
    place(bell(hz(n), 3.5, decay=1.1, bright=0.6), 3.0, pan, gain=0.09)
place(bandnoise(1.6, 4200, 2000, 0.3) * env_adsr(int(1.6 * RATE), 0.01, 2.6), 3.0, gain=0.06)

# 2.4–10.3 space: the pad (A major add9) opens with the nebula.
for n, pan in (("A2", 0.0), ("E3", -0.4), ("A3", 0.4), ("B3", -0.2), ("C#4", 0.2), ("E4", 0.0)):
    place(lowpass(pad_voice(hz(n), 8.6, 1.8, 6.8, 0.8), 2600), 2.4, pan, gain=0.07)

# 4.1–5.0 the «1» becomes the «U»: a glassy upward glide.
tm = np.arange(int(1.1 * RATE)) / RATE
morph = np.sin(2 * np.pi * np.cumsum(hz("A5") * 2 ** (tm / 0.9 * 7 / 12)) / RATE) * np.sin(np.pi * np.clip(tm / 1.1, 0, 1)) ** 2
place(morph, 4.1, pan=-0.4, gain=0.06)

# 5.0–7.8 the comet draws U, N, O: swishes travelling left to right, sparks along the way.
sparks = ["A5", "C#6", "E6", "F#6", "A6", "B6"]
for i, (start, pan) in enumerate(((5.0, -0.6), (5.9, 0.0), (6.8, 0.6))):
    sw = bandnoise(1.05, 700 + 200 * i, 2600 + 300 * i, 0.3) * np.sin(np.pi * np.linspace(0, 1, int(1.05 * RATE))) ** 1.5
    place(sw, start, pan, gain=0.07)
    for k in range(4):
        place(bell(hz(sparks[(i * 2 + k) % len(sparks)]), 1.6, decay=3.2), start + 0.12 + k * 0.23, pan + (k - 1.5) * 0.08, gain=0.05)

# 7.3–7.8 a swell into the finished word, 7.8 the word blooms.
place(bandnoise(0.6, 800, 5000, 0.3) * np.linspace(0, 1, int(0.6 * RATE)) ** 3, 7.25, gain=0.06)
for n, pan in (("A4", -0.3), ("C#5", 0.3), ("E5", -0.1), ("A5", 0.1), ("B5", 0.0)):
    place(bell(hz(n), 4.0, decay=0.9, bright=0.8), 7.82, pan, gain=0.075)

# 7.75–8.3 the «FavorOS» letters: soft ascending notes.
for i, n in enumerate(("A6", "B6", "C#7", "E7", "F#7", "A7", "B7")):
    place(bell(hz(n), 1.5, decay=3.0, bright=0.5), 7.75 + i * 0.09, -0.3 + i * 0.1, gain=0.035)

# 9.4–11.3 back to the desktop: a warm resolving low note and a soft rising air.
place(pad_voice(hz("A1"), 2.8, 0.3, 1.2, 0.7) + 0.6 * pad_voice(hz("A2"), 2.8, 0.3, 1.2, 0.7), 9.4, gain=0.16)
place(bandnoise(1.3, 400, 2000, 0.3) * np.sin(np.pi * np.linspace(0, 1, int(1.3 * RATE))) ** 2, 10.2, gain=0.08)

# Space: a long stereo reverb (decaying noise impulse response), mixed with the dry sound.
ir_n = int(3.2 * RATE)
ti = np.arange(ir_n) / RATE
ir = rng.standard_normal((ir_n, 2)) * np.exp(-ti * 2.1)[:, None]
ir[:, 0] = lowpass(ir[:, 0], 5000)
ir[:, 1] = lowpass(ir[:, 1], 5000)
ir /= np.sqrt((ir ** 2).sum(axis=0))
size = 1 << int(np.ceil(np.log2(N + ir_n)))
wet = np.stack([np.fft.irfft(np.fft.rfft(mix[:, c], size) * np.fft.rfft(ir[:, c], size), size)[:N] for c in range(2)], axis=1)
out = mix * 0.75 + wet * 0.8
# Soft top: no hiss above ~9 kHz.
out = np.stack([lowpass(lowpass(out[:, c], 9000), 9000) for c in range(2)], axis=1)
# Gentle limiting and the end of the tail.
out = np.tanh(out * 1.3) / 1.3
out *= np.clip((LENGTH - T) / 0.6, 0, 1)[:, None]
out *= 0.89 / max(np.abs(out).max(), 1e-9)


def write(path, data):
    data = (np.clip(data, -1, 1) * 32767).astype("<i2")
    with wave.open(path, "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(data.tobytes())


os.makedirs(OUT, exist_ok=True)
write(os.path.join(OUT, "uno.wav"), out)
end = out[int(SKIP_TO * RATE):].copy()
end[: int(0.03 * RATE)] *= np.linspace(0, 1, int(0.03 * RATE))[:, None]
write(os.path.join(OUT, "uno-end.wav"), end)
print("written", OUT)
