# QA virtual machine

`vm.py start --disk` boots `~/wili/winos/build/favoros-0.5-x86_64.iso` as a USB stick with two
empty NVMe disks (UEFI, KVM, virtio GPU 1600×1000). Then:

- `sercmd.py "cmd" [sec]` — a command on the serial console (plain bash, prompt `C:\>`);
- `shot.sh out.png` — a screenshot taken by the compositor (QEMU's own `vm.py shot` is black
  with the GL display);
- `input.py click X Y | type "text" | key ret` — mouse and keyboard through QMP;
- `vm.py stop`.

Disk images and logs are kept next to the scripts (`QA_DIR`), sockets in `/tmp/claude-1000/wq`.
