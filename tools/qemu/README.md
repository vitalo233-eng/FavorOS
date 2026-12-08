# Стенд QEMU для проверки FavorOS

- `vm.py start [--disk] [--noiso] [--keepvars]` — UEFI-ВМ. Переменные: `ISO` (образ),
  `VGA` (`virtio-vga,xres=1600,yres=1000` или `virtio-vga-gl,...` для virgl),
  `NETDEV` (`user,id=n0,hostfwd=tcp:127.0.0.1:2222-:22` — SSH). `--disk` — два NVMe по 8 ГБ.
  `vm.py mon "<hmp>"`, `vm.py shot out.png` (без virgl), `vm.py stop`.
- `ser.py` — мост последовательной консоли (держать в фоне), `sh.py "<cmd>" [timeout]` —
  команда в консоль root и её вывод. Первое после загрузки:
  `sh.py "nft flush ruleset; (dropbear -E -p 22 -R &)"` → SSH по ключу `~/.ssh/favor_access`.
- `m2.py rel <dx> <dy> <step> | down | up | wait <s>` — относительная мышь (1:1 при шаге 2;
  сначала `rel -3000 -3000 60` — в левый верхний угол).
- `type.py "<text>"` — набор текста через sendkey.
- `vshot.sh <name> [scale]` — снимок через `favor-ctl screenshot` (работает и с virgl).
