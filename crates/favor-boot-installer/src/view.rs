//! What the window says about a state.

use crate::engine::{Check, Failure, Net, Report, Stage, State};
use crate::server::Trouble;
use crate::tr;

/// What the large button does.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Act {
    #[default]
    None,
    Access,
    ToLoader,
    /// Held, not pressed.
    Install,
    Again,
    Stop,
    UnlockPage,
    /// Where a newer program lies.
    Site,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mood {
    #[default]
    Calm,
    Good,
    Bad,
}

#[derive(Clone, PartialEq)]
pub struct Row {
    pub good: bool,
    pub text: String,
    pub hint: String,
}

#[derive(Default)]
pub struct View {
    /// 0 connect, 1 check, 2 write, 3 done.
    pub step: i32,
    pub mood: Mood,
    pub title: String,
    pub line: String,
    pub rows: Vec<Row>,
    /// Numbered things to do on the device.
    pub list: Vec<String>,
    /// The error in the words of the device or the system.
    pub detail: String,
    pub act: Act,
    pub button: String,
    pub second: Act,
    pub second_button: String,
    /// Below zero: no ring.
    pub share: f32,
    pub tablet: bool,
    /// The keys to hold glow on the picture.
    pub keys: bool,
    pub busy: bool,
}

fn row(c: Check, good: bool) -> Row {
    let (text, hint) = match c {
        Check::Loader => (tr!("Режим загрузчика", "Boot loader mode", "Режим завантажувача"),
            tr!("Устройство в другом режиме fastboot. Кнопка внизу переведёт его в нужный.", "The device is in another fastboot mode. The button below switches it to the right one.", "Пристрій в іншому режимі fastboot. Кнопка внизу переведе його в потрібний.")),
        Check::Unlocked => (tr!("Разблокировка загрузчика", "Boot loader unlocking", "Розблокування завантажувача"),
            tr!("Загрузчик заблокирован. Его разблокирует только официальный способ производителя, при этом данные на устройстве стираются.", "The boot loader is locked. Only the maker's official way unlocks it, and it erases the data on the device.", "Завантажувач заблоковано. Його розблоковує лише офіційний спосіб виробника, при цьому дані на пристрої стираються.")),
        Check::Battery => (tr!("Заряд батареи", "Battery charge", "Заряд батареї"),
            tr!("Батарея почти пуста. Зарядите устройство и подключите снова.", "The battery is almost empty. Charge the device and connect it again.", "Батарея майже порожня. Зарядіть пристрій і підключіть знову.")),
        Check::Places => (tr!("Разделы загрузки", "Boot partitions", "Розділи завантаження"),
            tr!("Разделы этого устройства отличаются от ожидаемых. Ставить Favor Boot сюда нельзя.", "The partitions of this device are not the expected ones. Favor Boot cannot go here.", "Розділи цього пристрою відрізняються від очікуваних. Встановлювати Favor Boot сюди не можна.")),
        Check::Room => (tr!("Место для FavorOS", "Room for FavorOS", "Місце для FavorOS"),
            tr!("Раздел данных слишком мал. Возможно, память поделена с другой системой.", "The data partition is too small. The memory may be shared with another system.", "Розділ даних замалий. Можливо, пам'ять поділена з іншою системою.")),
    };
    Row { good, text, hint: if good { String::new() } else { hint } }
}

fn again(v: &mut View) {
    (v.act, v.button) = (Act::Again, tr!("Проверить снова", "Check again", "Перевірити знову"));
}

