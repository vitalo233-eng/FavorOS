//! What people read about NFC, the same words everywhere.

use favor_config::i18n::pick;

use crate::content::Wrong;
use crate::{Failure, Trouble};

pub fn trouble(t: Trouble) -> &'static str {
    match t {
        Trouble::Gone => pick("Метку убрали слишком рано. Поднесите её ещё раз и подержите.", "The tag was taken away too early. Hold it again and keep it there.", "Мітку забрали зарано. Піднесіть її ще раз і потримайте."),
        Trouble::Refused => pick("Метка защищена от записи.", "The tag is write-protected.", "Мітку захищено від запису."),
        Trouble::Broken => pick("Данные на метке повреждены.", "The data on the tag is damaged.", "Дані на мітці пошкоджено."),
        Trouble::TooLong => pick("Это не помещается на метку.", "This does not fit on the tag.", "Це не вміщується на мітку."),
        Trouble::NotWritten => pick("Метка записалась неправильно. Попробуйте ещё раз.", "The tag was not written correctly. Try again.", "Мітка записалася неправильно. Спробуйте ще раз."),
        Trouble::Unable => pick("Эта карта или метка для записи не подходит.", "This card or tag cannot be written.", "Ця картка або мітка для запису не підходить."),
    }
}

pub fn failure(f: Failure) -> &'static str {
    match f {
        Failure::NoService => pick("Служба не отвечает", "The service does not answer", "Служба не відповідає"),
        Failure::Denied => pick("Это может только тот, кто вошёл в систему.", "Only the person who is logged in can do this.", "Це може лише той, хто увійшов у систему."),
        Failure::BadRequest | Failure::NotSaved => pick("Настройка NFC не сохранилась.", "The NFC setting was not saved.", "Налаштування NFC не збереглося."),
    }
}

pub fn wrong(w: Wrong) -> &'static str {
    match w {
        Wrong::Link => pick("Это не похоже на адрес сайта", "This does not look like a web address", "Це не схоже на адресу сайту"),
        Wrong::Empty => pick("Здесь пока пусто", "There is nothing here yet", "Тут поки що порожньо"),
        Wrong::WifiName => pick("Имя сети: от 1 до 32 знаков, русские буквы занимают по два.", "Network name: 1 to 32 characters, non-Latin letters count as two or more.", "Назва мережі: від 1 до 32 знаків, українські літери займають по два."),
        Wrong::WifiPassword => pick(
            "Пароль Wi-Fi — от 8 до 63 латинских букв, цифр и знаков",
            "A Wi-Fi password is 8 to 63 Latin letters, digits and symbols",
            "Пароль Wi-Fi — від 8 до 63 латинських літер, цифр і знаків",
        ),
        Wrong::Phone => pick("Это не похоже на номер телефона", "This does not look like a phone number", "Це не схоже на номер телефону"),
        Wrong::Mail => pick("Это не похоже на адрес почты", "This does not look like an e-mail address", "Це не схоже на адресу пошти"),
        Wrong::Place => pick("Широта от −90 до 90, долгота от −180 до 180", "Latitude from −90 to 90, longitude from −180 to 180", "Широта від −90 до 90, довгота від −180 до 180"),
        Wrong::TooLong => pick("Слишком длинный текст", "The text is too long", "Занадто довгий текст"),
    }
}
