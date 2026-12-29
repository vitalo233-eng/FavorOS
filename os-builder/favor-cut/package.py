#!/usr/bin/env python3
"""Favor Cut as one folder that runs on any FavorOS of its processor: package.py ROOT ARCH VERSION OUT

ROOT    system the editor was built in or for, with /opt/favor-cut
ARCH    x86_64 | aarch64
OUT     the package is written there: favor-cut-VERSION-ARCH.tar.zst

The package brings its libraries along, so an update of the system does not break it. What belongs to the system and has
to fit it, the C library, the drivers of graphics cards, windows and sound, is taken from there (SYSTEM).
Runs inside the build root: needs patchelf, llvm-readelf, llvm-strip and zstd.
"""
import glob
import os
import re
import shutil
import subprocess
import tempfile
import sys

ROOT, ARCH, VERSION, OUT = sys.argv[1].rstrip("/"), sys.argv[2], sys.argv[3], sys.argv[4]
TRIPLE = f"{ARCH}-linux-gnu"
OPT = f"{ROOT}/opt/favor-cut"
QT = f"{ROOT}/usr/lib/{TRIPLE}/qt6"

SYSTEM = re.compile(r"""^(ld-linux.*|lib(c|m|dl|rt|pthread|util|resolv|mvec|nsl|anl|BrokenLocale|stdc\+\+|gcc_s
    |GL|GLX|GLdispatch|EGL|OpenGL|GLESv2|vulkan|OpenCL|drm|gbm|va|va-drm|va-x11|va-wayland|vdpau
    |wayland-(client|cursor|egl|server)|X11|X11-xcb|Xau|Xcursor|Xdamage|Xdmcp|Xext|Xfixes|Xi|Xinerama|Xrandr|Xrender|Xtst|Xss|xcb
    |pulse|pulsecommon.*|pulse-simple|pipewire-0\.3|asound|jack|SDL2-2\.0|dbus-1|systemd|udev|fontconfig|freetype|xkbcommon|expat|z))\.so[.\d]*$""", re.X)
# Effects that pull in tens of megabytes for a face detector of 2010 or for scopes the editor has itself.
FREI0R_NOT = {"facebl0r.so", "facedetect.so", "rgbparade.so", "vectorscope.so"}
QT_PLUGINS = ["platforms/libqwayland*.so", "platforms/libqxcb.so", "platforms/libqoffscreen.so", "imageformats/*.so", "iconengines/*.so", "multimedia/*.so", "tls/*.so",
              "platforminputcontexts/*.so", "wayland-*client/*.so", "wayland-shell-integration/*.so", "xcbglintegrations/*.so", "networkinformation/*.so",
              "kf6/kio/*.so", "kf6/kirigami/**/*.so", "kf6/kwindowsystem/*.so", "kf6/ktranscript.so", "kiconthemes6/**/*.so"]
QML_NOT = ("jsroot.qmltypes", "Qt/labs/StyleKit", "QtQuick/Controls/Imagine", "QtQuick/Controls/Material", "QtQuick/Controls/Universal", "QtQuick/Controls/FluentWinUI3",
           "QtQuick3D", "QtTest", "QtWayland", "QtQuick/tooling", "QtQuick/VectorImage", "QtQuick/Particles", "QtQuick/LocalStorage",
           "org/kde/bluezqt", "org/kde/prison", "org/kde/purpose", "org/kde/kcmutils")
TOOLS = ["ffmpeg", "ffprobe", "mediainfo"]
RUN = """#!/bin/sh
# Favor Cut. Everything it needs lies in this folder, wherever the folder is.
at="$(dirname "$(readlink -f "$0")")"
export XDG_DATA_DIRS="$at/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export PATH="${PATH:-/usr/bin:/bin}:$at/bin"
export MLT_REPOSITORY="$at/lib/mlt-7" MLT_DATA="$at/share/mlt-7" MLT_PRESETS_PATH="$at/share/mlt-7/presets" FREI0R_PATH="$at/lib/frei0r-1"
exec "$at/bin/favor-cut" "$@"
"""


def sh(*argv):
    return subprocess.run(argv, check=True, capture_output=True, text=True).stdout


def needed(path):
    out = subprocess.run(["llvm-readelf", "-d", path], capture_output=True, text=True).stdout
    return re.findall(r"\(NEEDED\).*\[(.+?)\]", out)


def is_elf(path):
    with open(path, "rb") as f:
        return f.read(4) == b"\x7fELF"


def real(path):
    """The file behind a path of ROOT; its absolute links stay inside ROOT."""
    for _ in range(20):
        if not os.path.islink(path):
            return path
        to = os.readlink(path)
        path = ROOT + to if to.startswith("/") else os.path.join(os.path.dirname(path), to)
    raise SystemExit(f"too many links: {path}")


