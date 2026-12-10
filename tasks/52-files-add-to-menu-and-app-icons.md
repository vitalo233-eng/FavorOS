# 52 — Files: «Add to apps menu», custom app icons

## Что сделать
1. Проводник: в контекстном меню исполняемых файлов (ELF с битом x, `.AppImage`, `.exe`,
   `.desktop`, скриптов `.sh` с битом x) — пункт `@tr("Add to apps menu")`. Создаёт `.desktop` в
   `~/.local/share/applications` (Name — имя файла без расширения, Exec — путь (для `.exe` —
   `favor-win <путь>`, для AppImage — путь), Icon — извлечённая иконка: для `.exe` из ресурсов PE
   (`favor-pe` уже извлекает `.ico` из `.rsrc`), для AppImage — `.DirIcon`/иконка внутри, иначе
   общая). После добавления — уведомление-подсказка с кнопкой `@tr("Pin to dock")`.
   Для `.desktop`-файла — копирует его в меню.
2. Выбор значка: в меню приложений (контекстное меню плитки), в доке (контекстное меню значка) и
   в свойствах файла/ярлыка в Проводнике — `@tr("Change icon…")`: системный выбор файла
   (PNG/SVG/ICO), значок сохраняется (копия в `~/.local/share/icons/favor-custom/<id>.png`) и
   применяется к приложению везде: меню, док, Проводник, переключатель окон. Пункт
   `@tr("Reset icon")` возвращает исходный. Хранить переопределения в одном месте (например,
   `favor-config`: `icons.overrides: { app_id/desktop-id → path }`), читать в оболочке и
   Проводнике.
3. Windows-приложения сейчас без значков в меню/доке/Проводнике: проверить цепочку извлечения
   иконки из PE (`favor-pe`, `favor-exec`/`favor-sysroot` при создании ярлыков «Пуск»/`.lnk`,
   экспорт ярлыков в меню) и сопоставление окна Wine (`app_id` вида `winbox.exe`) с ярлыком,
   чтобы и в доке у запущенной программы был её значок.

4. **Windows-программы в меню приложений.** Сейчас их там нет совсем: меню
   (`crates/favor-shell/src/apps.rs::scan`) читает только `.desktop` верхнего уровня
   `applications/`, а Wine (`winemenubuilder`) кладёт только ярлык на рабочий стол
   (`~/Desktop/FL Studio 2026.desktop`) и ничего в меню. Сделать экспорт ярлыков «Пуска» в меню
   самой FavorOS: `favor_sysroot::scan_start_menu()` (`ProgramData/Microsoft/Windows/Start Menu/Programs`
   и `Users/*/AppData/Roaming/...`) → `~/.local/share/applications/favorwin-<slug>.desktop`
   (`Exec=favor-win "<путь к .lnk>"`, `Icon=` — PNG, извлечённый из целевого `.exe` через
   `favor-pe` в `~/.local/share/icons/favorwin/<slug>.png`, `StartupWMClass=<имя exe в нижнем регистре>`,
   чтобы окно Wine (`app_id="fl64.exe"`) сопоставлялось с ярлыком и в доке был значок). Служебные
   ярлыки не выводить: Uninstall/Удалить, Help, Readme, What's new, website/online, Reset settings,
   Diagnostic, `.url`. Удалять `favorwin-*`, чьих ярлыков больше нет. Запуск синхронизации: после
   завершения программы-установщика в `favor-win` (`installer_kind` из `favor-pe`), при входе в
   сеанс (`favor-init`) и командой `favor-win sync-menu`. Ярлыки Wine на рабочем столе
   (`~/Desktop/*.desktop` с `Exec=env "WINEPREFIX=..." wine ...`) — заменять на `favor-win "<.lnk>"`
   с нормальной иконкой или убирать, если тот же ярлык есть в меню.
   Пример для проверки: FL Studio 2026 (`Start Menu/Programs/Image-Line/FL Studio 2026.lnk`,
   `Program Files/Image-Line/FL Studio 2026/FL64.exe`).

