#!/usr/bin/env python3
"""FavorOS system sounds, synthesized: soft glass/marimba tones, short and quiet.

Writes a freedesktop sound theme to assets/sounds/favoros/ (index.theme + stereo/*.wav).
Everything is generated from this file (no samples), so the sounds are ours (GPL-3.0).

    python3 tools/gen-sounds.py [out-dir]
"""
import os
import sys
import wave

import numpy as np

RATE = 48000
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "..", "assets", "sounds", "favoros")


def t_axis(dur):
    return np.arange(int(dur * RATE)) / RATE


def note(freq, dur, decay=3.0, bright=0.35, attack=0.004):
    """A soft, warm mallet tone (felt marimba / muted key): a sine with a quiet octave and a
    touch of fifth that fade faster, a rounded attack and no metallic partials — calm, not a
    ringing bell. `bright` scales the overtones."""
    t = t_axis(dur)
    att = max(attack, 0.006)
    env = (1 - np.exp(-t / att)) * np.exp(-t * decay)
    s = np.sin(2 * np.pi * freq * t)
    s += 0.22 * bright / 0.35 * np.sin(2 * np.pi * freq * 2 * t) * np.exp(-t * decay * 2.5)
    s += 0.06 * bright / 0.35 * np.sin(2 * np.pi * freq * 3 * t) * np.exp(-t * decay * 4.0)
    # A soft wooden «knock» in the first milliseconds gives the note its start without a click.
    s += 0.10 * np.sin(2 * np.pi * freq * 0.5 * t) * np.exp(-t * 60.0)
    return s * env


def lowpass(x, cutoff=3200.0):
    """Gentle one-pole low-pass: takes the edge off the highs."""
    a = np.exp(-2 * np.pi * cutoff / RATE)
    y = np.zeros_like(x)
    acc = 0.0
    for i in range(len(x)):
        acc = (1 - a) * x[i] + a * acc
        y[i] = acc
    return y


def place(buf, sig, at):
    i = int(at * RATE)
    end = min(len(buf), i + len(sig))
    buf[i:end] += sig[: end - i]


def reverb(x, wet=0.10, room=0.25):
    """Small, soft room: a few damped feedback combs + allpass (Schroeder)."""
    out = np.zeros_like(x)
    for d_ms, g in ((29.7, 0.70), (37.1, 0.68), (41.1, 0.66), (43.7, 0.64)):
        d = int(d_ms * RATE / 1000 * (0.6 + room))
        y = np.zeros(len(x) + d)
        lp = 0.0
        for i in range(len(x)):
            fb = y[i]  # y[i] holds y[n - d]
            lp = 0.55 * lp + 0.45 * fb
            y[i + d] = x[i] + g * lp
        out += y[d:d + len(x)]
    out /= 4.0
    for d_ms, g in ((5.0, 0.7), (1.7, 0.7)):
        d = int(d_ms * RATE / 1000)
        y = np.zeros_like(out)
        for i in range(len(out)):
            xd = out[i - d] if i >= d else 0.0
            yd = y[i - d] if i >= d else 0.0
            y[i] = -g * out[i] + xd + g * yd
        out = y
    return x * (1 - wet) + out * wet


