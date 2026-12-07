# 02b — Ввод без udevd (libinput path backend)

Правила: `tasks/README.md`. Опирается на 01–02.

## Проблема (найдено Claude в QEMU)
В WiLi нет systemd-udevd (используется busybox mdev), поэтому `Libinput::new_with_udev`
не находит ни одного устройства: мышь и клавиатура не работают, хотя `/dev/input/event*`
есть и seatd открывает сессию.

## Можно менять
`crates/wili-comp/` (`udev.rs`, новый `src/input_devices.rs`). Новых зависимостей не нужно
(inotify — через `libc`/`rustix`, уже в дереве зависимостей Smithay; если не получается —
опрос каталога раз в 2 секунды).

## Что сделать
1. Создавать libinput через path-интерфейс (`input::Libinput::new_from_path` с тем же
   `LibinputSessionInterface`, что и сейчас) и добавлять все `/dev/input/event*` через
   `path_add_device`; устройства, которые libinput отверг, пропускать без ошибок.
2. Горячее подключение: следить за появлением/удалением `/dev/input/event*` (inotify на
   `/dev/input`, либо опрос раз в 2 с) и добавлять/удалять устройства (`path_remove_device`).
3. Если в системе всё же есть рабочий udev (`/run/udev/control` существует) — оставлять
   udev-режим, как сейчас.
4. Тачпад: включить tap-to-click и естественную прокрутку по умолчанию, ускорение — adaptive.

## Критерии приёмки
- Сборка, clippy, тесты — чисто.
- В QEMU (usb-mouse, usb-kbd) курсор двигается, клик фокусирует окно WezTerm, текст
  набирается; подключение второй мыши на лету подхватывается.

## Отчёт исполнителя
(допиши сюда)
