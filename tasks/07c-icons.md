# 07c — Набор значков FavorOS

Правила: `tasks/README.md`. Задание без Rust-кода: нужны SVG-файлы.

## Цель
Единый собственный набор значков для оболочки, приложений и всех разделов системы. Два вида:
**системные** (контурные, для меню, панели, настроек) и **значки приложений** (цветные, для
дока, лаунчера, окон).

## Можно менять
- `crates/favor-ui/ui/icons/` — системные значки (39 уже есть, их стиль — эталон; не меняй и не перерисовывай существующие файлы, только добавляй недостающие).
- `crates/favor-ui/ui/apps/` — значки приложений (создай).
- `crates/favor-ui/ui/icons.slint` — дописать новые значки в `global Icons` по образцу.
- `crates/favor-ui/ui/apps.slint` — новый `export global AppIcons { ... }` по тому же образцу,
  и строка `export { AppIcons } from "apps.slint";` в `crates/favor-ui/ui/lib.slint`.
- `crates/favor-ui/ui/icons/README.md` — список значков с назначением.

## Системные значки (стиль как у существующих)
SVG 24×24, `fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round"
stroke-linejoin="round"`, без цветов (Slint перекрашивает через `colorize`), простые формы,
визуально одной толщины и размера с уже существующими (`monitor`, `wifi`, `bluetooth`…).
Нужны минимум (имена файлов = имена в `Icons`):
- панель/трей: `volume-mute`, `volume-low`, `wifi-off`, `wifi-1`, `wifi-2`, `bluetooth-off`,
  `battery-charging`, `battery-low`, `brightness`, `moon` (не беспокоить), `bell`, `lock`,
  `logout`, `restart`, `sleep`, `screenshot`, `keyboard-layout`;
- окна: `close`, `minimize`, `maximize`, `restore`, `snap-left`, `snap-right`;
- навигация/действия: `back`, `forward`, `up`, `home`, `refresh`, `plus`, `minus`, `more`
  (три точки), `menu`, `edit`, `copy`, `cut`, `paste`, `trash`, `download`, `upload`,
  `share`, `star`, `pin`, `unpin`, `eye`, `eye-off`, `filter`, `sort`, `grid`, `list`,
  `chevron-left`, `chevron-up`, `chevron-down`, `external`, `warning`, `error`, `question`;
- файлы/места: `folder`, `folder-open`, `file`, `file-text`, `file-image`, `file-audio`,
  `file-video`, `file-archive`, `file-code`, `file-exe`, `desktop-folder`, `documents`,
  `downloads`, `pictures`, `music`, `videos`, `drive`, `usb`, `network-drive`, `recycle`;
- разделы параметров: `display`, `dock`, `panel`, `language`, `time`, `users`, `password`,
  `firewall`, `ssh`, `printer`, `mouse`, `touchpad`, `gamepad`, `apps-default`, `privacy`,
  `accessibility`, `notifications`, `storage-usage`, `backup`, `developer`.

