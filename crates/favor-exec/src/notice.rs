//! A small window about a program: why it will not work, or a question before something is undone.
//! `favor-win` may run as root, so the window is a child of the desktop user (`favor-win notice`).

use std::path::Path;
use std::process::{Command, Stdio};

use favor_config::i18n::pick;
use favor_config::tr;
use serde::{Deserialize, Serialize};

use crate::support::Trouble;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Level {
    Good = 1,
    #[default]
    Partly = 2,
    Serious = 3,
    Question = 4,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub heading: String,
    pub subtitle: String,
    pub facts: Vec<(String, String)>,
    pub note: String,
    pub level: Level,
    /// Empty: there is nothing to do but to close the window.
    pub primary: String,
    pub secondary: String,
    pub quiet: String,
    /// Enter does not mean the first button.
    pub careful: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Primary,
    /// Closed in any way.
    Secondary,
    Quiet,
    /// There is no screen to show it on.
    NoWindow,
}

/// Exit codes of the child: none of them is one a crash or a missing program gives.
const PRIMARY: i32 = 40;
const SECONDARY: i32 = 41;
const QUIET: i32 = 42;

/// Shows the window and waits. Whatever goes wrong is never the first button.
pub fn ask(n: &Notice) -> Choice {
    let (Ok(text), Ok(me)) = (serde_json::to_string(n), std::env::current_exe()) else { return Choice::NoWindow };
    // SAFETY: getuid is always safe.
    let mut c = if unsafe { libc::getuid() } == 0 && Path::new("/usr/bin/favor-box").exists() && crate::fixer::session_user_exists() {
        let mut c = Command::new("/usr/bin/favor-box");
        c.args(["as-user", "--"]).arg(me);
        c
    } else {
        Command::new(me)
    };
    let s = c.arg("notice").arg(format!("--data={text}")).stdin(Stdio::null()).stdout(Stdio::null()).status();
    match s.ok().and_then(|s| s.code()) {
        Some(PRIMARY) => Choice::Primary,
        Some(SECONDARY) => Choice::Secondary,
        Some(QUIET) => Choice::Quiet,
        _ => Choice::NoWindow,
    }
}

/// `favor-win notice`
pub fn show(data: &str) -> i32 {
    let Ok(n) = serde_json::from_str::<Notice>(data) else { return 1 };
    match crate::ask_ui::notice(&n) {
        Some(1) if !n.primary.is_empty() => PRIMARY,
        Some(3) if !n.quiet.is_empty() => QUIET,
        Some(_) => SECONDARY,
        None => 1,
    }
}

fn program(name: &str) -> (String, String) {
    (pick("Программа", "Program", "Програма").into(), favor_fileops::scripts::visible(name))
}

fn reason(text: &str) -> (String, String) {
    (pick("Причина", "Reason", "Причина").into(), text.into())
}