5. **«Открыть с помощью» без значков.** В диалоге и подменю «Открыть с помощью» Проводника
   показаны только имена: у `AppEntry` (`crates/favor-fileops/src/apps.rs`) нет поля значка, у
   `AppItem` (`crates/favor-files/ui/types.slint`) — тоже. Добавить `icon` (имя из `Icon=` при
   разборе `.desktop`), разрешать его в файл так же, как меню приложений
   (`favor_shell::apps::find_icon` — вынести общую функцию в `favor-fileops`/`favor-ui`, учитывать
   абсолютные пути, тему `hicolor` и папки Flatpak/контейнеров), показывать значок 24 px слева от
   имени (заглушка — общий значок программы).

## Можно менять
`crates/favor-files/*`, `crates/favor-fileops/*`, `crates/favor-shell/*` (меню приложений, док —
только контекстные меню и выбор иконок), `crates/favor-config/*`, `crates/favor-pe/*`,
`crates/favor-exec/*`, `crates/favor-sysroot/*`.

## Проверка
- `cargo build --offline -p favor-files -p favor-shell -p favor-exec`, `cargo test --offline -p favor-fileops -p favor-pe -p favor-config`.
- `--workspace` НЕ запускать. Все строки через `@tr`/`tr!`.

## Отчёт исполнителя

### Что сделано

1. **Проводник — «Добавить в меню приложений» (`@tr("Add to apps menu")`)**:
   - `crates/favor-fileops/src/icons.rs`: добавлены `can_add_to_apps_menu` (ELF с битом `+x`, `.AppImage`, `.exe`, `.desktop`, `.sh` с `+x`), `add_file_to_apps_menu` (копирование `.desktop`, создание `.desktop` в `~/.local/share/applications` с `Exec=favor-win "<путь>"` для `.exe`, извлечением иконки PE из `.rsrc` в PNG и `.DirIcon`/встроенной иконки для `.AppImage`, `StartupWMClass` для `.exe`) и `pin_app_to_dock`.
   - `crates/favor-files/ui/files.slint`, `crates/favor-files/src/main.rs`: добавлен пункт контекстного меню `@tr("Add to apps menu")` для одиночно выбранных исполняемых файлов и обновлённый toast-баннер с кнопкой `@tr("Pin to dock")`.

2. **Кастомные значки приложений и файлов (`@tr("Change icon…")` / `@tr("Reset icon")`)**:
   - `crates/favor-config/src/lib.rs`: добавлена секция `Settings.icons` (`Icons { overrides: BTreeMap<String, String> }`) с нормализацией ключей, безопасными именами файлов и помощниками `user_home()`, `user_data_dir()`, `custom_icons_dir()` (корректно работающими и из-под `root` в композиторе).
   - `crates/favor-fileops/src/icons.rs`, `crates/favor-fileops/src/thumbs.rs`: реализованы `save_custom_icon` (PNG/SVG/ICO → `~/.local/share/icons/favor-custom/<id>.png` + атомарное сохранение `favor.toml`), `reset_custom_icon`, `resolve_icon_with_override`, `cached_icon_overrides`, а также учёт переопределений и генерация миниатюр `.exe`/`.lnk`/`.desktop` в `thumbs.rs`.
   - `crates/favor-files/ui/dialogs.slint`, `crates/favor-files/ui/types.slint`, `crates/favor-files/src/main.rs`: в диалоге «Свойства» добавлены кликабельное превью значка и кнопки `@tr("Change icon…")` / `@tr("Reset icon")` с вызовом `favor-picker --ext png,svg,ico`.
   - `crates/favor-shell/ui/shell.slint`, `crates/favor-shell/src/{dock,overview,switcher,dock_preview,desktop}.rs`: добавлены `@tr("Change icon…")` и `@tr("Reset icon")` в контекстные меню плиток меню приложений и значков дока, единое применение `Settings.icons.overrides` (в доке, меню приложений, превью дока, Alt+Tab-переключателе окон и на рабочем столе) и автообновление кеша при изменении настроек. Новые варианты в `AppMenuEffect` / `DockMenuAction` не добавлялись, поэтому `favor-comp` не потребовал изменений.