fn checked(r: &Report, v: &mut View) {
    v.step = 1;
    v.tablet = r.device.tablet;
    v.rows = r.checks.iter().map(|&(c, good)| row(c, good)).collect();
    v.title = r.device.name.clone();
    if r.ready() {
        v.mood = Mood::Good;
        v.line = tr!("Всё готово. Favor Boot займёт место загрузки Android, и Android перестанет запускаться. Ваши файлы сотрёт только установка FavorOS, её вы подтвердите на самом устройстве.",
            "All is ready. Favor Boot takes the place Android starts from, so Android will no longer start. Your files are erased only by the installation of FavorOS, which you confirm on the device itself.",
            "Усе готово. Favor Boot займе місце завантаження Android, і Android перестане запускатися. Ваші файли зітре лише встановлення FavorOS, його ви підтвердите на самому пристрої.");
        (v.act, v.button) = (Act::Install, tr!("Удерживайте, чтобы установить", "Hold to install", "Утримуйте, щоб установити"));
        return;
    }
    v.mood = Mood::Bad;
    v.line = tr!("Пока ставить нельзя.", "It cannot be installed yet.", "Поки встановлювати не можна.");
    let bad = |c: Check| r.checks.contains(&(c, false));
    again(v);
    if bad(Check::Loader) {
        (v.second, v.second_button) = (v.act, std::mem::take(&mut v.button));
        (v.act, v.button) = (Act::ToLoader, tr!("Перевести в нужный режим", "Switch the mode", "Перевести в потрібний режим"));
    } else if bad(Check::Unlocked) {
        (v.second, v.second_button) = (Act::UnlockPage, tr!("Как разблокировать", "How to unlock", "Як розблокувати"));
    }
}

fn server(t: &Trouble, v: &mut View) {
    v.mood = Mood::Bad;
    match t {
        Trouble::Newer => {
            v.title = tr!("Нужна новая версия программы", "A newer program is needed", "Потрібна нова версія програми");
            v.line = tr!("Скачайте свежий установщик на сайте FavorOS.", "Download the current installer from the FavorOS site.", "Завантажте свіжий установник на сайті FavorOS.");
            (v.act, v.button) = (Act::Site, tr!("Открыть сайт", "Open the site", "Відкрити сайт"));
        }
        Trouble::Wrong => {
            v.title = tr!("Файлы не прошли проверку", "The files did not pass the check", "Файли не пройшли перевірку");
            v.line = tr!("С сервера пришло не то, что мы опубликовали. На устройство ничего не записано.", "What came from the server is not what we published. Nothing was written to the device.", "Із сервера надійшло не те, що ми опублікували. На пристрій нічого не записано.");
        }
        Trouble::Net(why) => {
            v.title = tr!("Нет связи с сервером", "No connection to the server", "Немає зв'язку із сервером");
            v.line = tr!("Проверьте интернет на компьютере. Образы Favor Boot берутся с favoros.pp.ua.", "Check the internet on this computer. The images of Favor Boot come from favoros.pp.ua.", "Перевірте інтернет на комп'ютері. Образи Favor Boot беруться з favoros.pp.ua.");
            v.detail = why.clone();
        }
        Trouble::Stopped => {}
    }
}

fn keep_plugged() -> String {
    tr!("Не отключайте кабель и не выключайте устройство.", "Do not unplug the cable or switch the device off.", "Не від'єднуйте кабель і не вимикайте пристрій.")
}

