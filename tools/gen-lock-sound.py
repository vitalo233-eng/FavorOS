#!/usr/bin/env python3
"""FavorOS lock / unlock sounds (desktop-screen-lock, desktop-screen-unlock) and the variants
they were chosen from, in the family of the sign-in sound (tools/gen-login-sound.py): the same
soft click and the same warm chord, short. Deterministic (fixed seed, same order).

    python3 tools/gen-lock-sound.py /tmp/lock-variants
    cp /tmp/lock-variants/lock-A-latch.wav assets/sounds/favoros/stereo/desktop-screen-lock.wav
    cp /tmp/lock-variants/unlock-U1-mirror.wav assets/sounds/favoros/stereo/desktop-screen-unlock.wav

Chosen: lock A (one firm soft click, the lower chord settling quickly) and unlock U1 (its
mirror: a click and the upper part of the chord).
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


TRANSPOSE = 1.0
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



os.makedirs(OUT, exist_ok=True)
# The sign-in chord (F#3 C#4 F4 G#4 A#4).
CHORD = (("F#3", 0.8), ("C#4", 0.6), ("F4", 0.45), ("G#4", 0.4), ("A#4", 0.3))


def chord_tone(dur, attack, decay, notes=CHORD, glide=0.0, glide_time=0.25, cutoff=(1500, 3500)):
    """The sign-in chord as a short soft tone; `glide` in semitones (− down, + up)."""
    t = np.arange(int(dur * RATE)) / RATE
    bend = 2 ** (glide * np.clip(t / glide_time, 0, 1) ** 0.7 / 12)
    out = np.zeros_like(t)
    for n, g in notes:
        f0 = hz(n)
        phase = 2 * np.pi * np.cumsum(f0 * bend) / RATE
        for k, amp in enumerate((1.0, 0.35, 0.12), start=1):
            out += g * amp * np.sin(k * phase + 0.3 * k) * np.exp(-t * decay * (1 + 0.5 * (k - 1)))
    env = 1 - np.exp(-t / attack)
    lp = cutoff[0] + (cutoff[1] - cutoff[0]) * np.exp(-t * 6)
    return lowpass(out * env, lp)


# Pair A «Защёлка»: lock = one firm soft click and a low warm chord that settles quickly;
# unlock = two light clicks and a short breath of the sign-in chord.
dur = 0.5
lock_a = mix([(0.0, click(0.7, 1500, body=0.012)), (0.012, chord_tone(0.45, 0.006, 9.0, notes=CHORD[:3]) * 0.8),
              (0.012, thump(62, 0.25, 0.15))], dur)
finish("lock-A-latch.wav", lock_a, dur, peak=0.36)
dur = 0.55
t = np.arange(int(0.5 * RATE)) / RATE
swell = np.sin(np.pi * np.clip(t / 0.42, 0, 1)) ** 1.4
unlock_a = mix([(0.0, click(0.45, 2100)), (0.045, click(0.38, 1700)),
                (0.05, chord_tone(0.5, 0.03, 2.0) * swell * 0.9)], dur)
finish("unlock-A-latch.wav", unlock_a, dur, peak=0.36)

# Pair B «Тихий»: one soft click each; the chord bends down a little (lock) or up (unlock),
# unlock adds two faint grains.
dur = 0.45
lock_b = mix([(0.0, click(0.5, 1400, body=0.010)), (0.01, chord_tone(0.42, 0.01, 7.0, glide=-2.0, glide_time=0.3) * 0.85)], dur)
finish("lock-B-quiet.wav", lock_b, dur, peak=0.34)
dur = 0.5
unlock_b = mix([(0.0, click(0.5, 2000)), (0.01, chord_tone(0.46, 0.012, 6.0, glide=2.0, glide_time=0.22) * 0.85),
                (0.0, particles(0.5, 2, 0.12, 0.22, 0.10))], dur)
finish("unlock-B-quiet.wav", unlock_b, dur, peak=0.34)
print("done")

# ---- Unlock, round 2: siblings of lock A (firm, short, no slow swell) ----
UPPER = (("C#4", 0.7), ("F4", 0.55), ("G#4", 0.45))

# U1 «Отражение»: lock A mirrored — one soft click, then the upper part of the chord, short.
dur = 0.5
u1 = mix([(0.0, click(0.6, 1900, body=0.011)), (0.012, chord_tone(0.45, 0.006, 8.0, notes=UPPER) * 0.85),
          (0.012, thump(70, 0.2, 0.12))], dur)
finish("unlock-U1-mirror.wav", u1, dur, peak=0.36)

# U2 «Двойной щелчок»: the latch opens (two light clicks), the full chord answers crisply.
dur = 0.5
u2 = mix([(0.0, click(0.45, 1700)), (0.05, click(0.55, 2100, body=0.011)),
          (0.06, chord_tone(0.42, 0.006, 8.5) * 0.85)], dur)
finish("unlock-U2-double.wav", u2, dur, peak=0.36)

# U3 «Подъём»: click, then two quick notes going up (the root, then the fifth with the third).
dur = 0.5
u3 = mix([(0.0, click(0.55, 1800, body=0.011)),
          (0.01, chord_tone(0.3, 0.005, 11.0, notes=(("F#3", 0.8), ("F#4", 0.3))) * 0.8),
          (0.085, chord_tone(0.4, 0.005, 8.0, notes=(("C#4", 0.7), ("F4", 0.5), ("A#4", 0.25))) * 0.85)], dur)
finish("unlock-U3-rise.wav", u3, dur, peak=0.36)
print("done round 2")
