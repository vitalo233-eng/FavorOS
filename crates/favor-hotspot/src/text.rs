//! What people read about the hotspot, the same words in Settings, the quick menu and notices.

use favor_config::i18n::pick;
use favor_config::tr;

use crate::{Failure, Notice, Uplink, UplinkKind, Why};

/// Why it cannot be switched on.
pub fn why(w: Why) -> &'static str {
    match w {
        Why::NoCard => pick("Wi-Fi адаптер не обнаружен", "No Wi-Fi adapter found", "Wi-Fi адаптер не знайдено"),
        Why::NoPoint => pick(
            "Эта карта Wi-Fi умеет только подключаться к сетям, раздавать она не может.",
            "This Wi-Fi card can only join networks, it cannot share.",
            "Ця карта Wi-Fi вміє лише підключатися до мереж, роздавати вона не може.",
        ),
        Why::NoChannel => pick(
            "В этой стране карте Wi-Fi не разрешён ни один канал для раздачи. Проверьте страну Wi-Fi.",
            "In this country the Wi-Fi card may not share on any channel. Check the Wi-Fi country.",
            "У цій країні карті Wi-Fi не дозволено жодного каналу для роздачі. Перевірте країну Wi-Fi.",
        ),
        Why::OneThing => pick(
            "Интернет приходит по Wi-Fi, а эта карта не может одновременно принимать и раздавать. Подключите кабель или USB-модем.",
            "The internet comes over Wi-Fi, and this card cannot receive and share at the same time. Connect a cable or a USB modem.",
            "Інтернет надходить через Wi-Fi, а ця карта не може одночасно приймати й роздавати. Підключіть кабель або USB-модем.",
        ),
        Why::WifiChannel => pick(
            "Ваша сеть Wi-Fi работает на канале, где раздавать нельзя. Подключитесь к сети 2,4 ГГц или по кабелю.",
            "Your Wi-Fi network uses a channel where sharing is not allowed. Join a 2.4 GHz network or connect a cable.",
            "Ваша мережа Wi-Fi працює на каналі, де роздавати не можна. Підключіться до мережі 2,4 ГГц або кабелем.",
        ),
        Why::RadioOff => pick("Wi-Fi выключен", "Wi-Fi is off", "Wi-Fi вимкнено"),
        Why::Firewall => pick(
            "Брандмауэр не выпускает исходящие соединения. Разрешите их в Настройках → Брандмауэр.",
            "The firewall lets no connections out. Allow them in Settings → Firewall.",
            "Брандмауер не випускає вихідні з'єднання. Дозвольте їх у Налаштуваннях → Брандмауер.",
        ),
        Why::Failed => pick(
            "Карта Wi-Fi не смогла начать раздачу. Попробуйте другой диапазон.",
            "The Wi-Fi card could not start sharing. Try another band.",
            "Карта Wi-Fi не змогла почати роздачу. Спробуйте інший діапазон.",
        ),
        Why::Idle => pick("Никто не подключался.", "Nobody was connected.", "Ніхто не підключався."),
        Why::WifiLost => pick(
            "Пропала сеть Wi-Fi, из которой брался интернет.",
            "The Wi-Fi network the internet came from is gone.",
            "Зникла мережа Wi-Fi, з якої брався інтернет.",
        ),
        Why::WifiWanted => pick(
            "Компьютер подключается к сети Wi-Fi, а карта не может делать и то и другое.",
            "The computer is joining a Wi-Fi network, and the card cannot do both.",
            "Комп'ютер підключається до мережі Wi-Fi, а карта не може робити і те, і те.",
        ),
    }
}

pub fn notice_title() -> &'static str {
    pick("Точка доступа выключена", "Hotspot is off", "Точку доступу вимкнено")
}

pub fn notice(n: &Notice) -> String {
    match n.why {
        Why::Idle if n.minutes > 0 => format!("{} ({})", why(n.why), tr!("{} мин", "{} min", "{} хв", n.minutes)),
        w => why(w).into(),
    }
}

pub fn failure(f: Failure) -> &'static str {
    match f {
        Failure::NoService => pick("Служба не отвечает", "The service does not answer", "Служба не відповідає"),
        Failure::Denied => pick("Это может только тот, кто вошёл в систему.", "Only the person who is logged in can do this.", "Це може лише той, хто увійшов у систему."),
        Failure::BadName => pick("Имя сети: от 1 до 32 знаков, русские буквы занимают по два.", "Network name: 1 to 32 characters, non-Latin letters count as two or more.", "Назва мережі: від 1 до 32 знаків, українські літери займають по два."),
        Failure::BadPassword => pick(
            "Пароль Wi-Fi — от 8 до 63 латинских букв, цифр и знаков",
            "A Wi-Fi password is 8 to 63 Latin letters, digits and symbols",
            "Пароль Wi-Fi — від 8 до 63 латинських літер, цифр і знаків",
        ),
        Failure::BadRequest | Failure::NotSaved => pick("Настройки точки доступа не сохранились.", "The hotspot settings were not saved.", "Налаштування точки доступу не збереглися."),
    }
}

/// «Cable», «Wi-Fi “Home”», «VPN “Office”».
pub fn uplink(u: &Uplink) -> String {
    let kind = match u.kind {
        UplinkKind::Cable => pick("Кабель", "Cable", "Кабель"),
        UplinkKind::Wifi => "Wi-Fi",
        UplinkKind::Usb => pick("USB-модем", "USB modem", "USB-модем"),
        UplinkKind::Mobile => pick("Мобильная сеть", "Mobile network", "Мобільна мережа"),
        UplinkKind::Vpn => "VPN",
    };
    if u.name.is_empty() { kind.into() } else { format!("{kind} · {}", u.name) }
}
