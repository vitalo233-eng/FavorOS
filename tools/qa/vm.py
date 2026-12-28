#!/usr/bin/env python3
"""FavorOS QA virtual machine (QEMU/KVM, UEFI): the ISO as a USB stick, two NVMe disks to install
to, virtio GPU with OpenGL, USB keyboard and tablet. Control sockets live in $QA_SOCK
(default /tmp/favor-qa): serial console `ser`, human monitor `mon`, QMP `qmp`.

  vm.py start [--disk] [--noiso] [--keepvars]   start in the background
  vm.py stop                                    quit QEMU
  vm.py mon "<monitor command>" [wait]          run a monitor command, print the answer
  vm.py shot <out.png>                          QEMU screendump (black with GL output: use shot.sh)

Environment: QA_ARCH (x86_64, default, or aarch64: emulated, much slower), ISO (path), VGA (QEMU -device for the GPU), MEM (MB), EXTRA (more QEMU args),
QA_DIR (disk images, default: this directory).
"""
import os
import shlex
import socket
import subprocess
import sys
import time

D = os.environ.get("QA_DIR", os.path.dirname(os.path.abspath(__file__)))
S = os.environ.get("QA_SOCK", "/tmp/favor-qa")
ARCH = os.environ.get("QA_ARCH", "x86_64")
W = os.path.expanduser("~/wili/winos" if ARCH == "x86_64" else "~/wili/arm64")


def mon(cmd, wait=0.3):
    s = socket.socket(socket.AF_UNIX)
    s.connect(f"{S}/mon")
    s.settimeout(wait + 1)
    time.sleep(0.1)
    try:
        s.recv(65536)
    except OSError:
        pass
    s.sendall((cmd + "\n").encode())
    time.sleep(wait)
    out = b""
    try:
        while True:
            c = s.recv(65536)
            if not c:
                break
            out += c
    except OSError:
        pass
    s.close()
    return out.decode(errors="replace")


def disk(name, size="64G"):
    p = f"{D}/{name}"
    if not os.path.exists(p):
        subprocess.run(["truncate", "-s", size, p], check=True)
    return p


def start():
    os.makedirs(S, exist_ok=True)
    # Newest FavorOS image (favoros-<version>-<arch>.iso) unless ISO is given.
    import glob
    isos = sorted(glob.glob(f"{W}/build/favoros-*-{ARCH}.iso"), key=os.path.getmtime)
    iso = os.environ.get("ISO", isos[-1] if isos else f"{W}/build/favoros-{ARCH}.iso")
    vars_fd = f"{D}/vars.fd"
    if "--keepvars" not in sys.argv or not os.path.exists(vars_fd):
        import shutil
        shutil.copyfile("/usr/share/OVMF/OVMF_VARS_4M.fd" if ARCH == "x86_64"
                        else "/usr/share/AAVMF/AAVMF_VARS.fd", vars_fd)
    if ARCH == "x86_64":
        machine = ["qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-machine", "q35"]
        code, gpu = "/usr/share/OVMF/OVMF_CODE_4M.fd", "virtio-vga-gl,xres=1600,yres=1000"
    else:
        # pauth-impdef: pointer authentication is very slow to emulate with the real cipher.
        machine = ["qemu-system-aarch64", "-accel", "tcg,thread=multi", "-cpu", "max,pauth-impdef=on",
                   "-machine", "virt,gic-version=3"]
        code, gpu = "/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd", "virtio-gpu-gl-pci,xres=1600,yres=1000"
    args = machine + [
        "-m", os.environ.get("MEM", "3072"), "-smp", os.environ.get("SMP", "4"),
        "-drive", f"if=pflash,format=raw,readonly=on,file={code}",
        "-drive", f"if=pflash,format=raw,file={vars_fd}",
        "-device", "qemu-xhci,id=xhci",
    ]
    if "--disk" in sys.argv:
        for i in (0, 1):
            # Throwaway test disks: no waiting for the host to flush (a busy host disk made the
            # guest's NVMe FLUSH time out and the install fail with an I/O error).
            args += ["-drive", f"file={disk(f'nvme{i}.img')},format=raw,if=none,id=nv{i},cache=unsafe",
                     "-device", f"nvme,drive=nv{i},serial=QA_NVME_{i}"]
    if "--noiso" not in sys.argv:
        args += ["-drive", f"if=none,id=usbstick,format=raw,readonly=on,file={iso}",
                 "-device", "usb-storage,bus=xhci.0,drive=usbstick,bootindex=1"]
    args += [
        "-device", os.environ.get("VGA", gpu),
        "-device", "usb-kbd,bus=xhci.0", "-device", "usb-tablet,bus=xhci.0",
        "-netdev", "user,id=n0", "-device", "virtio-net-pci,netdev=n0",
        "-display", "egl-headless,rendernode=/dev/dri/renderD128",
        "-chardev", f"socket,id=ser,path={S}/ser,server=on,wait=off,logfile={D}/ser.log", "-serial", "chardev:ser",
        "-monitor", f"unix:{S}/mon,server,nowait",
        "-qmp", f"unix:{S}/qmp,server,nowait",
    ]
    args += shlex.split(os.environ.get("EXTRA", ""))
    p = subprocess.Popen(args, stdout=open(f"{D}/qemu.log", "w"), stderr=subprocess.STDOUT,
                         start_new_session=True)
    with open(f"{S}/pid", "w") as f:
        f.write(str(p.pid))
    print("pid", p.pid)


a = sys.argv[1] if len(sys.argv) > 1 else ""
if a == "start":
    start()
elif a == "mon":
    print(mon(sys.argv[2], float(sys.argv[3]) if len(sys.argv) > 3 else 0.3))
elif a == "shot":
    ppm = f"{D}/s.ppm"
    mon(f"screendump {ppm}", 1.0)
    from PIL import Image
    Image.open(ppm).save(sys.argv[2])
    print(sys.argv[2])
elif a == "stop":
    try:
        mon("quit")
    except OSError:
        pass
    # Wait until QEMU is really gone: a new start right away fails on the disk image lock.
    import time
    try:
        pid = int(open(f"{S}/pid").read())
        for _ in range(120):
            if not os.path.exists(f"/proc/{pid}"):
                break
            time.sleep(0.25)
    except (OSError, ValueError):
        time.sleep(3)
else:
    print(__doc__)
