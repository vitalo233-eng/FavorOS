# 37 — Проводник: сетевые места (SFTP, FTP, SMB, WebDAV) как в Nautilus

## Что хочет пользователь
Как в GNOME Files (Nautilus): «Другие места» → «Подключиться к серверу», ввод адреса
`sftp://`, `ftp://`, `smb://`, `dav(s)://`, запрос пароля, подключённый сервер в боковой панели с
кнопкой «отключить», список недавних серверов. Открытая удалённая папка работает как обычная:
копирование, перетаскивание, открытие файлов любыми программами (включая Windows-программы).

## Как устроено (решение Claude)
Подключение = **`rclone mount`** (FUSE, `/usr/bin/rclone` и setuid `fusermount3` в образе уже есть).
Удалённый сервер монтируется в `$XDG_RUNTIME_DIR/favor-net/<имя>` от имени пользователя, и дальше
Проводник открывает его как обычную папку. Никаких своих реализаций протоколов.

## 1. `crates/favor-sys/src/netplaces.rs` (новый; `pub mod netplaces;` в `lib.rs`)
```rust
pub enum Scheme { Sftp, Ftp, Ftps, Smb, Dav, Davs }
pub struct NetAddress { pub scheme: Scheme, pub host: String, pub port: Option<u16>,
                        pub user: String, pub path: String, pub share: String /* smb */ }
pub fn parse_address(s: &str) -> Result<NetAddress, ParseError>   // принимает и "user@host:/path" как sftp, "\\\\host\\share" как smb
pub struct Credentials { pub user: String, pub password: String, pub domain: String }
pub struct Mounted { pub address: String, pub mount_point: PathBuf, pub title: String }
pub fn mount(addr: &NetAddress, creds: &Credentials, runtime_dir: &Path) -> Result<Mounted, MountError>
pub fn unmount(mount_point: &Path) -> Result<(), MountError>
pub fn list_mounted(proc_mounts: &str, runtime_dir: &Path) -> Vec<Mounted>   // по /proc/mounts (fuse.rclone) внутри favor-net
```
- `mount`: собрать **конфигурацию rclone через переменные окружения**
  (`RCLONE_CONFIG_<NAME>_TYPE=sftp|ftp|smb|webdav`, `_HOST`, `_USER`, `_PORT`, `_PASS` — пароль
  через `rclone obscure` (запустить `rclone obscure -` с паролем на stdin), `_DOMAIN` для smb,
  `_URL`/`_VENDOR=other` для webdav, `_TLS=true`/`_EXPLICIT_TLS` для ftps), без файла `rclone.conf`
  с паролями на диске. Запуск: `rclone mount <name>:<path> <mount_point> --daemon --vfs-cache-mode writes
  --dir-cache-time 30s --volname <title>`; дождаться появления точки в `/proc/mounts` (до 15 с),
  иначе вернуть понятную ошибку с последними строками вывода rclone (неверный пароль, хост
  недоступен, нет такой шары — распознай эти три по тексту ошибки rclone и верни отдельные варианты
  `MountError`).
- `unmount`: `fusermount3 -u <mount_point>`, затем удалить пустой каталог.
- `title`: «host» или «share на host» (smb), «user@host» для sftp, если user задан.
- Тесты: разбор адресов всех видов (включая IPv6 `[::1]`, порт, пустой путь, `%20`), имя для
  переменных rclone из адреса, разбор `/proc/mounts` с `fuse.rclone`, распознавание трёх ошибок.

## 2. Хранение
- Недавние серверы (адреса без паролей, до 10) — `~/.local/share/favor-files/recent-servers`.
- Пароль «запомнить»: варианты как в Nautilus — «Не запоминать», «До выхода из системы» (в памяти
  процесса Проводника), «Навсегда» — файл `~/.local/share/favor-files/net-passwords` с правами
  `0600`, пароль в виде `rclone obscure` (это не шифрование — в отчёте так и напиши).

## 3. Интерфейс `favor-files` (красиво, см. правило «Красота»)
- Боковая панель: новый раздел **«Network»** (`@tr("Network")`) под «Drives»: подключённые сетевые
  места (иконка сервера/сети, название, кнопка «отключить» как у извлечения дисков), и строка
  **«Other Locations»** (`@tr("Other Locations")`), открывающая страницу ниже.
