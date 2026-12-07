# 07c — Набор значков WiLi OS

Правила: `tasks/README.md`. Задание без Rust-кода: нужны SVG-файлы.

## Цель
Единый собственный набор значков для оболочки, приложений и всех разделов системы. Два вида:
**системные** (контурные, для меню, панели, настроек) и **значки приложений** (цветные, для
дока, лаунчера, окон).

## Можно менять
- `crates/wili-ui/ui/icons/` — системные значки (39 уже есть, их стиль — эталон; не меняй и не перерисовывай существующие файлы, только добавляй недостающие).
- `crates/wili-ui/ui/apps/` — значки приложений (создай).
- `crates/wili-ui/ui/icons.slint` — дописать новые значки в `global Icons` по образцу.
- `crates/wili-ui/ui/apps.slint` — новый `export global AppIcons { ... }` по тому же образцу,
  и строка `export { AppIcons } from "apps.slint";` в `crates/wili-ui/ui/lib.slint`.
- `crates/wili-ui/ui/icons/README.md` — список значков с назначением.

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
- Всё оригинальное, нарисованное для WiLi OS.
- Проверка: `cargo build --offline -p wili-ui` (Slint собирает все `@image-url`).

## Отчёт исполнителя
(допиши сюда)
