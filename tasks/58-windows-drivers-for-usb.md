# 58 — USB-устройства в Windows-режиме: ядро, выбор драйвера, стандартный набор драйверов

План работ (не задание для одного исполнителя: разбивается на подзадачи 58.1–58.6).
Продолжение задачи 33 (страница «USB-устройства» и правило `Linux | Windows` в `Settings.devices`).

## Цель
Любое выбранное USB-устройство работает либо с Linux-драйвером, либо с Windows-драйвером,
который выполняется изолированно (наш Wine, ядро драйверов на основе LiberNT). Результат работы
Windows-драйвера доступен всей системе, а не только Windows-программам.

## 58.1 — Ядро и система — СДЕЛАНО
- В ядре уже были: casefold (`CONFIG_UNICODE`, диск C: создаётся с `+F` в `favor-sysroot`),
  `SYSCALL_USER_DISPATCH`, `USERFAULTFD`, `IA32_EMULATION`, `MODIFY_LDT_SYSCALL`, `X86_16BIT`,
  `BINFMT_MISC`, `NTFS3_FS`, `EXFAT_FS`, `UHID`, `INPUT_UINPUT`, `TUN`, `NTSYNC`. Добавлен `CUSE`.
- `vm.max_map_count = 1048576` (favor-init).
- Патч ядра `os-builder/kernel-patches/0001-usb-interfaces-left-to-userspace.patch`
  (накладывается в `fetch-and-build-kernel.sh`):
  - `driver_override` для USB-интерфейсов (как у PCI);
  - `usbcore.userspace_ids=vvvv:pppp,...` — интерфейсы этих устройств не получает ни один драйвер
    ядра с первого момента подключения (без «мигания»). Меняется на ходу записью в
    `/sys/module/usbcore/parameters/userspace_ids`; favor-init пишет туда
    `Settings.devices.userspace_ids()` при загрузке. Детализация — по VID:PID (серийный номер ядро
    в этот момент не сверяет; различие по серийному — через `driver_override` в 58.2).

## 58.2 — Сервис переключения устройства — СДЕЛАНО
`favor-sys/src/usb_mode.rs`:
- `sync(&Devices)` приводит подключённые устройства к выбранному режиму: заполняет
  `usbcore.userspace_ids` (правила на всю модель), ставит `driver_override=favor-windows` на интерфейсы
  (правила по серийному номеру), отвязывает уже занятые Linux-драйвером интерфейсы; при возврате в
  Linux снимает override, отпускает `usbfs` и запускает `drivers_probe`.
- `fall_back_to_linux` — после сбоев Windows-драйвера устройство до перезагрузки работает с
  Linux-драйвером (`/run/favor-usb/fallback`); `clear_fallback` — когда человек снова выбрал Windows.
  Счёт падений и уведомление — в процессе драйверов (58.3).
- favor-init: применяет при загрузке и следит раз в секунду (новые устройства, изменение настроек).
- Настройки: применяют выбор сразу после сохранения.
- `Devices::set_driver`: «Linux» для одного серийного номера сохраняется, если на модель есть правило
  «Windows» (иначе две одинаковые мыши нельзя было разделить).

## 58.3 — Шина USB для Windows-драйверов — СДЕЛАНО (код; Wine ещё не пересобран)
Патч `os-builder/wine/patches/0004-wineusb-favoros-usb-devices.patch`:
- `wineusb.sys` берёт только устройства в Windows-режиме (`usbcore.userspace_ids` или
  `driver_override=favor-windows` на интерфейсе); `FAVOR_WINEUSB_ALL=1` — все, как в обычном Wine.
  Хабы не берутся. Интерфейсы захватываются (`libusb_claim_interface`).
- URB: все стандартные запросы (дескрипторы устройства/интерфейса/точки, статус, SET/CLEAR_FEATURE,
  GET_CONFIGURATION/INTERFACE), class и vendor для всех получателей, `CONTROL_TRANSFER` и
  `CONTROL_TRANSFER_EX`, изохронные передачи (пакеты, ошибки по пакетам), `SELECT_INTERFACE`,
  `SELECT_CONFIGURATION` для всех интерфейсов и альтернативных настроек, `SYNC_RESET_PIPE`,
  `SYNC_CLEAR_STALL`, `GET_CURRENT_FRAME_NUMBER`. Ошибка отправки завершает запрос сразу.
- IOCTL: `GET_PORT_STATUS`, `RESET_PORT`, `CYCLE_PORT` (`libusb_reset_device`), `GET_HUB_COUNT`;
  `SUBMIT_IDLE_NOTIFICATION` → «не поддерживается» (драйвер держит устройство включённым).
- favor-sys: узел `/dev/bus/usb/BBB/DDD` устройства в Windows-режиме открыт (0666) — Wine работает
  от имени человека.
- Счёт падений хоста драйверов (`DriverWatchdog` в `favor-sys/src/usb_mode.rs`, 3 падения `winedbg` / `winedevice.exe` за 60 с при живом `wineserver`) и автоматический возврат в Linux с уведомлением через `favor-ctl notify` реализованы в `favor-init`.
- Осталось (оптимизации): нулевое копирование буферов, сон устройства (selective suspend).

