//! How people, numbers and troubles look, in windows and on the screen of a call.

use favor_config::i18n::pick;

use crate::{Network, Sim, State};

/// The colours of [`tone`].
pub const TONES: [[u8; 3]; 8] =
    [[56, 189, 248], [129, 140, 248], [192, 132, 252], [244, 114, 182], [251, 146, 60], [250, 204, 21], [74, 222, 128], [45, 212, 191]];

/// One or two letters for the round sign of a person; none for a bare number.
pub fn letters(name: &str) -> String {
    let mut words = name.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphabetic()));
    match (words.next(), words.last()) {
        (Some(a), Some(b)) => a.to_uppercase().chain(b.to_uppercase()).collect(),
        (Some(a), None) => a.to_uppercase().collect(),
        _ => String::new(),
    }
}

/// The colour of a person or a number: always the same.
pub fn tone(of: &str) -> i32 {
    (of.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b)) % 8) as i32
}

/// A number in groups, as people read it; also one that is not typed to its end. Of countries
/// whose groups are not known here it stays as it is.
pub fn number(n: &str) -> String {
    let digits = n.strip_prefix('+').unwrap_or(n);
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return n.to_string();
    }
    let groups: &[usize] = match n.as_bytes() {
        [b'+', b'3', b'8', b'0', ..] if digits.len() <= 12 => &[3, 2, 3, 2, 2],
        [b'+', b'1' | b'7', ..] if digits.len() <= 11 => &[1, 3, 3, 2, 2],
        [b'0', ..] if digits.len() == 10 => &[3, 3, 2, 2],
        _ => return n.to_string(),
    };
    let (mut out, mut left) = (n[..n.len() - digits.len()].to_string(), digits);
    for g in groups {
        let (now, rest) = left.split_at((*g).min(left.len()));
        if now.is_empty() {
            break;
        }
        if left.len() < digits.len() {
            out.push(' ');
        }
        out.push_str(now);
        left = rest;
    }
    out
}

/// What helps against a trouble with the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Help {
    #[default]
    None,
    Unlock,
    TurnOn,
}

/// Why the card does not work, and the word on the button.
pub fn trouble(s: Option<&State>) -> (&'static str, Help) {
    let Some(s) = s else {
        return (pick("Служба мобильной связи не запущена", "The mobile network service does not run", "Служба мобільного зв'язку не запущена"), Help::None);
    };
    if !s.present {
        return (pick("В этом устройстве нет модема, или он ещё запускается", "This device has no modem, or it is still starting", "У цьому пристрої немає модема, або він ще запускається"), Help::None);
    }
    match s.sim {
        Sim::Unknown | Sim::Ready => {}
        Sim::Missing => return (pick("SIM-карта не вставлена", "There is no SIM card", "SIM-картку не вставлено"), Help::None),
        Sim::Broken => return (pick("SIM-карта не читается", "The SIM card cannot be read", "SIM-картка не читається"), Help::None),
        Sim::Locked => return (pick("Устройство привязано к другому оператору", "This device is locked to another operator", "Пристрій прив'язано до іншого оператора"), Help::None),
        Sim::Pin { .. } => return (pick("SIM-карта защищена PIN-кодом", "The SIM card is protected by a PIN", "SIM-картку захищено PIN-кодом"), Help::Unlock),
        Sim::Puk { .. } => return (pick("SIM-карта заблокирована", "The SIM card is locked", "SIM-картку заблоковано"), Help::Unlock),
    }
    match s.network {
        Network::Off if !s.settings.radio => (pick("Мобильная сеть выключена", "The mobile network is off", "Мобільну мережу вимкнено"), Help::TurnOn),
        Network::Off | Network::Searching => (pick("Ищу сеть", "Looking for a network", "Шукаю мережу"), Help::None),
        Network::Denied => (pick("Сеть не принимает эту SIM-карту", "The network does not accept this SIM card", "Мережа не приймає цю SIM-картку"), Help::None),
        Network::Home | Network::Roaming => ("", Help::None),
    }
}

pub fn help(h: Help) -> &'static str {
    match h {
        Help::None => "",
        Help::Unlock => pick("Разблокировать", "Unlock", "Розблокувати"),
        Help::TurnOn => pick("Включить", "Turn on", "Увімкнути"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_has_letters_and_a_number_has_none() {
        assert_eq!(letters("Леся Українка"), "ЛУ");
        assert_eq!(letters("anna (work) maria smith"), "AS");
        assert_eq!((letters("Bank").as_str(), letters("+380440000001").as_str()), ("B", ""));
        assert_eq!(tone("x"), tone("x"));
    }

    #[test]
    fn numbers_come_in_groups() {
        assert_eq!(number("+380440000001"), "+380 44 000 00 01");
        assert_eq!(number("0440000001"), "044 000 00 01");
        assert_eq!((number("+3804400").as_str(), number("+38").as_str(), number("+4930000000").as_str()), ("+380 44 00", "+38", "+4930000000"));
        assert_eq!((number("*100#").as_str(), number("Bank").as_str(), number("112").as_str(), number("").as_str()), ("*100#", "Bank", "112", ""));
    }
}