/// The words for what `support` found.
pub fn about_trouble(name: &str, t: Trouble) -> Notice {
    let (why, note) = match t {
        Trouble::Dos => (
            pick("Программа для DOS", "A program for DOS", "Програма для DOS").to_string(),
            pick(
                "Такие программы работают в эмуляторе DOS, например в DOSBox из магазина Favor Store.",
                "Programs like this work in a DOS emulator, for example DOSBox from Favor Store.",
                "Такі програми працюють в емуляторі DOS, наприклад у DOSBox з магазину Favor Store.",
            )
            .to_string(),
        ),
        Trouble::Bits16 => (
            pick("16-битная программа для старых версий Windows", "A 16-bit program for old versions of Windows", "16-бітна програма для старих версій Windows").to_string(),
            pick(
                "64-битная Windows такие программы тоже не запускает. Поищите у разработчика более новую версию.",
                "64-bit Windows does not run such programs either. Look for a newer version from the developer.",
                "64-бітна Windows такі програми теж не запускає. Пошукайте в розробника новішу версію.",
            )
            .to_string(),
        ),
        Trouble::Processor(p) => (
            tr!("Собрана для процессора {0}", "Built for a {0} processor", "Зібрано для процесора {0}", p),
            pick(
                "Скачайте версию для обычных компьютеров: в названии бывает x64, x86-64 или x86.",
                "Download the version for ordinary computers: its name often has x64, x86-64 or x86.",
                "Завантажте версію для звичайних комп'ютерів: у назві буває x64, x86-64 або x86.",
            )
            .to_string(),
        ),
        Trouble::Driver => (
            pick("Это драйвер Windows, а не программа", "This is a Windows driver, not a program", "Це драйвер Windows, а не програма").to_string(),
            pick(
                "Сам по себе он не запускается. Драйвер устройства ставится из файла .inf рядом с ним.",
                "It does not start by itself. The driver of a device is installed from the .inf file beside it.",
                "Сам по собі він не запускається. Драйвер пристрою встановлюється з файлу .inf поруч із ним.",
            )
            .to_string(),
        ),
        Trouble::Library => (
            pick("Это библиотека, а не программа", "This is a library, not a program", "Це бібліотека, а не програма").to_string(),
            pick("Запустите саму программу, которой она принадлежит.", "Start the program it belongs to.", "Запустіть саму програму, якій вона належить.").to_string(),
        ),
        Trouble::Damaged => (
            pick("Файл повреждён или это не программа Windows", "The file is damaged or is not a Windows program", "Файл пошкоджено або це не програма Windows").to_string(),
            pick("Скачайте его заново с сайта разработчика.", "Download it again from the developer's site.", "Завантажте його знову із сайту розробника.").to_string(),
        ),
        Trouble::EacWithoutLinux => (
            pick(
                "Разработчик игры не включил поддержку Linux в защите Easy Anti-Cheat",
                "The developer of the game has not switched on Linux support in Easy Anti-Cheat",
                "Розробник гри не ввімкнув підтримку Linux у захисті Easy Anti-Cheat",
            )
            .to_string(),
            pick(
                "Игра по сети недоступна, и FavorOS этого изменить не может. Одиночный режим может работать.",
                "Online play is not available, and FavorOS cannot change that. Single player may work.",
                "Гра мережею недоступна, і FavorOS цього змінити не може. Одиночний режим може працювати.",
            )
            .to_string(),
        ),
        Trouble::KernelAntiCheat(p) => (
            tr!("Защита {0} работает только в ядре Windows", "{0} works only in the kernel of Windows", "Захист {0} працює лише в ядрі Windows", p),
            pick(
                "Для Linux её нет, поэтому игра, скорее всего, не запустится или не пустит в сеть. FavorOS этого изменить не может.",
                "There is none for Linux, so the game most likely does not start or does not go online. FavorOS cannot change that.",
                "Для Linux його немає, тому гра, найімовірніше, не запуститься або не пустить у мережу. FavorOS цього змінити не може.",
            )
            .to_string(),
        ),
        Trouble::NoModule(p, module) => (
            tr!("На компьютере нет модуля {0} для Linux", "The {0} module for Linux is not on this computer", "На комп'ютері немає модуля {0} для Linux", p),
            tr!(
                "Он бесплатный: в библиотеке Steam включите показ инструментов и установите «{0}». Играть по сети получится, только если разработчик игры разрешил Linux.",
                "It is free: in the library of Steam show the tools and install “{0}”. Online play works only if the developer of the game has allowed Linux.",
                "Він безкоштовний: у бібліотеці Steam увімкніть показ інструментів і встановіть «{0}». Грати мережею вийде, лише якщо розробник гри дозволив Linux.",
                module
            ),
        ),
    };
    let last = t.is_final();
    Notice {
        heading: if last {
            pick("Эту программу запустить нельзя", "This program cannot run", "Цю програму запустити не можна")
        } else {
            pick("Игра по сети недоступна", "Online play is not available", "Гра мережею недоступна")
        }
        .into(),
        facts: vec![program(name), reason(&why)],
        note,
        level: if last { Level::Serious } else { Level::Partly },
        primary: if last { "" } else { pick("Всё равно запустить", "Start anyway", "Все одно запустити") }.into(),
        secondary: pick("Закрыть", "Close", "Закрити").into(),
        quiet: if last { "" } else { pick("Запускать без этого окна", "Start without this window", "Запускати без цього вікна") }.into(),
        ..Default::default()
    }
}

/// The program ended with an error and brings a driver of its own.
pub fn about_driver(name: &str, driver: &str) -> Notice {
    Notice {
        heading: pick("Программа закрылась с ошибкой", "The program closed with an error", "Програма закрилася з помилкою").into(),
        facts: vec![program(name), (pick("Драйвер", "Driver", "Драйвер").into(), favor_fileops::scripts::visible(driver))],
        note: pick(
            "Рядом с ней лежит её драйвер для ядра Windows. В Linux такие драйверы не загружаются, и без него она, возможно, не работает.",
            "It brings a driver for the kernel of Windows. Linux does not load such drivers, and the program may not work without it.",
            "Поруч із нею лежить її драйвер для ядра Windows. У Linux такі драйвери не завантажуються, і без нього вона, можливо, не працює.",
        )
        .into(),
        level: Level::Partly,
        secondary: pick("Закрыть", "Close", "Закрити").into(),
        ..Default::default()
    }
}

fn size(bytes: u64) -> String {
    let u = [pick("Б", "B", "Б"), pick("КБ", "KB", "КБ"), pick("МБ", "MB", "МБ"), pick("ГБ", "GB", "ГБ"), pick("ТБ", "TB", "ТБ")];
    let point = if pick("1,5", "1.5", "1,5").contains(',') { ',' } else { '.' };
    favor_fileops::fsops::human_size_localized(bytes, &u, point)
}