## 58.4 — Выбор драйвера вручную — СДЕЛАНО
- `favor-sys/src/usb_drivers.rs`: разбор INF (UTF-16/UTF-8, `[Strings]`, `[Manufacturer]` с
  `NTamd64`, `DriverVer`, каталог, `[SourceDisksFiles*]`), ID устройства как у Windows (аппаратные
  `&REV`, без него, `&MI_nn`; совместимые `Class/SubClass/Prot`, `USB\COMPOSITE`), ранжирование
  (аппаратные раньше совместимых, затем новее), поиск INF в файле/папке/архиве (7-Zip), установка
  как `pnputil /add-driver` (пакет в `DriverStore\FileRepository`, `oemN.inf` + `.cat`, `.sys` в
  `system32\drivers`, остальное в `system32`, метка `oemN.favor`), удаление.
- `UsbRule.inf` — выбранный вручную драйвер (пусто = автоматически), `Devices::set_inf/inf_for`.
- Настройки: под карточкой «Windows-драйвер: …» и «Выбрать драйвер…»; без драйвера — «Установить
  драйвер…». Панель: «Автоматически», список подходящих (теги: точное совпадение/совместимый,
  установлен/из файла/FavorOS, подпись), удаление установленных из файла, «Установить из файла…»
  (свой выбор файла: `.inf`, `.zip`, `.cab`, `.7z`, `.exe`, `.msi` или папка). Ставятся только INF,
  подходящие устройству; после установки он сразу выбран.
- Осталось: передать выбранный INF установке драйвера в Wine (сейчас Wine сам берёт лучший
  подходящий из `windows\inf`) — вместе с процессом драйверов.

## 58.5 — Стандартный набор драйверов — СДЕЛАНО (сборка образа не проверялась)
- `os-builder/build-std-drivers.sh`: MinGW-сборка из LiberNT `winusb.sys` (универсальный),
  `usbccgp.sys` (составные устройства), `hidusb.sys` (HID под `hidclass.sys` Wine); INF в
  `os-builder/windows-drivers/` (`USB\MS_COMP_WINUSB` и `USB\Class_FF`, `USB\COMPOSITE`,
  `USB\Class_03`). Все импорты драйверов есть в Wine.
- `build-image.sh` кладёт набор в `/usr/share/favor/windows-drivers` — Настройки показывают его
  как «FavorOS»; Windows-режим теперь доступен почти любому устройству.
- Патчи Wine: `0005` — `winusb.dll` из LiberNT вместо заглушки Wine; `0006` —
  `IoBuildPartialMdl`, `IoForwardIrpSynchronously`, `IoInvalidateDeviceState`.
- Составное устройство сначала получает `USB\COMPOSITE` (usbccgp), как в Windows.
- Не сделано: `usbser.sys` (USB-COM, в LiberNT нет), чтение MS OS-дескриптора для
  `USB\MS_COMP_WINUSB`, проверка драйверов в живом Wine (нужна пересборка Wine).

## 58.6 — Мосты в систему
Что сделал Windows-драйвер, становится обычным устройством FavorOS.

### Ввод (HID) — СДЕЛАНО (в живом Wine не проверено)
- Патч Wine `0007`: `hidclass.sys` получил unix-часть (`uhid.c`) и мост (`bridge.c`). Для
  HID-устройств с шины wineusb (то есть в Windows-режиме) он создаёт `/dev/uhid` с дескриптором
  отчётов от минидрайвера, отдаёт туда каждый входной отчёт, а `OUTPUT`/`GET_REPORT`/`SET_REPORT`
  из Linux (светодиоды клавиатуры, отдача, настройки) передаёт минидрайверу.
- Ядро видит обычное HID-устройство: hid-generic → evdev → композитор и все программы.
- `winebus.sys` пропускает такие устройства (`HID_PHYS=favor-windows-driver`), чтобы ввод не
  возвращался в Wine по кругу.
- `usb_mode::sync` открывает `/dev/uhid` (0666), пока есть устройство в Windows-режиме, иначе 0600.

### COM-порт — СДЕЛАНО (в живом Wine не проверено)
- Вместо CUSE — pty: проще и не требует прав root у моста. Любой Windows-драйвер переходника
  USB-COM (CH340, FTDI, Prolific, CP210x...) регистрирует порт в `HARDWARE\DEVICEMAP\SERIALCOMM`.
- `os-builder/windows-tools/favor-combridge.c` → `/usr/lib/favoros/favor-combridge.exe`: в Wine
  открывает `\\.\COMn` и гонит данные и настройки порта кадрами через stdin/stdout; `list`
  выводит порты драйверов.
- `favor-win serial-bridge` (от пользователя, запускается композитором после входа): пока есть
  устройство в Windows-режиме, раз в 5 с ищет порты (кроме собственных портов Wine из
  `dosdevices`), на каждый открывает pty и помощника; скорость, биты, чётность и стоп-биты,
  выставленные программой Linux на терминале, уходят в `SetCommState`.
