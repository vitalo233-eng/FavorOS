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
- Осталось: счёт падений драйвера и возврат в Linux с уведомлением (`fall_back_to_linux` уже есть),
  нулевое копирование буферов, сон устройства (selective suspend).

## 58.4 — Выбор драйвера вручную (Настройки → «USB-устройства»)
Для устройства в Windows-режиме — кнопка «Драйвер…», открывающая панель выбора:
- **Установленные:** все INF из `drive_c/windows/inf`, подходящие устройству. Совпадение по
  `USB\VID_xxxx&PID_yyyy[&REV_zzzz][&MI_nn]`, затем по совместимым ID (`USB\Class_xx&SubClass_yy&Prot_zz`,
  `USB\Class_xx`). У каждого: имя из `[Strings]`, производитель, версия и дата (`DriverVer`),
  подпись (есть `.cat` или нет), отметка «Точное совпадение» / «Совместимый». По умолчанию —
  лучший по рангу (как в Windows: точный ID важнее совместимого, затем новее дата).
- **Из файла:** выбор `.inf`, папки или архива (`.zip`, `.cab`, `.exe`-распаковщик производителя
  через 7-Zip). Из найденных INF показываются подходящие устройству; установка как `pnputil /add-driver`:
  копирование INF и файлов из `[SourceDisksFiles]` в `drive_c/windows/inf` (имя `oemN.inf`) и
  `system32/drivers`, регистрация службы из `[*.Services]`.
- **Стандартные:** драйверы из набора FavorOS (58.5), подходящие по классу.
- Выбор хранится в правиле устройства: новое поле `UsbRule.inf` (путь к выбранному INF, пусто =
  автоматически). Кнопка «Удалить драйвер» для установленных из файла.
- Ошибки установки (нет файлов из INF, не та архитектура: нужен `NTamd64`) — понятным текстом.
- Красота по `tasks/README.md`: панель выезжает плавно, карточки драйверов с анимацией появления.

## 58.5 — Стандартный набор Windows-драйверов в образе
Драйверы Microsoft из Windows (`usbccgp.sys`, `hidclass.sys`, `winusb.sys` и т. д.) распространять
**нельзя** (лицензия Windows). Набор собираем из открытых источников:

| Драйвер | Зачем | Источник | Лицензия |
|---|---|---|---|
| KMDF (`wdf01000.sys`, `wdfldr.sys`) | основа почти всех современных драйверов | Microsoft WDF + LiberNT | MIT / GPL-3.0 |
| UMDF 2 | пользовательские драйверы производителей | Microsoft WDF | MIT |
| WinUSB (`winusb.sys` + `winusb.dll`) | многие утилиты производителей работают через него | своя реализация: API WinUSB прямо в usbfs | GPL-3.0 |
| USB composite (`usbccgp`) | составные устройства: драйвер на каждый интерфейс | LiberNT / ReactOS | GPL |
| HID (`hidclass`, `hidusb`) | на них опираются HID-мини-драйверы производителей | LiberNT / ReactOS | GPL |
| USB serial (`usbser`) | CDC ACM: программаторы, модемы, платы | LiberNT / ReactOS | GPL |
| Mass storage (`usbstor`) | редкие случаи с фильтр-драйверами производителя | LiberNT / ReactOS | GPL |

Набор собирается в `os-builder` (как `build-kmdf.sh`), кладётся в образ и ставится в новые
префиксы. Каждый файл сохраняет шапку и лицензию, происхождение — в таблице `os-builder/wine/README.md`.

## 58.6 — Мосты в систему
Что сделал Windows-драйвер, становится обычным устройством FavorOS:
ввод (мыши, клавиатуры, геймпады) → `uhid` / `uinput`; звук → устройство PipeWire; сеть → `tun`;
COM-порт → `/dev/ttyFavorN` через CUSE; принтер → backend CUPS.

## Порядок
58.1 → 58.2 → 58.3 → сквозной пример (HID-устройство с драйвером производителя, работающее во всей
системе через `uhid`) → 58.4 → 58.5 → 58.6 по типам устройств.
