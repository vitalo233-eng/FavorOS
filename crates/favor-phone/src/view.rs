//! How numbers, names and times look.

pub use favor_cell::look::{letters, number, tone};
use favor_cell::{Failure, Network, Sim, State};
use favor_config::i18n::pick;
use favor_config::tr;
use favor_ui::clock;

/// Days between, by the calendar.
fn days(a: &clock::DateTime, b: &clock::DateTime) -> i64 {
    // SAFETY: a zeroed tm is valid.
    let t = |d: &clock::DateTime| unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        (t.tm_year, t.tm_mon, t.tm_mday, t.tm_hour) = (d.year - 1900, d.month as i32 - 1, d.day as i32, 12);
        libc::timegm(&mut t)
    };
    (t(b) - t(a)) / 86400
}

pub fn day(at: i64, now: i64) -> String {
    let (a, b) = (clock::from_unix(at as libc::time_t), clock::from_unix(now as libc::time_t));
    let lang = favor_config::i18n::lang().to_string();
    match days(&a, &b) {
        0 => pick("Сегодня", "Today", "Сьогодні").into(),
        1 => pick("Вчера", "Yesterday", "Вчора").into(),
        2..=300 => clock::long_date(&a, &lang),
        _ => clock::full_date(&a, &lang),
    }
}

pub fn time(at: i64, h24: bool) -> String {
    clock::time_text(&clock::from_unix(at as libc::time_t), h24, false)
}

/// For a list: the time today, the date before.
pub fn when(at: i64, now: i64, h24: bool) -> String {
    let (a, b) = (clock::from_unix(at as libc::time_t), clock::from_unix(now as libc::time_t));
    match days(&a, &b) {
        0 => time(at, h24),
        1 => pick("Вчера", "Yesterday", "Вчора").into(),
        _ => clock::short_date(&a, favor_config::i18n::lang()),
    }
}

pub fn length(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// How many SMS a text makes, and how many letters still go into the last one.
pub fn parts(text: &str) -> (usize, usize) {
    const PLAIN: &str = "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞÆæßÉ !\"#¤%&'()*+,-./0123456789:;<=>?¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà";
    const TWICE: &str = "^{}\\[~]|€";
    let plain = text.chars().try_fold(0, |n, c| if PLAIN.contains(c) { Some(n + 1) } else { TWICE.contains(c).then_some(n + 2) });
    let (len, one, many) = plain.map_or_else(|| (text.encode_utf16().count(), 70, 67), |n| (n, 160, 153));
    if len <= one {
        (1, one - len)
    } else {
        let n = len.div_ceil(many);
        (n, n * many - len)
    }
}

pub use favor_cell::look::{help, trouble, Help};

pub fn failure(f: Failure) -> &'static str {
    match f {
        Failure::NoService => pick("Служба мобильной связи не отвечает", "The mobile network service does not answer", "Служба мобільного зв'язку не відповідає"),
        Failure::Denied => pick("Этой программе звонить нельзя", "This program may not call", "Цій програмі дзвонити не можна"),
        Failure::BadRequest => pick("Проверьте номер", "Check the number", "Перевірте номер"),
        Failure::NotSaved => pick("Не удалось сохранить", "Could not be saved", "Не вдалося зберегти"),
        Failure::NoModem => pick("Модем не найден", "No modem was found", "Модем не знайдено"),
        Failure::NoNetwork => pick("Нет сети", "There is no network", "Немає мережі"),
        Failure::WrongCode => pick("Код неверный", "The code is wrong", "Код неправильний"),
        Failure::AskFirst => pick("Это экстренный номер", "This is an emergency number", "Це екстрений номер"),
        Failure::Refused => pick("Модем или сеть отказали", "The modem or the network refused", "Модем або мережа відмовили"),
    }
}

pub fn tries(left: Option<u32>) -> String {
    left.map_or_else(String::new, |n| tr!("Осталось попыток: {0}", "Tries left: {0}", "Залишилося спроб: {0}", n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_counted_as_the_operator_does() {
        assert_eq!(parts("hello"), (1, 155));
        assert_eq!(parts("привет"), (1, 64));
        assert_eq!(parts(&"a".repeat(161)), (2, 145));
        assert_eq!(parts(&"я".repeat(71)), (2, 63));
        assert_eq!(parts("€"), (1, 158));
    }

    #[test]
    fn what_is_in_the_way_is_said() {
        favor_config::i18n::set_lang("en");
        let s = State { present: true, sim: Sim::Pin { tries: Some(3) }, ..State::default() };
        assert_eq!(trouble(Some(&s)).1, Help::Unlock);
        let mut s = State { present: true, sim: Sim::Ready, network: Network::Off, ..State::default() };
        s.settings.radio = false;
        assert_eq!(trouble(Some(&s)).1, Help::TurnOn);
        s.network = Network::Home;
        assert_eq!(trouble(Some(&s)).0, "");
        assert!(!trouble(None).0.is_empty());
    }

    #[test]
    fn days_are_named() {
        favor_config::i18n::set_lang("en");
        let noon = 1_798_286_400;
        assert_eq!((day(noon, noon).as_str(), day(noon - 86400, noon).as_str()), ("Today", "Yesterday"));
        assert_eq!((length(65).as_str(), length(3661).as_str()), ("1:05", "1:01:01"));
    }
}
