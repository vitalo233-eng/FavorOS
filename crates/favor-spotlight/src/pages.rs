//! Settings pages (`favor-settings --page NAME`), with the words people look for in the
//! languages of the interface.

use favor_config::tr;

pub struct Page {
    pub name: &'static str,
    pub title: String,
    pub keywords: &'static str,
}

/// Names known to `page_index` / `sound_tab` of favor-settings.
#[rustfmt::skip]
pub fn pages() -> Vec<Page> {
    let p = |name, title, keywords| Page { name, title, keywords };
    vec![
        p("appearance", tr!("Оформление", "Appearance", "Оформлення"), "theme dark light accent colour color wallpaper blur animations тема тёмная темная светлая обои цвет фон шпалери темна світла колір"),
        p("desktop", tr!("Рабочий стол", "Desktop", "Робочий стіл"), "icons widgets значки иконки виджеты піктограми віджети"),
        p("dock", tr!("Док и верхняя панель", "Dock and top bar", "Док і верхня панель"), "panel bar menu панель меню планшет tablet mode"),
        p("language", tr!("Язык и время", "Language and time", "Мова та час"), "region clock date timezone format регион часы дата пояс формат регіон годинник"),
        p("keyboard", tr!("Клавиатура", "Keyboard", "Клавіатура"), "layout shortcuts hotkeys keys раскладка сочетания горячие клавиши розкладка гарячі"),
        p("network", tr!("Сеть", "Network", "Мережа"), "wifi wi-fi ethernet internet vpn proxy интернет вайфай інтернет"),
        p("bluetooth", "Bluetooth".into(), "wireless headphones блютуз наушники навушники"),
        p("sound", tr!("Звук", "Sound", "Звук"), "audio volume speakers output громкость динамики колонки гучність"),
        p("equalizer", tr!("Эквалайзер", "Equalizer", "Еквалайзер"), "eq bass treble sound басы звук баси"),
        p("microphone", tr!("Микрофон", "Microphone", "Мікрофон"), "mic noise input шум шумоподавление"),
        p("mixer", tr!("Громкость программ", "Volume of programs", "Гучність програм"), "mixer apps микшер мікшер"),
        p("display", tr!("Экран", "Display", "Екран"), "monitor resolution scale refresh night light brightness монитор разрешение масштаб герц яркость ночной монітор яскравість"),
        p("graphics", tr!("Видеокарты", "Graphics cards", "Відеокарти"), "gpu nvidia amd intel vulkan видео відео"),
        p("processor", tr!("Процессор", "Processor", "Процесор"), "cpu core frequency clock turbo governor temperature ghz ядра частота герц турбо температура разгон ядро процесора"),
        p("power", tr!("Питание", "Power", "Живлення"), "battery charge sleep performance fan батарея заряд сон производительность акумулятор"),
        p("notifications", tr!("Уведомления", "Notifications", "Сповіщення"), "do not disturb quiet не беспокоить тихо не турбувати"),
        p("multitasking", tr!("Многозадачность", "Multitasking", "Багатозадачність"), "workspaces snap hot corners столы углы столи"),
        p("mouse", tr!("Мышь и тачпад", "Mouse and touchpad", "Миша та тачпад"), "pointer cursor scroll wheel middle paste speed курсор прокрутка колёсико колесико вставка скорость"),
        p("graphics-tablet", tr!("Графический планшет", "Graphics tablet", "Графічний планшет"), "pen stylus wacom huion pressure перо стилус"),
        p("apps", tr!("Программы по умолчанию", "Default programs", "Програми за замовчуванням"), "default apps browser mail startup браузер почта автозапуск пошта"),
        p("trust", "Favor Trust".into(), "block blocked allow programs signature blacklist журнал блокировка заблокировать разрешить программы запрет заблокувати блокування дозволити програми"),
        p("environments", tr!("Среды программ", "Program environments", "Середовища програм"), "windows android linux deb rpm apk wine exe"),
        p("gaming", tr!("Игры", "Gaming", "Ігри"), "game bar fps overlay игровая ігрова"),
        p("link", tr!("Связь устройств", "Device link", "Зв'язок пристроїв"), "phone tablet share телефон планшет"),
        p("privacy", tr!("Приватность", "Privacy", "Приватність"), "camera microphone passwords backup камера микрофон пароли копии мікрофон паролі"),
        p("profiles", tr!("Профили", "Profiles", "Профілі"), "focus modes work night battery scenario режим работа ночь сценарий робота ніч сценарій"),
        p("sync", tr!("Настройки на других устройствах", "Settings on other devices", "Налаштування на інших пристроях"), "sync transfer backup перенос синхронизация перенесення синхронізація"),
        p("captions", tr!("Живые субтитры", "Live captions", "Живі субтитри"), "subtitles speech text субтитры речь текст мовлення"),
        p("remote", tr!("Удалённый доступ", "Remote access", "Віддалений доступ"), "ssh rdp vnc удаленный"),
        p("firewall", tr!("Брандмауэр", "Firewall", "Брандмауер"), "ports security порты защита порти захист"),
        p("users", tr!("Пользователи", "Users", "Користувачі"), "account password login аккаунт пароль вход вхід"),
        p("printers", tr!("Принтеры", "Printers", "Принтери"), "print scanner печать друк"),
        p("usb", tr!("Устройства USB", "USB devices", "Пристрої USB"), "driver driver.inf драйвер"),
        p("disks", tr!("Диски", "Disks", "Диски"), "storage drives raid partition space место хранилище місце сховище"),
        p("accessibility", tr!("Специальные возможности", "Accessibility", "Спеціальні можливості"), "contrast large text reader zoom контраст крупный лупа"),
        p("updates", tr!("Обновления", "Updates", "Оновлення"), "update version upgrade версия обновить оновити"),
        p("about", tr!("О системе", "About the system", "Про систему"), "system version memory processor сведения процессор память"),
    ]
}

#[cfg(test)]
mod tests {
    /// Settings opens only the pages it knows: a name that is not there opened the first page.
    #[test]
    fn every_page_exists_in_settings() {
        let src = include_str!("../../favor-settings/src/main.rs");
        for p in super::pages() {
            assert!(src.contains(&format!("\"{}\"", p.name)), "{}", p.name);
        }
    }
}
