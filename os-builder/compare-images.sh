#!/usr/bin/env bash
# The PC and the arm64 image are one system: compares what is in them, whatever the architecture.
#   os-builder/compare-images.sh PC.sqsh ARM.sqsh [BOARDS]
# Every difference is an error unless image-differences.txt names it with a reason. Files of the
# board layers are known from the lists build-image.sh puts into the image; for an image without
# them BOARDS is the folder the layers were made in (build/devices). Only reads.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
(( $# == 2 || $# == 3 )) || { sed -n '2,6s/^# \{0,1\}//p' "${BASH_SOURCE[0]}" >&2; exit 2; }
for f in "$1" "$2"; do [[ -f "$f" ]] || { echo "ERROR: no file $f" >&2; exit 2; }; done
command -v unsquashfs >/dev/null || { echo "ERROR: unsquashfs is not installed" >&2; exit 2; }
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
unsquashfs -lln "$1" > "$T/pc" & P=$!
unsquashfs -lln "$2" > "$T/arm"
wait "$P"
unsquashfs -cat "$2" 'usr/share/favoros/boards/*.files' > "$T/boards" 2>/dev/null || true
[[ $# == 2 ]] || (cd "$3" && find . -mindepth 2 ! -type d | cut -d/ -f3-) >> "$T/boards"
python3 - "$T" "$HERE/image-differences.txt" <<'PY'
import collections
import fnmatch
import re
import sys

folder, allowed_file = sys.argv[1:]


def common(path):
    """The name of a file in both architectures, versions of libraries and of the kernel left out."""
    path = re.sub(r"(x86_64|aarch64)-linux-gnu", "TRIPLET", path)
    path = re.sub(r"(x86_64|aarch64)-(unix|windows)", r"ARCH-\2", path)
    path = re.sub(r"^lib/modules/[0-9][^/]*/", "lib/modules/KERNEL/", path)
    path = re.sub(r"^(lib|lib64|usr/lib|usr/lib64|usr/lib/TRIPLET|lib/TRIPLET)/ld-linux-[^/]*$", "lib/ld-linux", path)
    return re.sub(r"(\.so\.\d+)[\d.]*$", r"\1", path)


def files(name):
    found = {}
    for line in open(f"{folder}/{name}", errors="surrogateescape"):
        at = line.find(" squashfs-root/")
        if at < 0 or line[0] == "d":
            continue
        path, _, target = line[at + 15:].rstrip("\n").partition(" -> ")
        mode, _, size = line.split(None, 3)[:3]
        found.setdefault(common(path), (path, mode, size if line[0] == "-" else None))
    return found


pc, arm = files("pc"), files("arm")
if not pc or not arm:
    sys.exit("ERROR: an image has no files")
boards = {common(line.strip()) for line in open(f"{folder}/boards")}

rules, reason = [], None
for number, line in enumerate(open(allowed_file), 1):
    line = "" if line.startswith("#") else line.strip()
    if not line:
        continue
    if line.startswith("["):
        reason = line[1:-1]
        continue
    side, _, pattern = line.partition(" ")
    if side not in ("pc", "arm", "any") or not pattern or not reason:
        sys.exit(f"ERROR: {allowed_file}:{number}: expected «pc|arm|any PATTERN» under a [reason]")
    rules.append([side, re.compile(fnmatch.translate(pattern.strip())), pattern.strip(), reason, 0])

errors, allowed = collections.defaultdict(list), collections.Counter()


def judge(side, name, text):
    for rule in rules:
        if rule[0] in (side, "any") and rule[1].match(name):
            rule[4] += 1
            allowed[rule[3]] += 1
            return
    errors[side].append(text)


for name in sorted(pc.keys() - arm.keys()):
    judge("pc", name, pc[name][0])
for name in sorted(arm.keys() - pc.keys()):
    if name in boards:
        allowed["files of the board layers"] += 1
    else:
        judge("arm", name, arm[name][0])
for name in sorted(pc.keys() & arm.keys()):
    (path, mode, size), (_, other, other_size) = pc[name], arm[name]
    if size is None or other_size is None:
        continue
    # Who may run it, and with whose rights.
    if any((a in "xst") != (b in "xst") or (a in "sS") != (b in "sS") for a, b in zip(mode[1:], other[1:])):
        judge("any", name, f"{path}: {mode} on the PC, {other} on arm64")
    elif (size == "0") != (other_size == "0"):
        judge("any", name, f"{path}: {size} bytes on the PC, {other_size} on arm64")

print(f"{len(pc.keys() & arm.keys())} files are in both images")
print(f"Allowed differences: {sum(allowed.values())}")
for text, count in allowed.most_common():
    print(f"  {count:6} {text}")
for rule in rules:
    if not rule[4]:
        print(f"  unused rule: {rule[0]} {rule[2]}")
for side, title in (("pc", "Only in the PC image"), ("arm", "Only in the arm64 image"), ("any", "In both, but not the same")):
    if errors[side]:
        print(f"\nERROR: {title}: {len(errors[side])}")
        print("\n".join("  " + e for e in errors[side]))
sys.exit(1 if any(errors.values()) else 0)
PY
