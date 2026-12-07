# 12 — Запуск новой оболочки из init, резервный режим

План: этап D. Правила: `tasks/README.md`. Опирается на 01–11.

## Можно менять
`crates/winos-init/` (функции запуска сессии), `os-builder/build-image.sh` (только
добавление файлов новой оболочки), `crates/wili-comp/` (флаги командной строки).

## Что сделать
1. `winos-init` запускает `seatd` и `wili-comp` (вместо `winos-dwm` + `winos-shell`) с
   окружением сессии (`XDG_RUNTIME_DIR=/run/user/0` или текущее, `WINOS_ROOT`, локаль из
   `Settings.locale`, `XCURSOR_THEME=Adwaita`), перезапуск при падении (до 3 раз за минуту),
   после — откат на старую сессию `winos-dwm` (пока она в образе) и запись причины в
   `/var/log/wili-session.log`.
2. Живой режим с флешки: `wili-comp --installer` — сессия без дока, сразу окно `wili-install`
   (полноэкранное, без заголовка), кнопка «Попробовать WiLi OS» в установщике запускает обычную
   сессию. Установленная система — обычная сессия.
3. `wili-comp --exec <cmd>` уже есть — добавить автозапуск из
   `C:\Users\<имя>\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup` и
   `~/.config/autostart/*.desktop`.
4. Логи композитора — `/var/log/wili-comp.log` с ротацией (1 МБ × 3).

## Критерии приёмки
Сборка/clippy/тесты; Claude проверит в QEMU: загрузка образа сразу в новую оболочку,
установщик в живом режиме, откат при искусственном падении (`WILI_COMP_CRASH=1`).

## Отчёт исполнителя
(допиши сюда)