## Значки приложений
SVG 64×64, цветные: скруглённый квадрат (радиус 14) с мягким вертикальным градиентом и
лёгким бликом сверху, внутри — белый (или почти белый) символ приложения; общая палитра
системы — глубокий синий/индиго/фиолетовый с акцентами голубого (#38BDF8), бирюзового,
кораллового, янтарного. Узнаваемые, но НЕ копирующие значки macOS/Windows/GNOME/других
продуктов. Нужны: `files` (проводник), `settings`, `terminal`, `store` (магазин приложений),
`monitor` (диспетчер задач), `firewall`, `installer`, `launcher` (все программы, сетка),
`text-editor`, `calculator`, `image-viewer`, `media-player`, `browser`, `archive`,
`disks`, `help`, `wine` (запуск Windows-программ), `updates`, `default-app` (для программ
без своего значка).

## Требования
- Валидный SVG без внешних ссылок, шрифтов и текста; только path/rect/circle/ellipse/
  linearGradient. Компактно, без лишних групп и метаданных редакторов.
- Всё оригинальное, нарисованное для FavorOS.
- Проверка: `cargo build --offline -p favor-ui` (Slint собирает все `@image-url`).

## Отчёт исполнителя

### Что сделано
- **Системные значки (`crates/favor-ui/ui/icons/`)**:
  - Все 45 существующих SVG-файлов оставлены без изменений.
  - Добавлено 78 недостающих контурных SVG-значков (`24×24`, `fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"`, только `path`/`rect`/`circle`/`ellipse`, без групп, текста и метаданных):
    - панель/трей (9 новых): `volume-low`, `wifi-off`, `wifi-1`, `wifi-2`, `bluetooth-off`, `battery-charging`, `battery-low`, `screenshot`, `keyboard-layout` (остальные из списка уже существовали);
    - окна (5 новых): `minimize`, `maximize`, `restore`, `snap-left`, `snap-right` (`close` уже существовал);
    - навигация/действия (28 новых): `back`, `forward`, `up`, `home`, `refresh`, `minus`, `more`, `menu`, `edit`, `copy`, `cut`, `paste`, `trash`, `upload`, `share`, `pin`, `unpin`, `eye`, `eye-off`, `filter`, `sort`, `list`, `chevron-up`, `chevron-down`, `external`, `warning`, `error`, `question` (`plus`, `download`, `star`, `grid`, `chevron-left` уже существовали);
    - файлы/места (17 новых): `folder-open`, `file`, `file-image`, `file-audio`, `file-video`, `file-archive`, `file-code`, `file-exe`, `desktop-folder`, `documents`, `downloads`, `pictures`, `videos`, `drive`, `usb`, `network-drive`, `recycle` (`folder`, `file-text`, `music` уже существовали);
    - разделы параметров (19 новых): `display`, `dock`, `panel`, `language`, `time`, `users`, `password`, `firewall`, `ssh`, `printer`, `mouse`, `touchpad`, `apps-default`, `privacy`, `accessibility`, `notifications`, `storage-usage`, `backup`, `developer` (`gamepad` уже существовал).
  - Итого в `Icons` — 123 системных значка.
- **Значки приложений (`crates/favor-ui/ui/apps/`)**:
  - Создано 19 оригинальных цветных SVG-значков (`64×64`, скруглённый квадрат `rx="14"` с вертикальным градиентом, верхним бликом, лёгкой внутренней кромкой и белым/светлым символом в палитре FavorOS; только `defs`/`linearGradient`/`stop`/`rect`/`path`/`circle`/`ellipse`, без групп, текста и внешних ссылок):
    `files`, `settings`, `terminal`, `store`, `monitor`, `firewall`, `installer`, `launcher`, `text-editor`, `calculator`, `image-viewer`, `media-player`, `browser`, `archive`, `disks`, `help`, `wine`, `updates`, `default-app`.
- **Slint-модули и документация**:
  - В `crates/favor-ui/ui/icons.slint` дописаны все 78 новых свойств `out property <image> ...: @image-url("icons/....svg");` в `export global Icons`.
  - Создан `crates/favor-ui/ui/apps.slint` с `export global AppIcons` для всех 19 значков приложений.
  - В `crates/favor-ui/ui/lib.slint` добавлен экспорт `export { AppIcons } from "apps.slint";`.
  - Создан `crates/favor-ui/ui/icons/README.md` с полным каталогом и назначением всех 123 системных значков и 19 значков приложений.

### Что не сделано
- Всё запланированное по заданию выполнено полностью.

### Проверка
- `cargo build --manifest-path /home/sotiomake/.gemini/antigravity/scratch/favoros/Cargo.toml --offline -p favor-ui` — успешно, без предупреждений в `favor-ui` (присутствует только существующее предупреждение манифеста workspace про `favor-wallpaper`).
- `cargo clippy --manifest-path /home/sotiomake/.gemini/antigravity/scratch/favoros/Cargo.toml --offline -p favor-ui` — успешно, без замечаний по `favor-ui`.

### Вопросы
- Вопросов нет. Замечание: `gallery.slint` сейчас импортирует только компоненты из `lib.slint`, но не ссылается на свойства `Icons`/`AppIcons` напрямую (Slint проверяет синтаксис и модули при сборке `favor-ui`, а фактическая растеризация `@image-url` произойдёт при использовании этих свойств в компонентах).
