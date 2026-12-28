#!/usr/bin/env python3
"""The entry of Favor Cut in the catalogue of our own programs: store.py HERE WORK VERSION OUT (see publish.sh)."""
import hashlib
import json
import os
import re
import subprocess
import sys

HERE, WORK, VERSION, OUT = sys.argv[1:]
FILES = f"{OUT}/favor-cut"
# The first picture is the one on the large card.
PAGES = ["editing", "color", "effects", "audio", "deliver-running"]


def asset(name, **more):
    data = open(f"{FILES}/{name}", "rb")
    return {"url": f"/store/favoros/favor-cut/{name}", "sha256": hashlib.file_digest(data, "sha256").hexdigest(), **more}


def package(arch):
    name = f"favor-cut-{VERSION}-{arch}.tar.zst"
    size = int(subprocess.run(["du", "-sB1", f"{WORK}/pkg/{arch}/favor-cut"], capture_output=True, text=True, check=True).stdout.split()[0])
    return asset(name, size=os.path.getsize(f"{FILES}/{name}"), installed=size)


entry = open(f"{HERE}/favor-cut.desktop").read()
summary = {(m[1] or "en"): m[2] for m in re.finditer(r"^Comment(?:\[(\w+)\])?=(.*)$", entry, re.M)}
shots = {}
for lang in ("en", "ru", "uk"):
    for page in PAGES:
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", f"{WORK}/shots/store/{lang}/{page}.png", "-vf", "scale=1280:-1:flags=lanczos", "-q:v", "2", f"{FILES}/{page}-{lang}.jpg"], check=True)
    shots[lang] = [asset(f"{page}-{lang}.jpg") for page in PAGES]
subprocess.run(["ffmpeg", "-v", "error", "-y", "-width", "256", "-height", "256", "-i", f"{HERE}/overlay/src/favor/favor-cut.svg", "-pix_fmt", "rgba", f"{FILES}/icon.png"], check=True)

app = {
    "id": "favor-cut", "name": "Favor Cut", "version": VERSION, "developer": "FavorOS", "license": "GPL-3.0-or-later", "site": "https://favorcut.pp.ua/",
    "summary": summary, "description": json.load(open(f"{HERE}/store.json")),
    "colors": ["#C0266F", "#4338CA"], "icon": asset("icon.png"), "shots": shots,
    "packages": {arch: package(arch) for arch in ("x86_64", "aarch64")},
}
catalog = f"{OUT}/catalog.json"
others = json.load(open(catalog))["apps"] if os.path.exists(catalog) else []
with open(catalog, "w") as f:
    json.dump({"apps": [app] + [a for a in others if a["id"] != app["id"]]}, f, ensure_ascii=False, indent=1)
print(catalog, VERSION, {a: p["size"] for a, p in app["packages"].items()})