def finish(name, mono, level=0.32, width=0.0018, tail=0.25):
    # Names after the folder: only these.
    if sys.argv[2:] and name not in sys.argv[2:]:
        return
    mono = np.concatenate([mono, np.zeros(int(tail * RATE))])
    mono = lowpass(mono)
    mono = reverb(mono)
    # Gentle fade at the very end, normalize to a quiet peak.
    fade = int(0.03 * RATE)
    mono[-fade:] *= np.linspace(1, 0, fade)
    mono = mono / max(1e-9, np.abs(mono).max()) * level
    # Stereo: a hair of delay on the right channel for width.
    d = int(width * RATE)
    left = mono
    right = np.concatenate([np.zeros(d), mono[:-d]]) * 0.96 + mono * 0.04
    pcm = (np.stack([left, right], axis=1) * 32767).astype("<i2")
    path = os.path.join(OUT, "stereo", name + ".wav")
    with wave.open(path, "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(pcm.tobytes())
    print(path, f"{len(mono) / RATE:.2f}s")


def seq(notes, total, **kw):
    """notes: (start_s, freq, gain[, dur])"""
    buf = np.zeros(int(total * RATE))
    for n in notes:
        at, f, g = n[:3]
        dur = n[3] if len(n) > 3 else total - at
        place(buf, g * note(f, dur, **kw), at)
    return buf


def noise_swoosh(dur, f0, f1, level=1.0):
    t = t_axis(dur)
    rng = np.random.default_rng(7)
    n = rng.standard_normal(len(t))
    # Sweeping one-pole band-ish filter.
    out = np.zeros_like(n)
    lo = hi = 0.0
    for i in range(len(n)):
        f = f0 + (f1 - f0) * (i / len(n))
        a = np.exp(-2 * np.pi * f / RATE)
        lo = a * lo + (1 - a) * n[i]
        hi = 0.92 * hi + 0.08 * lo
        out[i] = lo - hi
    env = np.sin(np.pi * np.clip(t / dur, 0, 1)) ** 2
    return out * env * level


C5, D5, E5, F5, G5, A5, B5 = 523.25, 587.33, 659.25, 698.46, 783.99, 880.0, 987.77
C6, E6, G6 = 1046.5, 1318.5, 1567.98
A4, E4, G4 = 440.0, 329.63, 392.0


def main():
    os.makedirs(os.path.join(OUT, "stereo"), exist_ok=True)
    with open(os.path.join(OUT, "index.theme"), "w") as f:
        f.write("[Sound Theme]\nName=FavorOS\nComment=FavorOS system sounds\nInherits=freedesktop\nDirectories=stereo\n\n[stereo]\nOutputProfile=stereo\n")

    # Notes a little lower than before (E4 … E6), short and rounded.
    C4, D4, G4, B4, D5, Fs5 = 261.63, 293.66, 392.0, 493.88, 587.33, 739.99

    # Session: start (rising, settles on an open chord), sign-out and shut-down (falling).
    # desktop-login: tools/gen-login-sound.py (variant C1).
    finish("desktop-logout", seq([(0.00, G5, 0.55), (0.12, D5, 0.6), (0.24, G4, 0.7)], 1.0, decay=3.6), level=0.24, tail=0.25)
    finish("system-shutdown", seq([(0.00, D5, 0.55), (0.14, A4, 0.6), (0.28, D4, 0.75)], 1.2, decay=3.0), level=0.24, tail=0.3)
    # desktop-screen-lock / desktop-screen-unlock: tools/gen-lock-sound.py (lock A, unlock U1).
    # Notification and its relatives (Windows «Notification», «Asterisk», «Question»).
    finish("message-new-instant", seq([(0.0, A5, 0.65), (0.09, E5, 0.6)], 0.55, decay=6.5, bright=0.25), level=0.22)
    finish("message", seq([(0.0, E5, 0.6), (0.08, A5, 0.55)], 0.5, decay=7.0, bright=0.25), level=0.2)
    finish("dialog-information", seq([(0.0, E5, 0.7)], 0.5, decay=6.0, bright=0.25), level=0.22)
    finish("dialog-question", seq([(0.0, D5, 0.65), (0.10, Fs5, 0.6)], 0.55, decay=6.0, bright=0.25), level=0.22)
    # Warning / error: lower and rounder, never harsh (Windows «Exclamation», «Critical Stop»).
    finish("dialog-warning", seq([(0.0, A4, 0.8), (0.12, C5, 0.65)], 0.6, decay=5.0, bright=0.15), level=0.24)
    finish("dialog-error", seq([(0.0, E4, 0.8), (0.10, C4, 0.85)], 0.65, decay=4.5, bright=0.15), level=0.26)
    finish("bell", seq([(0.0, G4, 0.85)], 0.4, decay=8.0, bright=0.2), level=0.2)
    # A call: two bars that rise and settle, with a rest; played over and over.
    bar = [(0.0, D5, 0.7, 1.2), (0.0, D4, 0.5, 1.6), (0.18, Fs5, 0.65, 1.2), (0.36, A5, 0.7, 1.4), (0.72, Fs5, 0.5, 1.0), (0.9, A5, 0.6, 1.6)]
    call = [(t + at, f, g, d) for at in (0.0, 1.45) for t, f, g, d in bar] + [(2.35, D5 * 2, 0.35, 1.6)]
    finish("phone-incoming-call", seq(call, 4.0, decay=2.6, bright=0.35), level=0.5, tail=0.3)
    # Volume step: a tiny soft tick.
    finish("audio-volume-change", seq([(0.0, A5, 1.0)], 0.07, decay=55.0, bright=0.05), level=0.16, tail=0.04)
    # Screenshot: a soft shutter; recording start / stop: a short up / down pair.
    shutter = noise_swoosh(0.06, 3800, 1200, 0.8)
    buf = np.zeros(int(0.3 * RATE))
    place(buf, shutter, 0.0)
    place(buf, 0.3 * note(E5, 0.25, decay=14.0, bright=0.1), 0.045)
    finish("screen-capture", buf, level=0.2, tail=0.08)
    finish("screen-recording-start", seq([(0.0, C5, 0.6), (0.07, E5, 0.6)], 0.35, decay=9.0, bright=0.15), level=0.2)
    finish("screen-recording-stop", seq([(0.0, E5, 0.6), (0.07, C5, 0.6)], 0.35, decay=9.0, bright=0.15), level=0.2)
    # Devices and power (Windows «Device Connect / Disconnect», macOS power chime).
    finish("device-added", seq([(0.0, D5, 0.65), (0.06, A5, 0.6)], 0.35, decay=9.0, bright=0.2), level=0.2)
    finish("device-removed", seq([(0.0, A5, 0.6), (0.06, D5, 0.65)], 0.35, decay=9.0, bright=0.2), level=0.2)
    finish("power-plug", seq([(0.0, C5, 0.6), (0.06, E5, 0.55), (0.12, G5, 0.55)], 0.45, decay=8.0, bright=0.2), level=0.2)
    finish("power-unplug", seq([(0.0, G5, 0.55), (0.06, E5, 0.55), (0.12, C5, 0.6)], 0.45, decay=8.0, bright=0.2), level=0.2)
    finish("battery-low", seq([(0.0, E5, 0.65), (0.18, E5, 0.5)], 0.6, decay=6.0, bright=0.15), level=0.22)
    finish("battery-caution", seq([(0.0, E5, 0.7), (0.16, C5, 0.7), (0.32, A4, 0.75)], 0.85, decay=5.0, bright=0.15), level=0.24)
    # Network connected / lost.
    finish("network-connectivity-established", seq([(0.0, G4, 0.55), (0.08, D5, 0.55)], 0.4, decay=8.0, bright=0.15), level=0.18)
    finish("network-connectivity-lost", seq([(0.0, D5, 0.55), (0.08, G4, 0.55)], 0.4, decay=8.0, bright=0.15), level=0.18)
    # Done (downloads, installs, printing) and the theme switch.
    finish("complete", seq([(0.0, C5, 0.6), (0.07, E5, 0.55), (0.14, G5, 0.5)], 0.55, decay=7.0, bright=0.25), level=0.2)
    finish("theme-change", seq([(0.0, E5, 0.5), (0.05, B5, 0.4)], 0.6, decay=5.0, bright=0.2), level=0.16)
    # Files: moved to the trash (a short paper flick) and emptied (a longer swoosh).
    finish("trash-empty", noise_swoosh(0.4, 500, 2400, 1.0), level=0.17, tail=0.08)
    finish("item-deleted", noise_swoosh(0.16, 900, 2600, 1.0), level=0.14, tail=0.05)

if __name__ == "__main__":
    main()