pub fn view(state: &State, net: &Net) -> View {
    let mut v = View { share: -1.0, ..View::default() };
    match (state, net) {
        (State::Search { .. } | State::Many, Net::Trouble(t)) => {
            server(t, &mut v);
            return v;
        }
        (State::Search { near: true }, Net::Waiting) => {
            v.title = tr!("Связываюсь с сервером…", "Contacting the server…", "Зв'язуюся із сервером…");
            v.busy = true;
            return v;
        }
        _ => {}
    }
    match state {
        State::Search { near } => {
            v.keys = true;
            v.title = tr!("Подключите телефон или планшет", "Connect a phone or a tablet", "Підключіть телефон або планшет");
            v.line = if *near {
                tr!("Устройство на кабеле, но в нём запущена система. Переведите его в режим загрузчика.", "A device is on the cable, but its system is running. Bring it into the boot loader mode.", "Пристрій на кабелі, але в ньому запущена система. Переведіть його в режим завантажувача.")
            } else {
                tr!("Программа сама найдёт устройство и проверит, подходит ли оно.", "The program finds the device by itself and checks whether it fits.", "Програма сама знайде пристрій і перевірить, чи він підходить.")
            };
            v.list = vec![
                tr!("Выключите устройство.", "Switch the device off.", "Вимкніть пристрій."),
                tr!("Удерживайте вместе «громкость вниз» и питание, пока не появится надпись FASTBOOT.", "Hold volume down and power together until the word FASTBOOT appears.", "Утримуйте разом «гучність вниз» і живлення, доки не з'явиться напис FASTBOOT."),
                tr!("Соедините его с компьютером кабелем USB.", "Connect it to the computer with a USB cable.", "З'єднайте його з комп'ютером кабелем USB."),
            ];
        }
        State::Many => {
            v.mood = Mood::Bad;
            v.title = tr!("Подключено несколько устройств", "Several devices are connected", "Підключено кілька пристроїв");
            v.line = tr!("Оставьте на кабеле только то, на которое ставите Favor Boot.", "Leave only the one that gets Favor Boot on the cable.", "Залиште на кабелі лише той, на який встановлюєте Favor Boot.");
        }
        State::Denied { trouble } => {
            v.step = 1;
            v.title = tr!("Нужен доступ к устройству", "Access to the device is needed", "Потрібен доступ до пристрою");
            v.line = tr!("Linux не даёт обычным программам говорить с ним по USB. Система спросит ваш пароль, доступ откроется только к этому устройству.", "Linux does not let ordinary programs talk to it over USB. The system asks for your password and opens this one device only.", "Linux не дозволяє звичайним програмам говорити з ним через USB. Система запитає ваш пароль, доступ відкриється лише до цього пристрою.");
            v.detail = trouble.clone().unwrap_or_default();
            (v.act, v.button) = (Act::Access, tr!("Разрешить доступ", "Allow access", "Дозволити доступ"));
        }
        State::NoDriver { trouble } => {
            v.step = 1;
            v.title = tr!("Windows не знает это устройство", "Windows does not know this device", "Windows не знає цього пристрою");
            v.line = tr!("Назначу ему драйвер WinUSB, который уже есть в Windows. Скачивать ничего не нужно, Windows спросит разрешение.", "I will give it the WinUSB driver that is already part of Windows. Nothing is downloaded; Windows asks for permission.", "Призначу йому драйвер WinUSB, який уже є у Windows. Завантажувати нічого не потрібно, Windows запитає дозвіл.");
            v.detail = trouble.clone().unwrap_or_default();
            (v.act, v.button) = (Act::Access, tr!("Назначить драйвер", "Set the driver", "Призначити драйвер"));
        }
        State::Silent => {
            v.step = 1;
            v.mood = Mood::Bad;
            v.title = tr!("Устройство не отвечает", "The device does not answer", "Пристрій не відповідає");
            v.line = tr!("Переподключите кабель, лучше к другому разъёму. Если не поможет, снова войдите в режим загрузчика.", "Plug the cable in again, better into another port. If that does not help, enter the boot loader mode again.", "Перепідключіть кабель, краще до іншого роз'єму. Якщо не допоможе, знову увійдіть у режим завантажувача.");
            again(&mut v);
        }
        State::Foreign { product } => {
            v.step = 1;
            v.mood = Mood::Bad;
            v.title = tr!("Это устройство пока не поддерживается", "This device is not supported yet", "Цей пристрій поки не підтримується");
            v.line = match net {
                Net::Here(l) => tr!("Favor Boot есть для: {}.", "Favor Boot exists for: {}.", "Favor Boot є для: {}.", l.devices.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ")),
                _ => String::new(),
            };
            v.detail = product.clone();
        }
        State::Checked(r) => checked(r, &mut v),
        State::Work { device, stage, share } => {
            v.step = 2;
            v.busy = true;
            v.tablet = device.tablet;
            v.share = *share;
            match stage {
                Stage::Download => {
                    v.title = tr!("Скачиваю Favor Boot", "Downloading Favor Boot", "Завантажую Favor Boot");
                    v.line = tr!("Устройство пока не тронуто.", "The device is not touched yet.", "Пристрій поки не зачеплено.");
                    (v.second, v.second_button) = (Act::Stop, tr!("Отменить", "Cancel", "Скасувати"));
                }
                Stage::Write(i, n) => {
                    v.title = tr!("Записываю на {}", "Writing to {}", "Записую на {}", device.name);
                    v.line = keep_plugged();
                    v.detail = tr!("Раздел {} из {}", "Partition {} of {}", "Розділ {} із {}", i, n);
                }
                Stage::Verify => {
                    v.title = tr!("Сверяю записанное", "Checking what was written", "Звіряю записане");
                    v.line = keep_plugged();
                }
                Stage::Restart => {
                    v.title = tr!("Перезапускаю устройство", "Restarting the device", "Перезапускаю пристрій");
                    v.line = keep_plugged();
                }
            }
        }
        State::Done { device } => {
            v.step = 3;
            v.mood = Mood::Good;
            v.tablet = device.tablet;
            v.title = tr!("Favor Boot записан", "Favor Boot is written", "Favor Boot записано");
            v.line = tr!("{} запускается с него. Дальше всё на экране устройства, кабель больше не нужен.", "{} starts from it now. The rest happens on its screen, the cable is no longer needed.", "{} запускається з нього. Далі все на екрані пристрою, кабель більше не потрібен.", device.name);
            v.list = vec![
                tr!("Если FavorOS уже установлена, она запустится сама. Больше ничего не нужно.", "If FavorOS is installed already, it starts by itself. Nothing else is needed.", "Якщо FavorOS уже встановлена, вона запуститься сама. Більше нічого не потрібно."),
                tr!("Подключите устройство к зарядке и к Wi-Fi.", "Connect the device to a charger and to Wi-Fi.", "Підключіть пристрій до зарядки та до Wi-Fi."),
                tr!("Выберите установку FavorOS через интернет.", "Choose the installation of FavorOS over the internet.", "Виберіть встановлення FavorOS через інтернет."),
                tr!("Подтвердите стирание данных удержанием кнопки.", "Confirm the erasing of the data by holding the button.", "Підтвердьте стирання даних утриманням кнопки."),
            ];
            (v.second, v.second_button) = (Act::Again, tr!("Ещё одно устройство", "Another device", "Ще один пристрій"));
        }
        State::Failed { device, failure } => {
            v.step = 2;
            v.mood = Mood::Bad;
            v.tablet = device.tablet;
            v.title = tr!("Не получилось", "It did not work", "Не вийшло");
            let begun = tr!("Часть уже записана, поэтому не перезагружайте устройство: оставьте его в режиме загрузчика и повторите установку.", "A part is already written, so do not restart the device: leave it in the boot loader mode and install again.", "Частину вже записано, тому не перезавантажуйте пристрій: залиште його в режимі завантажувача та повторіть встановлення.");
            match failure {
                Failure::Server(t) => server(t, &mut v),
                Failure::Lost { begun: b } => {
                    v.title = tr!("Связь с устройством прервалась", "The connection to the device was lost", "Зв'язок із пристроєм перервався");
                    v.line = if *b { begun } else { tr!("На него ничего не записано. Проверьте кабель и повторите.", "Nothing was written to it. Check the cable and try again.", "На нього нічого не записано. Перевірте кабель і повторіть.") };
                }
                Failure::Refused { begun: b, words } => {
                    v.title = tr!("Устройство отказалось от записи", "The device refused to write", "Пристрій відмовився від запису");
                    v.line = if *b { begun } else { tr!("На него ничего не записано.", "Nothing was written to it.", "На нього нічого не записано.") };
                    v.detail = words.clone();
                }
                Failure::Differs => {
                    v.title = tr!("Записалось не то", "What was written differs", "Записалося не те");
                    v.line = begun;
                }
                Failure::Changed => {
                    v.line = tr!("Состояние устройства изменилось. На него ничего не записано, проверьте его ещё раз.", "The state of the device has changed. Nothing was written to it, check it once more.", "Стан пристрою змінився. На нього нічого не записано, перевірте його ще раз.");
                }
            }
            if v.act == Act::None {
                (v.act, v.button) = (Act::Again, tr!("Повторить", "Try again", "Повторити"));
            }
        }
    }
    v
}
