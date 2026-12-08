#!/usr/bin/env python3
"""Интерактивный QEMU-стенд: запускает ISO (UEFI, USB-флешка) с относительной usb-mouse + usb-kbd,
слушает команды на FIFO-like unix-сокете управления. Использование:
  vm.py start [--disk]   -> фоновый запуск
  vm.py mon "<hmp cmd>"   -> команда в QEMU monitor
  vm.py shot out.png      -> скриншот
  vm.py sh "<cmd>"        -> строка в serial-консоль
"""
import os, sys, socket, subprocess, time
W="/home/sotiomake/.gemini/antigravity/scratch/favoros"
D=os.path.dirname(os.path.abspath(__file__))
MON="/tmp/claude-1000/wq/mon"; SER="/tmp/claude-1000/wq/ser"
def mon(cmd, wait=0.3):
    s=socket.socket(socket.AF_UNIX); s.connect(MON); s.settimeout(0.25)
    time.sleep(0.1)
    try: s.recv(65536)
    except Exception: pass
    s.sendall((cmd+"\n").encode()); time.sleep(wait)
    out=b""
    try:
        while True:
            c=s.recv(65536)
            if not c: break
            out+=c
    except Exception: pass
    s.close(); return out.decode(errors="replace")
a=sys.argv[1]
if a=="start":
    iso=os.environ.get("ISO", f"{W}/build/favor-0.5-x86_64.iso")
    for p in (MON,SER):
        if os.path.exists(p): os.unlink(p)
    import shutil; (None if "--keepvars" in sys.argv else shutil.copyfile("/usr/share/OVMF/OVMF_VARS_4M.fd", f"{D}/vars.fd"))
    nv=[]
    if "--disk" in sys.argv:
        for i in (0,1):
            img=f"{D}/nvme{i}.img"
            if not os.path.exists(img): subprocess.check_call(["truncate","-s","8G",img])
            nv+=["-drive",f"file={img},format=raw,if=none,id=nv{i}","-device",f"nvme,drive=nv{i},serial=QA_NVME_{i}"]
    usbboot=[] if "--noiso" in sys.argv else ["-drive",f"if=none,id=usbstick,format=raw,readonly=on,file={iso}","-device","usb-storage,bus=xhci.0,drive=usbstick,bootindex=1"]
    cmd=["qemu-system-x86_64","-enable-kvm","-cpu","host","-machine","q35","-m","3072","-smp","4",
      "-drive","if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd",
      "-drive",f"if=pflash,format=raw,file={D}/vars.fd",
      "-device","qemu-xhci,id=xhci",*usbboot,*nv,
      "-device",os.environ.get("VGA","virtio-vga,xres=1280,yres=800"),
      "-device","usb-kbd,bus=xhci.0","-device","usb-mouse,bus=xhci.0",
      "-netdev",os.environ.get("NETDEV","user,id=n0"),"-device","virtio-net-pci,netdev=n0",
      *(["-display","egl-headless,rendernode=/dev/dri/renderD128"] if "gl" in os.environ.get("VGA","") else ["-display","none"]),"-serial",f"unix:{SER},server,nowait","-monitor",f"unix:{MON},server,nowait"]
    log=open(f"{D}/qemu.log","w")
    p=subprocess.Popen(cmd,stdout=log,stderr=log,start_new_session=True)
    open(f"{D}/qemu.pid","w").write(str(p.pid)); print("pid",p.pid)
elif a=="mon": print(mon(sys.argv[2], float(sys.argv[3]) if len(sys.argv)>3 else 0.3))
elif a=="shot":
    ppm=f"{D}/s.ppm"; mon(f"screendump {ppm}",1.0)
    from PIL import Image; Image.open(ppm).save(sys.argv[2]); print(sys.argv[2])
elif a=="stop":
    try: mon("quit")
    except Exception: pass
