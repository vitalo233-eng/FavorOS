#!/usr/bin/env python3
"""Mouse and keyboard for the QA VM through QMP (absolute tablet, screen 1600x1000 by default).

  input.py click X Y        left click      input.py rclick X Y    right click
  input.py move X Y         move the pointer
  input.py drag X Y X2 Y2   left-button drag     input.py wheel X Y up|down [notches]
  input.py type "text"      type ASCII text (US layout)
  input.py key ret|tab|esc|bksp|up|down|left|right|ctrl-a …   press keys (several allowed)
Environment: QA_SOCK (sockets), QA_W / QA_H (guest screen size).
"""
import json
import os
import socket
import sys
import time

S = os.environ.get("QA_SOCK", "/tmp/favor-qa")
W = int(os.environ.get("QA_W", "1600"))
H = int(os.environ.get("QA_H", "1000"))


class Qmp:
    def __init__(self):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(f"{S}/qmp")
        self.f = self.s.makefile("rw")
        self.f.readline()
        self.cmd("qmp_capabilities")

    def cmd(self, name, **args):
        self.f.write(json.dumps({"execute": name, "arguments": args} if args else {"execute": name}) + "\n")
        self.f.flush()
        while True:
            r = json.loads(self.f.readline())
            if "return" in r or "error" in r:
                return r


def abs_ev(x, y):
    return [{"type": "abs", "data": {"axis": "x", "value": int(x * 32767 / W)}},
            {"type": "abs", "data": {"axis": "y", "value": int(y * 32767 / H)}}]


def btn(b, down):
    return [{"type": "btn", "data": {"button": b, "down": down}}]


KEYS = {"ret": "ret", "enter": "ret", "tab": "tab", "esc": "esc", "bksp": "backspace",
        "up": "up", "down": "down", "left": "left", "right": "right", "space": "spc", "del": "delete"}
SHIFTED = {'!': '1', '@': '2', '#': '3', '$': '4', '%': '5', '^': '6', '&': '7', '*': '8', '(': '9',
           ')': '0', '_': 'minus', '+': 'equal', '{': 'bracket_left', '}': 'bracket_right',
           ':': 'semicolon', '"': 'apostrophe', '<': 'comma', '>': 'dot', '?': 'slash', '~': 'grave_accent', '|': 'backslash'}
PLAIN = {'-': 'minus', '=': 'equal', '[': 'bracket_left', ']': 'bracket_right', ';': 'semicolon',
         "'": 'apostrophe', ',': 'comma', '.': 'dot', '/': 'slash', '`': 'grave_accent', '\\': 'backslash', ' ': 'spc'}


def keycode(ch):
    if ch.isalpha():
        return ([("shift")] if ch.isupper() else []), ch.lower()
    if ch.isdigit():
        return [], ch
    if ch in SHIFTED:
        return ["shift"], SHIFTED[ch]
    if ch in PLAIN:
        return [], PLAIN[ch]
    raise SystemExit(f"cannot type {ch!r}")


def press(q, keys):
    evs = [{"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": k}}} for k in keys]
    evs += [{"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": k}}} for k in reversed(keys)]
    q.cmd("input-send-event", events=evs)
    time.sleep(0.03)


def main():
    a = sys.argv[1:]
    q = Qmp()
    if a[0] in ("drag", "wheel"):
        x, y = int(a[1]), int(a[2])
        q.cmd("input-send-event", events=abs_ev(x, y))
        time.sleep(0.1)
        if a[0] == "wheel":  # wheel X Y up|down [notches]
            for _ in range(int(a[4]) if len(a) > 4 else 3):
                q.cmd("input-send-event", events=btn("wheel-" + a[3], True))
                q.cmd("input-send-event", events=btn("wheel-" + a[3], False))
                time.sleep(0.05)
            return
        x2, y2 = int(a[3]), int(a[4])  # drag X Y X2 Y2
        q.cmd("input-send-event", events=btn("left", True))
        for i in range(1, 13):
            q.cmd("input-send-event", events=abs_ev(x + (x2 - x) * i / 12, y + (y2 - y) * i / 12))
            time.sleep(0.03)
        q.cmd("input-send-event", events=btn("left", False))
        return
    if a[0] in ("click", "rclick", "move"):
        x, y = float(a[1]), float(a[2])
        q.cmd("input-send-event", events=abs_ev(x, y))
        time.sleep(0.05)
        if a[0] != "move":
            b = "left" if a[0] == "click" else "right"
            q.cmd("input-send-event", events=btn(b, True))
            time.sleep(0.05)
            q.cmd("input-send-event", events=btn(b, False))
    elif a[0] == "type":
        for ch in a[1]:
            mods, k = keycode(ch)
            press(q, ["shift"] + [k] if mods else [k])
    elif a[0] == "key":
        for spec in a[1:]:
            parts = spec.split("-")
            keys = [{"ctrl": "ctrl", "alt": "alt", "shift": "shift", "super": "meta_l"}.get(p, KEYS.get(p, p)) for p in parts]
            press(q, keys)
    else:
        print(__doc__)


main()