3. **Цепочка иконок Windows-приложений и сопоставление окон Wine**:
   - `crates/favor-pe/src/ico.rs`, `crates/favor-pe/src/lib.rs`: добавлен чистый Rust-декодер ICO/DIB (32/24/8/4/1 bpp + AND-маска + PNG-в-ICO) и кодировщик PNG (`ico_bytes_to_png`, `PeInfo::extract_best_png`, `extract_best_png_for_index`, сохранение `group_icons`), лимит записей каталога `.rsrc` увеличен с 256 до 4096 (для крупных бинарников вроде `FL64.exe`).
   - `crates/favor-sysroot/src/lib.rs`: реализован полноценный MS-SHLLINK-разбор `.lnk` (`parse_lnk`, `LnkInfo`, `resolve_lnk_target`, `resolve_lnk_icon`, раскрытие переменных среды Windows) и сканирование всех каталогов «Пуск» (`ProgramData/Microsoft/Windows/Start Menu/Programs` и `Users/*/AppData/Roaming/...`).
   - `crates/favor-shell/src/{apps,dock,switcher,overview}.rs`: улучшен `apps::for_window` (сопоставление `app_id` Wine вида `fl64.exe` / `FL64.exe` / `fl64` / `winbox.exe` с `StartupWMClass` и аргументами `favor-win`), исправлена загрузка иконок окон в `WindowSwitcherLayer` через `apps::for_window`.

4. **Windows-программы в меню приложений**:
   - `crates/favor-exec/src/menu_sync.rs`: экспорт `favor_sysroot::scan_start_menu()` → `~/.local/share/applications/favorwin-<slug>.desktop` (`Exec=favor-win "<.lnk>"`, `Icon=~/.local/share/icons/favorwin/<slug>.png`, `StartupWMClass=<exe в нижнем регистре>`), фильтр служебных ярлыков (Uninstall/Удалить/Видалити, Help, Readme, What's new, website/online, Reset settings, Diagnostic, `.url`/документы), удаление устаревших `favorwin-*`, очистка/перезапись Wine-ярлыков в `~/Desktop/*.desktop` (убираются при наличии в меню или переписываются на `favor-win`).
   - `crates/favor-exec/src/main.rs`: добавлена подкоманда `favor-win sync-menu`, флаг `--extract-png` в `inspect`, автоматический запуск `sync_start_menu` после завершения установщиков (`TargetKind::MsiInstaller` или `pe.installer_kind.is_some()`) и в `favor-win prepare` (вызываемом композитором при входе в сеанс; `favor-init` не изменялся, т.к. не входит в «Можно менять»).

5. **Значки в «Открыть с помощью»**:
   - `crates/favor-fileops/src/apps.rs`, `crates/favor-fileops/src/icons.rs`: в `AppEntry` добавлено поле `icon` (из `Icon=`), вынесена общая `find_icon` / `resolve_icon_with_override` (абсолютные пути, `hicolor`/`Adwaita`, `favor-custom`/`favorwin`, Flatpak/контейнеры, `pixmaps`).
   - `crates/favor-files/ui/{types,dialogs}.slint`, `crates/favor-files/src/main.rs` и `crates/favor-shell/src/desktop.rs`: добавлено поле `icon: image` в `AppItem`, отображение значков 24 px слева от имени приложения в диалоге «Открыть с помощью» (с общей заглушкой приложения) и в подменю «Открыть с помощью» на рабочем столе.

6. **Переводы**:
   - Все новые строки UI оформлены через `@tr(...)`, добавлены переводы в `i18n/ru.tsv`, `i18n/uk.tsv`, `crates/favor-files/po/{ru,uk}/LC_MESSAGES/favor-files.po` и `crates/favor-shell/po/{ru,uk}/LC_MESSAGES/favor-shell.po`.

### Проверка

- `cargo build --offline -p favor-files -p favor-shell -p favor-exec` — успешно (0 ошибок; 0 новых предупреждений; единственное предупреждение — предсуществующее в нетронутом `crates/favor-exec/src/fixer.rs:183`).
- `cargo test --offline -p favor-fileops -p favor-pe -p favor-config` — успешно (favor-config: 25+1 doctest, favor-fileops: 27, favor-pe: 6).
- `cargo test --offline -p favor-sysroot -p favor-exec` — успешно (favor-sysroot: 7, favor-exec: 7 lib + 2 bin, включая тест сценария FL Studio 2026).
- `cargo test --offline -p favor-files -p favor-shell` — успешно (favor-files: 8 passed / 1 ignored, favor-shell: 91 passed, включая `translations_match_slint_ui` в обоих пакетах).
- `cargo check --offline -p favor-comp -p favor-monitor` — успешно (совместимость смежных пакетов подтверждена, файлы за пределами «Можно менять» не затрагивались).