- Страница «Other Locations» (внутреннее место вроде `LOC_RECENT`/`LOC_TRASH`): список недавних
  серверов (клик — подключиться), внизу полоса «Connect to Server» с полем адреса
  (`@tr("Enter server address…")`), кнопкой `@tr("Connect")` и кнопкой «?» с всплывающей подсказкой
  о форматах (`sftp://`, `ftp://`, `smb://`, `davs://` с примерами).
- Диалог входа (стекло, как остальные диалоги `dialogs.slint`): заголовок с адресом, поля
  «Имя пользователя», «Пароль», «Домен» (только smb), переключатель «Анонимно» (ftp/smb),
  выбор запоминания пароля (три варианта), кнопки «Отмена»/«Подключиться», индикатор ожидания во
  время монтирования, ошибка красиво внутри диалога (не закрывая его).
- После подключения — сразу открыть точку монтирования. Монтирование и отключение — в фоновом
  потоке (интерфейс не замирает).
- Пустые/неверные адреса — подсказка под полем, а не ошибка в консоли.

## Можно менять
`crates/favor-sys/src/netplaces.rs` (+ строка в `lib.rs`), `crates/favor-files/src/` (новый файл
`netplaces.rs` + правки `main.rs`), `crates/favor-files/ui/*.slint`, `crates/favor-files/Cargo.toml`
(только добавить `favor-sys.workspace = true`, если его нет). Больше ничего. Строки — через `@tr` на
английском (переводы — Claude).

## Проверка
- `cargo build --offline -p favor-files` без предупреждений, `cargo test --offline -p favor-sys`
- Снимки: `cargo run --offline -p favor-files -- --screenshots /tmp/claude-1000/agy/shots37`
  (если такого режима нет — посмотри `crates/favor-files/src/shots.rs` и добавь снимки страницы
  «Other Locations» и диалога входа с демонстрационными данными только для режима снимков).

## Отчёт исполнителя

### Что сделано
1. **`crates/favor-sys/src/netplaces.rs`** (и `pub mod netplaces;` в `crates/favor-sys/src/lib.rs`):
   - Реализованы `Scheme` (`Sftp`, `Ftp`, `Ftps`, `Smb`, `Dav`, `Davs`), `NetAddress`, `ParseError`, `Credentials`, `Mounted`, `MountError`.
   - `parse_address`: разбор URL (`sftp://`, `ftp://`, `ftps://`, `smb://`, `dav://`, `davs://`), сокращений `user@host:/path` (SFTP) и `\\host\share[\subpath]` (SMB), IPv6 в квадратных скобках (`[::1]:2200`), портов, пустых путей и `%XX`-кодирования (`%20` и др.).
   - `rclone_remote_name`, `build_rclone_env`, `rclone_mount_spec`: формирование конфигурации `rclone` исключительно через переменные окружения `RCLONE_CONFIG_<NAME>_*` с `RCLONE_CONFIG=/dev/null` (без `rclone.conf` на диске), включая `_DOMAIN` для SMB, `_URL`/`_VENDOR=other` для WebDAV, `_TLS=true` (порт 990) / `_EXPLICIT_TLS=true` для FTPS и обфускацию пароля через `rclone obscure -` по stdin.
   - `mount` / `mount_with_obscured`: запуск `rclone mount <name>:<path> <mount_point> --daemon --vfs-cache-mode writes --dir-cache-time 30s --volname <title>`, ожидание появления точки в `/proc/mounts` до 15 с, очистка каталога при ошибке и классификация вывода `rclone` в отдельные варианты `MountError::{AuthFailed, HostUnreachable, ShareNotFound}` (+ `ToolMissing`, `Timeout`, `Io`, `Failed`) с последними строками вывода.
   - `unmount`: `fusermount3 -u <mount_point>` (с резервным `fusermount -u`), удаление метаданных и пустого каталога точки монтирования.
   - `list_mounted`: разбор `/proc/mounts` по `fuse.rclone` внутри `<runtime_dir>/favor-net` (с декодированием `\040` и чтением метаданных без паролей).
   - Юнит-тесты покрывают все виды адресов (включая IPv6, порты, пустые пути, `%20`, ошибки разбора), генерацию имён и env-переменных `rclone`, разбор `/proc/mounts` с `fuse.rclone` и распознавание всех трёх типов ошибок.