- favor-init делает `/dev/ttyFavorN` → `/dev/pts/M` по запросам в `/run/favor-serial/COMn`
  (1777), только если pty принадлежит тому же пользователю; лишние ссылки удаляет.
- Нет: линии модема (DTR/RTS/CTS), break.

### Принтер — СДЕЛАНО (на живом принтере не проверено)
- `usbprint.sys` нет ни в Wine, ни в LiberNT, поэтому выход Windows-драйвера идёт через порт-канал
  Wine `|/usr/bin/favor-win usb-print vvvv:pppp[:serial]`: `usb-print` захватывает интерфейс
  класса 07 через usbfs и пишет поток в его bulk-out.
- `favor-win device-bridge` (бывший `serial-bridge`, имя оставлено как алиас): регистрирует
  такие порты в Wine; принтеры, которые установщик производителя повесил на `USBnnn` (usbmon),
  переводит на порт моста, если в Windows-режиме один принтер; просит очередь CUPS
  (`/run/favor-printers/Windows-<имя>`).
- favor-init заводит очередь `lpadmin -p Windows-<имя> -v favor-windows:/<uid>/<имя>` и убирает
  очереди без запроса.
- Бэкенд `/usr/lib/cups/backend/favor-windows` (0700): PDF → PNG (`pdftocairo`, 300 dpi),
  PostScript → PNG (`gs`), затем `favor-box as-user -- favor-win print-pages` →
  `favor-printbridge.exe` печатает страницы через GDI+ драйвером производителя.
- Нет: двусторонняя связь (уровень чернил, статус) — нужен bulk-in и языковой монитор.

### Основа для сети и звука — СДЕЛАНО (в живом Wine не проверено)
- `build-std-drivers.sh` собирает из LiberNT `ndis.sys` (вместо заглушки Wine) и `ks.sys`
  (kernel streaming, в Wine нет); оба идут со стандартным набором.
- Патч Wine `0008`: 34 функции ntoskrnl/hal, которые они импортируют и которые в Wine были
  заглушками (interlocked-списки, rundown, `ExQueueWorkItem`, безопасность KS-объектов, ключ
  реестра интерфейса устройства, `KeNumberProcessors`; прерывания/DMA отвечают «нет» — у
  USB-драйвера их не бывает).
- `favor-win device-bridge` кладёт их в `system32\drivers` префикса и включает
  `DllOverrides` = `native,builtin`.

### Сеть — СДЕЛАНО (на живом адаптере не проверено)
- `ndisuio.sys` (LiberNT, NDIS 6-протокол, сам привязывается ко всем адаптерам) в стандартном
  наборе; `device-bridge` кладёт его в префикс и регистрирует службой `Ndisuio` (автозапуск).
- `favor-netbridge.exe` (Wine): `list` — адаптеры Windows-драйверов; `bridge DEVICE` — включает
  приём (направленные, широковещательные, групповые), сообщает MAC и гонит Ethernet-кадры через
  stdio.
- `favor-win device-bridge`: на каждый адаптер — запрос `/run/favor-net/fwinN` (MAC, имя
  устройства), открывает готовый tap и мостит кадры.
- favor-init: создаёт постоянный tap владельца запроса (`TUNSETOWNER`), ставит MAC адаптера,
  поднимает линк, запускает DHCP; удаляет tap без запроса.
- Исправлено: в `ndis.spec` LiberNT строки с отступом — `ndis.sys` экспортировал 15 функций
  вместо 485.
- Wi-Fi: адаптер виден как Ethernet; к сети его подключает утилита производителя в Wine
  (WLAN API Wine — заглушка), выбора сети в Настройках для него пока нет.

### Звук — СДЕЛАНО (в живом Wine не проверено)
- `favor-audiobridge.exe` (Wine): `list` — KS-фильтры `KSCATEGORY_AUDIO` с пинами
  воспроизведения и записи; `play`/`record` — создаёт пин (как `KsCreatePin`; ksuser в Wine —
  заглушка), формат s16le 48 кГц стерео, `IOCTL_KS_WRITE_STREAM`/`READ_STREAM`.
- `favor-win device-bridge`: на каждое устройство — `pw-cat --record` с
  `media.class=Audio/Sink` → помощник `play` (выход «<имя> (Windows driver)» в PipeWire) и
  помощник `record` → `pw-cat --playback` с `media.class=Audio/Source` (вход).
- `portcls.sys` и `drmk.sys` (LiberNT, C++) собираются `build-std-drivers.sh` при наличии
  `g++-mingw-w64` (без исключений, RTTI, выровненного и размерного delete); патч Wine `0009`:
  `MmAllocatePagesForMdl`/`MmFreePagesFromMdl` (буферы WaveRT) и `KeStallExecutionProcessor`.
  `device-bridge` кладёт обе в префикс вместе с ndis/ks/ndisuio.
- Формат фиксирован (48 кГц, 16 бит, 2 канала): устройство, которое его не принимает, пин не
  создаст.

## Порядок
58.1 → 58.2 → 58.3 → сквозной пример (HID-устройство с драйвером производителя, работающее во всей
системе через `uhid`) → 58.4 → 58.5 → 58.6 по типам устройств.