def library(name, beside):
    for d in [beside, f"{OPT}/lib", f"{ROOT}/usr/lib/{TRIPLE}", f"{ROOT}/usr/lib/{TRIPLE}/blas", f"{ROOT}/usr/lib/{TRIPLE}/lapack",
              f"{ROOT}/usr/lib/{TRIPLE}/pulseaudio", f"{ROOT}/usr/lib"]:
        if os.path.lexists(f"{d}/{name}"):
            f = real(f"{d}/{name}")
            if os.path.isfile(f):
                return f
    # Private parts of a library, in a folder of its own (libproxy).
    return next(iter(glob.glob(f"{ROOT}/usr/lib/{TRIPLE}/*/{name}")), None)


def main():
    top = f"{OUT}/favor-cut"
    shutil.rmtree(top, ignore_errors=True)
    for d in ("bin", "lib", "share"):
        os.makedirs(f"{top}/{d}")
    placed = {}  # file in the package → where its original lies

    def put(src, to):
        src = real(src)
        os.makedirs(os.path.dirname(f"{top}/{to}"), exist_ok=True)
        shutil.copyfile(src, f"{top}/{to}")
        elf = is_elf(src)
        os.chmod(f"{top}/{to}", 0o755 if to.startswith("bin/") else 0o644)
        if elf:
            placed[to] = src

    for f in sorted(os.path.basename(p) for p in glob.glob(f"{OPT}/bin/favor-cut*")) + ["kdenlive_render", "melt-7"]:
        put(f"{OPT}/bin/{f}", f"bin/{f}")
    os.symlink("melt-7", f"{top}/bin/melt")
    for f in TOOLS:
        put(f"{ROOT}/usr/bin/{f}", f"bin/{f}")
    for f in glob.glob(f"{OPT}/lib/mlt-7/*.so"):
        put(f, "lib/mlt-7/" + os.path.basename(f))
    for f in glob.glob(f"{OPT}/lib/favor-cut/npu/*"):
        # A program of the neural module, not of this processor.
        os.makedirs(f"{top}/lib/favor-cut/npu", exist_ok=True)
        shutil.copyfile(f, f"{top}/lib/favor-cut/npu/{os.path.basename(f)}")
    if ARCH == "aarch64":
        put(f"{OPT}/lib/libcdsprpc.so.1", "lib/libcdsprpc.so.1")  # opened by name
    for d in glob.glob(f"{ROOT}/usr/lib/frei0r-1") + glob.glob(f"{ROOT}/usr/lib/{TRIPLE}/frei0r-1"):
        for f in glob.glob(f"{d}/*.so"):
            if os.path.basename(f) not in FREI0R_NOT:
                put(f, "lib/frei0r-1/" + os.path.basename(f))
    for p in QT_PLUGINS:
        for f in glob.glob(f"{QT}/plugins/{p}", recursive=True):
            put(f, "lib/qt6/plugins/" + os.path.relpath(f, f"{QT}/plugins"))
    for d, _, files in os.walk(f"{QT}/qml"):
        rel = os.path.relpath(d, f"{QT}/qml")
        for f in files:
            to = os.path.normpath(f"{rel}/{f}")
            if not to.startswith(QML_NOT) and not f.endswith(".qmltypes"):
                put(f"{d}/{f}", f"lib/qt6/qml/{to}")

    # What they need, and what that needs.
    queue, missing = list(placed), set()
    while queue:
        to = queue.pop()
        for n in needed(placed[to]):
            if SYSTEM.match(n) or f"lib/{n}" in placed:
                continue
            f = library(n, os.path.dirname(placed[to]))
            if not f:
                missing.add(f"{n} (for {to})")
                continue
            put(f, f"lib/{n}")
            queue.append(f"lib/{n}")
    if missing:
        raise SystemExit("not found: " + ", ".join(sorted(missing)))

    for to in placed:
        f = f"{top}/{to}"
        up = os.path.relpath("lib", os.path.dirname(to))
        sh("llvm-strip", "--strip-unneeded", f)
        sh("patchelf", "--set-rpath", "$ORIGIN" if up == "." else f"$ORIGIN/{up}", f)

    for d in ("favor-cut", "mlt-7", "locale", "icons", "doc", "metainfo", "mime", "knotifications6", "knsrcfiles", "qlogging-categories6"):
        if os.path.isdir(f"{OPT}/share/{d}"):
            shutil.copytree(f"{OPT}/share/{d}", f"{top}/share/{d}", symlinks=True)
    # The pictures of its buttons: the system has a theme of its own.
    shutil.copytree(f"{ROOT}/usr/share/icons/breeze-dark", f"{top}/share/icons/breeze-dark", symlinks=True)
    # The words of the window toolkit, for the languages the editor speaks.
    # gettext translates nothing in the locale "C", and a system may have no other: one of ours for that case (main.cpp).
    with tempfile.TemporaryDirectory() as t:
        subprocess.run(["localedef", "--no-archive", "-i", "en_US", "-f", "UTF-8", f"{t}/en_US.UTF-8"], check=True)
        shutil.copytree(f"{t}/en_US.UTF-8/LC_MESSAGES", f"{top}/lib/locale/en_US.UTF-8/LC_MESSAGES")
    langs = set(os.listdir(f"{OPT}/share/locale"))
    for f in glob.glob(f"{ROOT}/usr/share/locale/*/LC_MESSAGES/*6*.mo") + glob.glob(f"{ROOT}/usr/share/locale/*/LC_MESSAGES/kio*.mo"):
        lang = f.split("/")[-3]
        if lang in langs and re.match(r"(k|breeze|sonnet|solid|lib(k|p))", os.path.basename(f)):
            shutil.copyfile(f, f"{top}/share/locale/{lang}/LC_MESSAGES/{os.path.basename(f)}")
    os.makedirs(f"{top}/share/qt6/translations")
    for f in glob.glob(f"{ROOT}/usr/share/qt6/translations/qt*_*.qm"):
        if re.match(r"(qt|qtbase|qtdeclarative|qtmultimedia)_[a-z]{2}(_[A-Z]{2})?\.qm$", os.path.basename(f)):
            shutil.copyfile(f, f"{top}/share/qt6/translations/{os.path.basename(f)}")
    with open(f"{top}/bin/qt.conf", "w") as f:
        f.write("[Paths]\nPrefix=..\nPlugins=lib/qt6/plugins\nQmlImports=lib/qt6/qml\nTranslations=share/qt6/translations\n")
    with open(f"{top}/run", "w") as f:
        f.write(RUN)
    os.chmod(f"{top}/run", 0o755)
    with open(f"{top}/version", "w") as f:
        f.write(VERSION + "\n")
    # Its place in the menu, in all languages; the store puts in the folder.
    os.makedirs(f"{top}/share/applications")
    shutil.copyfile(f"{os.path.dirname(os.path.abspath(__file__))}/favor-cut.desktop", f"{top}/share/applications/favor-cut.desktop")
    # Where every library came from: its licence is that of the package.
    owners = {}
    for to, src in placed.items():
        if src.startswith(f"{ROOT}/usr"):
            owners.setdefault(src[len(ROOT):], to)
    # The ARM root is unpacked without a list of its own: the same packages of the build root tell.
    lists = {}
    for r in dict.fromkeys((ROOT, "")):
        for f in glob.glob(f"{r}/var/lib/dpkg/info/*.list"):
            for line in open(f):
                line = re.sub(r"/[a-z0-9_]+-linux-gnu/", f"/{TRIPLE}/", line.rstrip("\n"))
                line = "/usr" + line if line.startswith("/lib/") else line
                if line in owners:
                    lists.setdefault(line, os.path.basename(f)[:-5].split(":")[0])
    os.makedirs(f"{top}/share/doc/favor-cut", exist_ok=True)
    texts = f"{top}/share/doc/favor-cut/libraries"
    os.makedirs(texts)
    for p in sorted(set(lists.values())):
        for r in (ROOT, ""):
            if os.path.exists(f"{r}/usr/share/doc/{p}/copyright"):
                shutil.copyfile(f"{r}/usr/share/doc/{p}/copyright", f"{texts}/{p}.txt")
                break
        else:
            print(f"no licence text: {p}")
    none = sorted(set(owners) - set(lists))
    print(f"{len(placed)} programs and libraries from {len(set(lists.values()))} packages" + (f"; {len(none)} without a package: {', '.join(none[:5])}" if none else ""))

    name = f"{OUT}/favor-cut-{VERSION}-{ARCH}.tar.zst"
    tar = ["tar", "--sort=name", "--mtime=@1766880000", "--owner=0", "--group=0", "--numeric-owner", "-C", OUT, "-cf", "-", "favor-cut"]
    with open(name, "wb") as out:
        a = subprocess.Popen(tar, stdout=subprocess.PIPE)
        subprocess.run(["zstd", "-19", "-T0", "-q"], stdin=a.stdout, stdout=out, check=True)
        if a.wait():
            raise SystemExit("tar failed")
    print(name, os.path.getsize(name) // 1000000, "MB;", sh("du", "-sm", top).split()[0], "MB installed")


main()
