//! Local time, localized date strings (ru/uk/en) and the month grid for the shell.
//! Time zone: `Settings.locale.timezone` is applied by setting `TZ` before `localtime_r`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: i32,
    /// 1..=12
    pub month: u32,
    /// 1..=31
    pub day: u32,
    /// 0 = Monday … 6 = Sunday
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Current local time in the given IANA zone (e.g. "Europe/Kyiv"); empty = system default.
pub fn now(zone: &str) -> DateTime {
    if !zone.is_empty() {
        // The shell sets TZ from its main thread before formatting the clock.
        std::env::set_var("TZ", zone);
    }
    unsafe { libc_tzset() };
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    from_unix(secs)
}

extern "C" {
    #[link_name = "tzset"]
    fn libc_tzset();
}

pub fn from_unix(secs: libc::time_t) -> DateTime {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    DateTime {
        year: tm.tm_year + 1900,
        month: tm.tm_mon as u32 + 1,
        day: tm.tm_mday as u32,
        weekday: ((tm.tm_wday + 6) % 7) as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
    }
}

const WD_RU: [&str; 7] = ["понедельник", "вторник", "среда", "четверг", "пятница", "суббота", "воскресенье"];
const WD_UK: [&str; 7] = ["понеділок", "вівторок", "середа", "четвер", "пʼятниця", "субота", "неділя"];
const WD_EN: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const WDS_RU: [&str; 7] = ["пн", "вт", "ср", "чт", "пт", "сб", "вс"];
const WDS_UK: [&str; 7] = ["пн", "вт", "ср", "чт", "пт", "сб", "нд"];
const WDS_EN: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
// Genitive ("7 декабря") and nominative ("Декабрь 2026") forms.
const MG_RU: [&str; 12] = ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"];
const MG_UK: [&str; 12] = ["січня", "лютого", "березня", "квітня", "травня", "червня", "липня", "серпня", "вересня", "жовтня", "листопада", "грудня"];
const MN_RU: [&str; 12] = ["Январь", "Февраль", "Март", "Апрель", "Май", "Июнь", "Июль", "Август", "Сентябрь", "Октябрь", "Ноябрь", "Декабрь"];
const MN_UK: [&str; 12] = ["Січень", "Лютий", "Березень", "Квітень", "Травень", "Червень", "Липень", "Серпень", "Вересень", "Жовтень", "Листопад", "Грудень"];
const MN_EN: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const MS_RU: [&str; 12] = ["янв", "фев", "мар", "апр", "мая", "июн", "июл", "авг", "сен", "окт", "ноя", "дек"];
const MS_UK: [&str; 12] = ["січ", "лют", "бер", "кві", "тра", "чер", "лип", "сер", "вер", "жов", "лис", "гру"];
const MS_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// True when the language's names and patterns come from CLDR data instead of the tables here.
fn from_cldr(lang: &str) -> bool {
    !matches!(lang, "ru" | "uk" | "en")
}

fn cldr(lang: &str, key: &str) -> Option<&'static str> {
    favor_config::i18n::cldr_of(lang, key)
}

/// Fills a CLDR date pattern ({weekday} {month} {day} …) for `t`.
fn fill(lang: &str, pattern: &str, t: &DateTime) -> String {
    let get = |k: String| cldr(lang, &k).unwrap_or("").to_string();
    pattern
        .replace("{weekday_abbr}", &get(format!("@day_abbr_fmt.{}", t.weekday)))
        .replace("{weekday}", &get(format!("@day.{}", t.weekday)))
        .replace("{month_abbr}", &get(format!("@month_abbr.{}", t.month)))
        .replace("{month_sa}", &get(format!("@month.{}", t.month)))
        .replace("{month_num}", &t.month.to_string())
        .replace("{month}", &get(format!("@month_fmt.{}", t.month)))
        .replace("{day}", &t.day.to_string())
        .replace("{year}", &t.year.to_string())
}

/// A date in a CLDR language, or `None` when its data is missing.
fn cldr_date(lang: &str, key: &str, t: &DateTime) -> Option<String> {
    cldr(lang, key).map(|p| fill(lang, p, t))
}

/// First day of the week for the calendar: true when it is Sunday.
pub fn sunday_first(lang: &str) -> bool {
    match lang {
        "ru" | "uk" => false,
        "en" => true,
        _ => cldr(lang, "@first_day") == Some("6"),
    }
}