/// The first few, one in a line, and how many more there are.
fn some(all: &[String], most: usize) -> String {
    let mut v: Vec<String> = all.iter().take(most).map(|s| favor_fileops::scripts::visible(s)).collect();
    if all.len() > most {
        v.push(tr!("и ещё {0}", "and {0} more", "і ще {0}", all.len() - most));
    }
    v.join("\n")
}

/// The question before an installation is undone.
pub fn about_undo(title: &str, folders: &[String], p: &crate::installs::Plan, msi: bool, stays: &[String]) -> Notice {
    let mut facts = vec![program(title)];
    if !folders.is_empty() {
        facts.push((pick("Папки", "Folders", "Папки").into(), some(folders, 4)));
        facts.push((pick("Файлы", "Files", "Файли").into(), format!("{} · {}", p.files, size(p.size))));
    }
    if !p.links.is_empty() {
        facts.push((pick("Ярлыки", "Shortcuts", "Ярлики").into(), p.links.len().to_string()));
    }
    if p.registry() > 0 {
        facts.push((pick("Реестр", "Registry", "Реєстр").into(), tr!("Записей: {0}", "Entries: {0}", "Записів: {0}", p.registry())));
    }
    if !stays.is_empty() {
        facts.push((pick("Останется", "Stays", "Залишиться").into(), some(stays, 5)));
    }
    Notice {
        heading: pick("Отменить установку программы?", "Undo the installation of this program?", "Скасувати встановлення програми?").into(),
        subtitle: pick(
            "Удалится только то, что добавил установщик и что с тех пор не менялось.",
            "Only what the installer added and nobody changed since is removed.",
            "Видалиться лише те, що додав установник і що відтоді не змінювалося.",
        )
        .into(),
        facts,
        note: if msi {
            pick(
                "Файлы программы удалит установщик Windows, вернуть их из корзины нельзя.",
                "Windows Installer deletes the files of the program, they cannot be restored from the Trash.",
                "Файли програми видалить установник Windows, повернути їх із кошика не можна.",
            )
        } else {
            pick(
                "Файлы попадут в корзину, а записи реестра сохранятся в файл, чтобы их можно было вернуть.",
                "The files go to the Trash and the registry entries are saved to a file, so both can be restored.",
                "Файли потраплять до кошика, а записи реєстру збережуться у файл, щоб їх можна було повернути.",
            )
        }
        .into(),
        level: Level::Question,
        primary: pick("Отменить установку", "Undo installation", "Скасувати встановлення").into(),
        secondary: pick("Закрыть", "Close", "Закрити").into(),
        careful: true,
        ..Default::default()
    }
}

/// Why an installation is not undone.
pub fn about_no_undo(title: &str, h: &crate::installs::Hindrance) -> Notice {
    use crate::installs::Hindrance as H;
    let why = match h {
        H::Mixed => pick(
            "Одновременно работал другой установщик, поэтому нельзя точно сказать, что чьё.",
            "Another installer ran at the same time, so it is not certain what belongs to which.",
            "Одночасно працював інший установник, тому не можна точно сказати, що чиє.",
        )
        .to_string(),
        H::Shared(who) => tr!("Её папкой пользуется и {0}.", "{0} uses its folder too.", "Її папкою користується і {0}.", favor_fileops::scripts::visible(who)),
        H::Running => pick("Программа сейчас работает. Закройте её и попробуйте снова.", "The program is running. Close it and try again.", "Програма зараз працює. Закрийте її та спробуйте знову.").to_string(),
        H::Nothing => pick("От неё ничего не осталось.", "Nothing is left of it.", "Від неї нічого не залишилося.").to_string(),
    };
    Notice {
        heading: pick("Установку отменить нельзя", "The installation cannot be undone", "Встановлення скасувати не можна").into(),
        facts: vec![program(title), reason(&why)],
        note: pick("Ничего не изменено.", "Nothing was changed.", "Нічого не змінено.").into(),
        level: Level::Partly,
        secondary: pick("Закрыть", "Close", "Закрити").into(),
        ..Default::default()
    }
}

pub fn about_undone(title: &str, done: bool, saved: Option<String>) -> Notice {
    let mut facts = vec![program(title)];
    if let Some(s) = saved {
        facts.push((pick("Копия реестра", "Registry copy", "Копія реєстру").into(), s));
    }
    Notice {
        heading: if done {
            pick("Установка отменена", "The installation is undone", "Встановлення скасовано")
        } else {
            pick("Установка отменена не полностью", "The installation is not fully undone", "Встановлення скасовано не повністю")
        }
        .into(),
        facts,
        note: if done {
            String::new()
        } else {
            pick(
                "Часть файлов или записей осталась на месте. Уже убранные файлы лежат в корзине.",
                "Some files or entries are still in place. The files already removed are in the Trash.",
                "Частина файлів або записів залишилася на місці. Уже прибрані файли лежать у кошику.",
            )
            .into()
        },
        level: if done { Level::Good } else { Level::Serious },
        secondary: pick("Закрыть", "Close", "Закрити").into(),
        ..Default::default()
    }
}
