# 33 — Настройки → «USB-устройства»: список устройств и выбор драйвера (Linux / Windows)

## Зачем
В FavorOS USB-устройство сможет работать либо через свой Linux-драйвер (как сейчас), либо через
Windows-драйвер производителя, который запускается изолированно в нашем Wine (KMDF из LiberNT).
Переключение устройства между драйверами (сервис) делает Claude отдельно. **Твоя часть** — данные
об устройствах, хранение выбора и красивая страница Настроек.

## Можно менять только эти файлы
- `crates/favor-sys/src/usb.rs` — новый; в `crates/favor-sys/src/lib.rs` одна строка `pub mod usb;`
- `crates/favor-config/src/lib.rs` — новая секция настроек `devices` (см. ниже) и её тесты
- `crates/favor-settings/src/usb.rs` — новый
- `crates/favor-settings/src/main.rs` — `mod usb;`, вызов `usb::wire(&ui)` рядом с `printers::wire(&ui)`,
  в массив `PAGES` добавить `(20, "17-usb")` (размер массива +1)
- `crates/favor-settings/ui/settings.slint` — новая страница, пункт в боковой панели, свойства/колбэки окна
Больше ничего не трогай. Строки интерфейса только через `@tr("...")` на английском (переводы сделает Claude).

## 1. `favor-sys/src/usb.rs` — устройства из sysfs (без новых зависимостей)
```rust
pub struct UsbDevice {
    pub sys_name: String,        // "1-2", "3-1.4" (имя каталога в /sys/bus/usb/devices)
    pub vendor_id: u16,          // idVendor
    pub product_id: u16,         // idProduct
    pub manufacturer: String,    // может быть пустым
    pub product: String,         // может быть пустым
    pub serial: String,          // может быть пустым
    pub speed_mbps: u32,         // speed (1.5 → 1, 12, 480, 5000 …)
    pub class: UsbClass,         // по bDeviceClass, а если 0 — по первому интерфейсу
    pub linux_driver: String,    // драйвер первого интерфейса (имя ссылки driver), пусто = нет
}
pub enum UsbClass { Audio, Communications, Hid, Printer, Storage, Video, Wireless, Hub, Vendor, Other }
pub fn list_devices(sys_root: &Path) -> Vec<UsbDevice>   // sys_root = "/sys/bus/usb/devices"
pub fn windows_driver_infs(inf_dir: &Path, vendor_id: u16, product_id: u16) -> Vec<PathBuf>
```
- `list_devices`: только каталоги устройств (имя без `:`), без корневых хабов (`usbN`) и без
  хабов (`bDeviceClass == 09`). Сортировка: по имени производителя, потом продукта.
- Классы интерфейсов: подкаталоги `<sys_name>:*/bInterfaceClass`; драйвер — `readlink <iface>/driver`
  (последний компонент пути).
- `windows_driver_infs`: файлы `*.inf` в `inf_dir` (обычно `drive_c/windows/inf`, регистр имён
  не важен), в тексте которых есть `USB\VID_xxxx&PID_yyyy` (hex, любой регистр, сравнивать без
  учёта регистра). Это значит: Windows-драйвер для устройства установлен (программой производителя).
- Тесты на временном каталоге (`tempfile` уже есть в dev-зависимостях? если нет — напиши в отчёт,
  а тест сделай на каталоге в `std::env::temp_dir()`): мышь HID с драйвером `usbhid`, флешка,
  хаб (должен быть пропущен), устройство с классом 0 и интерфейсом 03; INF с `USB\Vid_1532&Pid_0084`
  находится по `0x1532, 0x0084`.

## 2. `favor-config` — секция `devices`
```rust
#[serde(default)] pub struct Devices { pub usb: Vec<UsbRule> }
pub struct UsbRule { pub vendor_id: u16, pub product_id: u16, pub serial: String, pub driver: DriverStyle }
#[serde(rename_all = "snake_case")] pub enum DriverStyle { #[default] Linux, Windows }
impl Devices {
    pub fn driver_for(&self, vendor_id: u16, product_id: u16, serial: &str) -> DriverStyle
    pub fn set_driver(&mut self, vendor_id: u16, product_id: u16, serial: &str, driver: DriverStyle)
}
```
Поле `pub devices: Devices` в `Settings`. Правило с непустым `serial` важнее правила без него
(две одинаковые мыши можно настроить по-разному). `set_driver(.., Linux)` удаляет правило (Linux —
поведение по умолчанию, в файле не хранится). Тесты: круг сохранения/загрузки, приоритет serial,
удаление правила.

## 3. Страница Настроек (раздел 20)
- Пункт боковой панели сразу после «Printers»: `{ icon: Icons.usb, title: @tr("USB devices"), page: 20, sep: false }`.
- `PageHeader { title: @tr("USB devices"); subtitle: @tr("Connected devices and the driver each one uses") }`.
- Карточка на каждое устройство (стекло/поверхности `Theme`, как карточки принтеров и приложений):
  иконка по классу (есть `Icons.mouse`/`keyboard`/`printer`/`usb`/… — смотри `favor-ui/ui/icons.slint`,
  бери подходящие из существующих), название (product, иначе `@tr("USB device")`), производитель,
  `VID:PID` мелко и моноширинно, скорость (`USB 2.0 · 480 Mbit/s` и т. п.), текущий Linux-драйвер
  (`@tr("Linux driver: {}")` или `@tr("No Linux driver")`).
- Справа — сегментированный переключатель `Linux | Windows` (используй существующий компонент
  сегментов из Настроек). «Windows» недоступен, если `windows_driver_infs` пуст; тогда под
  переключателем подсказка `@tr("To use the Windows driver, install the manufacturer's Windows software for this device")`.
- При выборе «Windows» — плавно раскрывающееся пояснение:
  `@tr("The device works through its Windows driver, isolated from the system. If the driver fails, FavorOS switches the device back to its Linux driver.")`
- Пустое состояние (нет устройств): красивая заглушка с иконкой USB и `@tr("No USB devices connected")`.
- Список обновляется раз в 2 с, пока открыт раздел 20 (как у принтеров), чтение sysfs и INF — в
  фоновом потоке (см. `bg()` в `printers.rs`). Модель обновлять **на месте** (`Rc<VecModel>`), а не
  заменять каждый раз — иначе ломаются наведение и клики.
- Выбор сохраняется в `Settings.devices` (загрузить → изменить → `save`), C:\ берётся из
  `favor_config::favor_root().join("drive_c/windows/inf")`.

## Красота
Правило «Красота» из `tasks/README.md` обязательно: анимации появления карточек, наведение,
плавное раскрытие пояснения, тёмная и светлая темы. После сборки сделай снимки
`cargo run --offline -p favor-settings -- --screenshots /tmp/claude-1000/agy/shots33` и посмотри
`17-usb-dark.png` / `17-usb-light.png` сам.

## Проверка (должно проходить)
- `cargo build --offline -p favor-settings`
- `cargo test --offline -p favor-sys` и `cargo test --offline -p favor-config`
- `cargo clippy --offline -p favor-settings` без новых предупреждений

## Отчёт исполнителя
(допиши сюда)