fn pick<'a>(lang: &str, ru: &'a [&'a str], uk: &'a [&'a str], en: &'a [&'a str]) -> &'a [&'a str] {
    match lang {
        "ru" => ru,
        "uk" => uk,
        _ => en,
    }
}

/// Panel clock: "04:20" (24 h) / "4:20 AM", optional seconds.
pub fn time_text(t: &DateTime, h24: bool, seconds: bool) -> String {
    let (h, suffix) = if h24 {
        (t.hour, "")
    } else {
        (if t.hour.is_multiple_of(12) { 12 } else { t.hour % 12 }, if t.hour < 12 { " AM" } else { " PM" })
    };
    let hh = if h24 { format!("{h:02}") } else { h.to_string() };
    if seconds {
        format!("{hh}:{:02}:{:02}{suffix}", t.minute, t.second)
    } else {
        format!("{hh}:{:02}{suffix}", t.minute)
    }
}

/// Panel date: "пн, 7 дек" / "Mon, Dec 7".
pub fn short_date(t: &DateTime, lang: &str) -> String {
    if from_cldr(lang) {
        if let Some(d) = cldr_date(lang, "@pattern.short_date", t) {
            return d;
        }
    }
    let wd = pick(lang, &WDS_RU, &WDS_UK, &WDS_EN)[t.weekday as usize];
    let m = pick(lang, &MS_RU, &MS_UK, &MS_EN)[t.month as usize - 1];
    if lang == "ru" || lang == "uk" {
        format!("{wd}, {} {m}", t.day)
    } else {
        format!("{wd}, {m} {}", t.day)
    }
}

/// Greeting / lock screen date: "понедельник, 7 декабря" / "Monday, December 7".
pub fn long_date(t: &DateTime, lang: &str) -> String {
    if from_cldr(lang) {
        if let Some(d) = cldr_date(lang, "@pattern.long_date", t) {
            return d;
        }
    }
    let wd = pick(lang, &WD_RU, &WD_UK, &WD_EN)[t.weekday as usize];
    match lang {
        "ru" => format!("{wd}, {} {}", t.day, MG_RU[t.month as usize - 1]),
        "uk" => format!("{wd}, {} {}", t.day, MG_UK[t.month as usize - 1]),
        _ => format!("{wd}, {} {}", MN_EN[t.month as usize - 1], t.day),
    }
}

/// Month names in the nominative case: "Январь", "January".
pub fn month_names(lang: &str) -> Vec<String> {
    if from_cldr(lang) {
        let v: Vec<String> = (1..=12).filter_map(|m| cldr(lang, &format!("@month.{m}")).map(str::to_string)).collect();
        if v.len() == 12 {
            return v;
        }
    }
    pick(lang, &MN_RU, &MN_UK, &MN_EN).iter().map(|s| s.to_string()).collect()
}

/// "вторник, 8 декабря 2026" / "Tuesday, December 8, 2026".
pub fn full_date(t: &DateTime, lang: &str) -> String {
    if from_cldr(lang) {
        if let Some(d) = cldr_date(lang, "@pattern.full_date", t) {
            return d;
        }
    }
    match lang {
        "ru" | "uk" => format!("{} {}", long_date(t, lang), t.year),
        _ => format!("{}, {}", long_date(t, lang), t.year),
    }
}

/// "Декабрь 2026" for the calendar header.
pub fn month_title(year: i32, month: u32, lang: &str) -> String {
    if from_cldr(lang) {
        let t = DateTime { year, month, day: 1, weekday: weekday_of(year, month, 1), hour: 0, minute: 0, second: 0 };
        if let Some(d) = cldr_date(lang, "@pattern.month_year", &t) {
            return d;
        }
    }
    format!("{} {year}", pick(lang, &MN_RU, &MN_UK, &MN_EN)[month as usize - 1])
}

/// Weekday headers in display order (Monday first for ru/uk, Sunday first for en).
pub fn weekday_headers(lang: &str) -> Vec<String> {
    if from_cldr(lang) {
        let names: Vec<String> = (0..7).filter_map(|d| cldr(lang, &format!("@day_short.{d}")).map(str::to_string)).collect();
        if names.len() == 7 {
            if sunday_first(lang) {
                let mut v = vec![names[6].clone()];
                v.extend_from_slice(&names[..6]);
                return v;
            }
            return names;
        }
    }
    let names: Vec<String> = pick(lang, &WDS_RU, &WDS_UK, &WDS_EN)
        .iter()
        .map(|s| {
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect();
    if lang == "ru" || lang == "uk" {
        names
    } else {
        let mut v = vec![names[6].clone()];
        v.extend_from_slice(&names[..6]);
        v
    }
}

/// 0 night (0–5), 1 morning (6–11), 2 day (12–17), 3 evening (18–23).
pub fn part_of_day(hour: u32) -> i32 {
    match hour {
        6..=11 => 1,
        12..=17 => 2,
        18..=23 => 3,
        _ => 0,
    }
}

pub fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(y) => 29,
        _ => 28,
    }
}

/// Weekday of a date, 0 = Monday (Sakamoto's method).
pub fn weekday_of(y: i32, m: u32, d: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let sunday0 = (y + y / 4 - y / 100 + y / 400 + T[m as usize - 1] + d as i32).rem_euclid(7);
    ((sunday0 + 6) % 7) as u32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub day: u32,
    pub current_month: bool,
    pub today: bool,
}

/// 6×7 month grid starting on Monday (or Sunday when `sunday_first`), with spill-over days.
pub fn month_grid(year: i32, month: u32, today: Option<(i32, u32, u32)>, sunday_first: bool) -> Vec<Cell> {
    let first = weekday_of(year, month, 1);
    let lead = if sunday_first { (first + 1) % 7 } else { first };
    let (py, pm) = if month == 1 { (year - 1, 12) } else { (year, month - 1) };
    let prev_days = days_in_month(py, pm);
    let mut v = Vec::with_capacity(42);
    for i in 0..lead {
        v.push(Cell { day: prev_days - lead + 1 + i, current_month: false, today: false });
    }
    for d in 1..=days_in_month(year, month) {
        v.push(Cell { day: d, current_month: true, today: today == Some((year, month, d)) });
    }
    let mut d = 1;
    while v.len() < 42 {
        v.push(Cell { day: d, current_month: false, today: false });
        d += 1;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime {
        DateTime { year: y, month: m, day: d, weekday: weekday_of(y, m, d), hour: h, minute: mi, second: 5 }
    }

    #[test]
    fn weekdays() {
        assert_eq!(weekday_of(2026, 12, 7), 0, "7 Dec 2026 is a Monday");
        assert_eq!(weekday_of(2000, 1, 1), 5, "1 Jan 2000 was a Saturday");
        assert_eq!(weekday_of(2024, 2, 29), 3);
    }

    #[test]
    fn localized_strings() {
        let t = dt(2026, 12, 7, 4, 20);
        assert_eq!(short_date(&t, "ru"), "пн, 7 дек");
        assert_eq!(short_date(&t, "uk"), "пн, 7 гру");
        assert_eq!(short_date(&t, "en"), "Mon, Dec 7");
        assert_eq!(long_date(&t, "ru"), "понедельник, 7 декабря");
        assert_eq!(long_date(&t, "uk"), "понеділок, 7 грудня");
        assert_eq!(long_date(&t, "en"), "Monday, December 7");
        assert_eq!(time_text(&t, true, false), "04:20");
        assert_eq!(time_text(&t, false, false), "4:20 AM");
        assert_eq!(time_text(&dt(2026, 1, 1, 0, 5), false, true), "12:05:05 AM");
        assert_eq!(month_title(2026, 12, "ru"), "Декабрь 2026");
        assert_eq!(weekday_headers("ru")[0], "Пн");
        assert_eq!(weekday_headers("en")[0], "Sun");
    }

    #[test]
    fn cldr_languages() {
        let t = dt(2026, 12, 8, 14, 5);
        assert_eq!(long_date(&t, "de"), "Dienstag, 8. Dezember");
        assert_eq!(short_date(&t, "ja"), "12月8日(火)");
        assert_eq!(month_title(2026, 3, "fr"), "mars 2026");
        assert_eq!(weekday_headers("de")[0], "Mo.");
        assert!(sunday_first("ja") && !sunday_first("de"));
        assert_eq!(month_names("pl")[0], "styczeń");
    }

    #[test]
    fn grid() {
        let g = month_grid(2026, 12, Some((2026, 12, 7)), false);
        assert_eq!(g.len(), 42);
        assert_eq!(g[0], Cell { day: 30, current_month: false, today: false }, "Dec 2026 starts on Tuesday");
        assert_eq!(g[1].day, 1);
        assert!(g[7].today && g[7].day == 7);
        let s = month_grid(2026, 12, None, true);
        assert_eq!(s[2].day, 1, "Sunday-first: Sun, Mon, then Tue 1");
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2100, 2), 28);
    }

    #[test]
    fn parts_of_day() {
        assert_eq!(part_of_day(3), 0);
        assert_eq!(part_of_day(9), 1);
        assert_eq!(part_of_day(15), 2);
        assert_eq!(part_of_day(22), 3);
    }
}
