#!/usr/bin/env python3
"""The source code of a published Favor Cut as one archive: source.py WORK VERSION OUT

WORK    folder of the build: src (Kdenlive), mlt, ncnn, fastrpc, root-amd64, root-arm64, pkg/ARCH/favor-cut
OUT     favor-cut-VERSION-source.tar.zst is written there

Inside: the changed Kdenlive, MLT and FastRPC, ncnn, the scripts, patches and the neural engine of this folder, and
LIBRARIES: the exact Ubuntu source package of every library the program brings along unchanged.
Only files known to git are taken, without history: nothing of the build folder gets in by accident.
"""
import glob
import os
import re
import shutil
import subprocess
import sys

WORK, VERSION, OUT = sys.argv[1].rstrip("/"), sys.argv[2], sys.argv[3]
HERE = os.path.dirname(os.path.abspath(__file__))
NAME = f"favor-cut-{VERSION}-source"
TOP = f"{OUT}/{NAME}"

README = """Favor Cut {v}: source code

Favor Cut is a video editor based on Kdenlive. Kdenlive and Favor Cut: GPL-3.0-or-later. MLT: LGPL-2.1-or-later, its
modules in part GPL. ncnn, FastRPC: BSD-3-Clause. The full texts lie in each folder.

kdenlive/   Kdenlive with the changes of Favor Cut (kdenlive/src/favor is new)
mlt/        MLT with our changes
ncnn/       ncnn, unchanged
fastrpc/    FastRPC with our changes, for the neural module of Snapdragon
favor-cut/  build scripts, the changes as patches, the neural engine; VERSIONS names the originals, MODELS the
            addresses and sums of the neural networks
LIBRARIES   the libraries the program brings along unchanged, with the address of the source code of each

Building: favor-cut/deps.txt lists the packages of Ubuntu 26.10, favor-cut/build.sh builds, favor-cut/package.py packs.
"""


def git(d, *a):
    return subprocess.run(["git", "-C", d, *a], check=True, capture_output=True).stdout


def take(repo, to, sub="."):
    """Files known to git, as they are on disk; the submodules too."""
    for f in git(repo, "ls-files", "-z", "--recurse-submodules", "--", sub).decode().split("\0"):
        # A submodule that was not fetched took no part in the build: an empty folder.
        if not f or (os.path.isdir(f"{repo}/{f}") and not os.path.islink(f"{repo}/{f}")):
            continue
        a, b = f"{repo}/{f}", f"{TOP}/{to}/{os.path.relpath(f, sub)}"
        os.makedirs(os.path.dirname(b), exist_ok=True)
        shutil.copy2(a, b, follow_symlinks=False)


def packages(files):
    """package -> (source, version), the newest where a package is named twice."""
    out = {}
    for f in files:
        for part in open(f, encoding="utf-8").read().split("\n\n"):
            d = dict(re.findall(r"^(Package|Version|Source|Status): (.+)$", part, re.M))
            if "Package" not in d or "installed" not in d.get("Status", "installed"):
                continue
            m = re.match(r"(\S+)(?: \((.+)\))?", d.get("Source", d["Package"]))
            new = (m[1], m[2] or d["Version"], d["Version"])
            old = out.get(d["Package"])
            if not old or subprocess.run(["dpkg", "--compare-versions", new[2], "gt", old[2]]).returncode == 0:
                out[d["Package"]] = new
    return out


def main():
    shutil.rmtree(TOP, ignore_errors=True)
    os.makedirs(TOP)
    for repo, to in (("src", "kdenlive"), ("mlt", "mlt"), ("ncnn", "ncnn"), ("fastrpc", "fastrpc")):
        take(os.path.realpath(f"{WORK}/{repo}"), to)
    root = git(HERE, "rev-parse", "--show-toplevel").decode().strip()
    take(root, "favor-cut", os.path.relpath(HERE, root))
    # How we upload to our server is not needed to build.
    os.remove(f"{TOP}/favor-cut/publish.sh")
    lines = ["# processor, library package, source package, version, address"]
    for arch, files in (("x86_64", [f"{WORK}/root-amd64/var/lib/dpkg/status"]), ("aarch64", glob.glob(f"{WORK}/root-arm64/var/lib/apt/lists/*_Packages"))):
        known = packages(files)
        for t in sorted(glob.glob(f"{WORK}/pkg/{arch}/favor-cut/share/doc/favor-cut/libraries/*.txt")):
            p = os.path.basename(t)[:-4]
            if p not in known:
                raise SystemExit(f"{arch}: no version of {p}")
            s, v, _ = known[p]
            lines.append(f"{arch}\t{p}\t{s}\t{v}\thttps://launchpad.net/ubuntu/+source/{s}/{v}")
    open(f"{TOP}/LIBRARIES", "w").write("\n".join(lines) + "\n")
    open(f"{TOP}/README", "w").write(README.format(v=VERSION))
    name = f"{OUT}/{NAME}.tar.zst"
    tar = ["tar", "--sort=name", "--mtime=@1766880000", "--owner=0", "--group=0", "--numeric-owner", "--mode=u=rwX,go=rX", "-C", OUT, "-cf", "-", NAME]
    with open(name, "wb") as out:
        a = subprocess.Popen(tar, stdout=subprocess.PIPE)
        subprocess.run(["zstd", "-19", "-T0", "-q"], stdin=a.stdout, stdout=out, check=True)
        if a.wait():
            raise SystemExit("tar failed")
    print(name, os.path.getsize(name) // 1000000, "MB;", len(lines) - 1, "library packages")


main()
