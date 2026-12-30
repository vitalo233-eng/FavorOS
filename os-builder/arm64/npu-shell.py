#!/usr/bin/env python3
"""The neural module of a Snapdragon starts programs only through fastrpc_shell_unsigned_3, signed by Qualcomm and of the
same build as the module's firmware (tasks/97-favor-cut.md): after one of another build it refuses the right one, too.
  npu-shell.py [--may-lack] SHELL CDSP_FIRMWARE FOLDER   puts it beside the firmware (.mbn, or .mdt in pieces); stops at
another build and without a file, which --may-lack makes a warning.
  --proven LIST   some shells do not name their build: such a one is taken only when LIST has it, a line
"SHA256 BUILD_OF_THE_FIRMWARE where it is from", written once a program has run on the module with it"""
import glob, hashlib, os, re, shutil, sys

BUILD = re.compile(rb"CDSP\.HT\.\d+\.\d+-\d+(?:\.\d+)*-[A-Z]+")


def named(path):
    found = set()
    for part in glob.glob(path[:-4] + ".b[0-9]*") if path.endswith(".mdt") else [path]:
        with open(part, "rb") as f:
            found |= set(BUILD.findall(f.read()))
    return found


def build(path):
    found = named(path)
    if len(found) != 1:
        raise SystemExit(f"ERROR: {path}: no single build name, but {sorted(found)}")
    return found.pop().decode()


def proven(path, want, listed):
    with open(path, "rb") as f:
        own = hashlib.sha256(f.read()).hexdigest()
    if listed and os.path.isfile(listed):
        with open(listed) as f:
            return any(line.split()[:2] == [own, want] for line in f if not line.startswith("#"))
    return False


args = sys.argv[1:]
lack = "--may-lack" in args
if lack:
    args.remove("--may-lack")
listed = None
if "--proven" in args:
    at = args.index("--proven")
    listed = args[at + 1]
    del args[at:at + 2]
shell, firmware, folder = args
want = build(firmware)
if not os.path.isfile(shell):
    if not lack:
        raise SystemExit(f"ERROR: no {shell}")
    print(f"  ! no {shell}: programs cannot use the neural module of this device. It is on the device's partition"
          f" dsp, cdsp/fastrpc_shell_unsigned_3, of the build {want}", file=sys.stderr)
elif not named(shell) and not proven(shell, want, listed):
    raise SystemExit(f"ERROR: {shell} does not name its build, and {listed or 'no list'} does not have it for {want}")
elif named(shell) and build(shell) != want:
    raise SystemExit(f"ERROR: {shell} is of {build(shell)}, the firmware of {want}")
else:
    shutil.copyfile(shell, os.path.join(folder, "fastrpc_shell_unsigned_3"))
    os.chmod(os.path.join(folder, "fastrpc_shell_unsigned_3"), 0o644)
