#!/usr/bin/env python3
"""The last frame a Windows program draws in a child window is the one on screen.

  x86_64-w64-mingw32-gcc -O2 -o child-present.exe child-present.c -ld3d11 -ldxgi -lgdi32
  DISPLAY=:0 child-present.py wine child-present.exe        (or: favor-win run ...)

Without os-builder/wine/patches/0153 the screen shows the frame before the last one and the test
fails: in the EVE Online launcher's settings buttons lit up where the pointer had been.
"""
import ctypes
import subprocess
import sys
import time

X = ctypes.CDLL("libX11.so.6")
X.XOpenDisplay.restype = ctypes.c_void_p
X.XGetImage.restype = ctypes.c_void_p
X.XGetImage.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint, ctypes.c_uint, ctypes.c_ulong, ctypes.c_int]
X.XGetPixel.restype = ctypes.c_ulong
X.XGetPixel.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int]

display = X.XOpenDisplay(None)
if not display:
    sys.exit("no X display")


def pixel(window):
    image = X.XGetImage(display, window, 150, 150, 1, 1, 0xFFFFFFFF, 2)
    return X.XGetPixel(image, 0, 0) & 0xFFFFFF if image else None


program = subprocess.Popen(sys.argv[1:], stdout=subprocess.PIPE, text=True)
window, shown, wrong = None, 0, []
for line in program.stdout:
    word, _, value = line.strip().partition(" ")
    if word == "error":
        sys.exit(f"Direct3D: {value}")
    if word == "window":
        window = int(value)
    if word == "shown" and window:
        time.sleep(0.4)
        shown += 1
        seen, want = pixel(window), int(value, 16)
        if seen != want:
            wrong.append(f"frame {shown}: {want:06x} drawn, {seen if seen is None else format(seen, '06x')} on screen")
for line in wrong:
    print(line)
print(f"{shown - len(wrong)} of {shown} frames right")
sys.exit(1 if wrong or not shown else 0)