2. **Хранение в `crates/favor-files/src/netplaces.rs`** (и `favor-sys.workspace = true` в `crates/favor-files/Cargo.toml`):
   - Недавние серверы (до 10 канонических адресов без паролей) в `~/.local/share/favor-files/recent-servers`.
   - Хранение паролей в трёх режимах как в Nautilus:
     - `Forget` — не запоминать (удаляет ранее сохранённый пароль);
     - `Session` — в памяти процесса Проводника до выхода;
     - `Forever` — файл `~/.local/share/favor-files/net-passwords` с правами `0600` (и каталогом `0700`), пароль хранится в виде `rclone obscure`. **Важно:** `rclone obscure` — это обратимая обфускация, а не криптографическое шифрование; защита от других локальных пользователей обеспечивается правами `0600`.
   - Юнит-тесты проверяют дедупликацию/лимит 10 недавних серверов и режимы `PasswordStore` (включая проверку прав `0600`).

3. **Интерфейс `crates/favor-files/ui/` (`types.slint`, `sidebar.slint`, `netplaces.slint`, `dialogs.slint`, `files.slint`) и интеграция в `crates/favor-files/src/main.rs`**:
   - В боковой панели под «Drives» добавлен раздел `@tr("Network")`: подключённые сетевые места с иконкой `Icons.network-drive`, названием, протоколом, поддержкой Drag & Drop и кнопкой отключения (`Icons.eject`), а также пункт `@tr("Other Locations")`.
   - Добавлено виртуальное место `LOC_OTHER_LOCATIONS` (`network://other`) и страница `OtherLocationsView`: список подключённых серверов, список недавних серверов (клик подключает; иконка замка при сохранённых учётных данных; кнопка удаления при наведении), нижняя стеклянная полоса «Connect to Server» с полем `@tr("Enter server address…")`, кнопкой `@tr("Connect")`, инлайн-подсказкой под полем при пустом/неверном адресе и кнопкой «?» с всплывающим списком форматов (`sftp://`, `smb://`, `ftp://`, `ftps://`, `dav://`, `davs://`, `user@host:/path`, `\\host\share`), клик по примеру подставляет его в поле.
   - Добавлен стеклянный диалог входа `NetConnectDialog` (`dialogs.slint`): адрес и бейдж протокола в заголовке, переключатель «Connect anonymously» (для FTP/FTPS/SMB), поля Username, Domain (только SMB), Password (с показом/скрытием и индикатором сохранённого пароля), 3 варианта запоминания пароля, индикатор ожидания `Spinner` + «Connecting…», вывод ошибки внутри диалога без его закрытия.
   - Монтирование и отключение выполняются в фоновых потоках (`std::thread::spawn`); после успешного монтирования сразу открывается точка монтирования (хлебные крошки начинаются с названия сетевого места). Также сетевые адреса принимаются в адресной строке (`Ctrl+L`).
   - Все новые строки интерфейса вынесены через `@tr(...)` на английском (файлы переводов `i18n/` и `po/` не трогались согласно заданию).

4. **Снимки (`crates/favor-files/src/shots.rs`)**:
   - Добавлены снимки в тёмной и светлой темах (с демо-данными только для `--screenshots`): `16-other-locations-{dark,light}.png`, `17-other-locations-help-{dark,light}.png`, `18-net-connect-dialog-{dark,light}.png`.
   - Снимки просмотрены визуально: выровнены иконки и поля формы, привязан поповер `?` к кнопке, схлопнута кнопка удаления недавнего сервера вне наведения.

### Что не сделано / ограничения
- Живое монтирование реального удалённого сервера (SFTP/SMB/FTP/WebDAV) не запускалось в офлайн-песочнице; логика формирования окружения `rclone`, разбора `/proc/mounts` и распознавания ошибок проверена юнит-тестами.
- Переводы новых строк `@tr(...)` в `i18n/` и `po/` не добавлялись (по условию задания — на стороне Claude).

### Проверки
- `cargo test --offline -p favor-sys` — **35 passed, 0 failed**, без предупреждений.
- `cargo clippy --offline -p favor-sys` — без предупреждений в `favor-sys`.
- `cargo build --offline -p favor-files` — собралось чисто, без предупреждений.
- `cargo test --offline -p favor-files netplaces` — **2 passed, 0 failed**.
- `cargo run --offline -p favor-files -- --screenshots /tmp/claude-1000/agy/shots37` — успешно, снимки проверены в тёмной и светлой темах.
