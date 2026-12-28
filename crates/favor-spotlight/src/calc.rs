//! Calculator of the quick bar: arithmetic, percents, functions, units and number systems.
//! A decimal comma is read as well as a point, and the answer uses the sign the person used.

use favor_config::tr;

/// Deepest nesting of brackets and signs; more is not a calculation a person types.
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub value: String,
    /// What was counted, for the second line.
    pub note: String,
}

/// The answer, when `query` is a calculation. Plain numbers and words are not.
pub fn evaluate(query: &str) -> Option<Answer> {
    let q = query.trim();
    if q.is_empty() || q.len() > 400 || looks_like_date(q) {
        return None;
    }
    if let Some(a) = number_system(q) {
        return Some(a);
    }
    if !q.chars().any(|c| c.is_ascii_digit()) && !q.contains("pi") {
        return None;
    }
    let english = favor_config::i18n::lang() == "en";
    let (text, comma) = normalise(q, english)?;
    if let Some(v) = convert(&text) {
        return Some(Answer { value: with_comma(v, comma), note: q.to_string() });
    }
    let toks = tokenize(&text)?;
    let counted = toks.iter().any(|t| !matches!(t, Tok::Num(_) | Tok::LParen | Tok::RParen));
    if !counted {
        return None;
    }
    let mut p = Parser { toks: &toks, pos: 0, depth: 0 };
    let v = p.expr()?.value;
    if p.pos != toks.len() || !v.is_finite() {
        return None;
    }
    Some(Answer { value: with_comma(format_number(v), comma), note: format!("{q} =") })
}

fn with_comma(s: String, comma: bool) -> String {
    if comma { s.replacen('.', ",", 1) } else { s }
}

/// `2026-12-23` or `044-555-12-12` is a date or a phone number, not a subtraction.
fn looks_like_date(q: &str) -> bool {
    q.chars().all(|c| c.is_ascii_digit() || c == '-') && q.matches('-').count() >= 2
}

/// Decimal commas and typographic signs become plain ones. The flag tells that a comma was used.
fn normalise(q: &str, english: bool) -> Option<(String, bool)> {
    let chars: Vec<char> = q.chars().collect();
    let digit = |i: usize| chars.get(i).is_some_and(char::is_ascii_digit);
    let mut out = String::with_capacity(q.len());
    let mut comma = false;
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '×' | '·' | '⋅' => out.push('*'),
            '÷' | '∶' => out.push('/'),
            '−' | '–' => out.push('-'),
            '\u{a0}' | '\u{202f}' => out.push(' '),
            ',' => {
                if i == 0 || !digit(i - 1) || !digit(i + 1) {
                    return None;
                }
                // 1,250,000 or (in English) 1,250: thousands. Elsewhere a decimal comma.
                let run = chars[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
                let after = chars.get(i + 1 + run).copied();
                let before: String = chars[..i].iter().rev().take_while(|c| c.is_ascii_digit() || **c == ',').collect();
                let thousands = run == 3 && (english || after == Some(',') || after == Some('.') || before.contains(','));
                if !thousands {
                    comma = true;
                    out.push('.');
                }
            }
            c => out.push(c),
        }
    }
    Some((out, comma))
}

/// Twelve significant digits hide the noise of binary fractions (0.1 + 0.2).
fn format_number(v: f64) -> String {
    let r: f64 = format!("{v:.11e}").parse().unwrap_or(v);
    if r == 0.0 {
        return "0".into();
    }
    if v.fract() == 0.0 && v.abs() < 9e15 {
        return format!("{v}");
    }
    if r.abs() >= 1e15 || r.abs() < 1e-9 { format!("{r:e}") } else { format!("{r}") }
}

fn number_system(q: &str) -> Option<Answer> {
    let low = q.to_lowercase();
    let named = |n: u128| tr!("16-ричное 0x{}, двоичное 0b{}", "Hexadecimal 0x{}, binary 0b{}", "Шістнадцяткове 0x{}, двійкове 0b{}", format!("{n:X}"), format!("{n:b}"));
    for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if let Some(d) = low.strip_prefix(prefix) {
            let n = u128::from_str_radix(d.trim(), radix).ok()?;
            return Some(Answer { value: n.to_string(), note: named(n) });
        }
    }
    for link in [" to ", " in ", " в ", " у "] {
        let Some((n, to)) = low.rsplit_once(link) else { continue };
        let Ok(n) = n.trim().parse::<u128>() else { continue };
        let value = match to.trim() {
            "hex" => format!("0x{n:X}"),
            "bin" => format!("0b{n:b}"),
            "oct" => format!("0o{n:o}"),
            _ => continue,
        };
        return Some(Answer { value, note: q.to_string() });
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dim {
    Length,
    Mass,
    Data,
    Speed,
    Volume,
    Time,
}

/// Units: kind, size in the base unit, how the answer is written, names a person types.
const UNITS: &[(Dim, f64, &str, &[&str])] = &[
    (Dim::Length, 0.001, "mm", &["mm", "мм"]),
    (Dim::Length, 0.01, "cm", &["cm", "см"]),
    (Dim::Length, 1.0, "m", &["m", "м", "meters", "метров", "метрів"]),
    (Dim::Length, 1000.0, "km", &["km", "км"]),
    (Dim::Length, 0.0254, "in", &["in", "inch", "inches", "\"", "дюйм", "дюйма", "дюймов", "дюймы", "дюймах", "дюймів"]),
    (Dim::Length, 0.3048, "ft", &["ft", "foot", "feet", "фут", "фута", "футов", "футы", "футах", "футів"]),
    (Dim::Length, 0.9144, "yd", &["yd", "yard", "yards", "ярд", "ярдов", "ярды", "ярдів"]),
    (Dim::Length, 1609.344, "mi", &["mi", "mile", "miles", "миля", "мили", "миль", "милях", "милі"]),
    (Dim::Mass, 0.001, "g", &["g", "г", "gram", "grams"]),
    (Dim::Mass, 1.0, "kg", &["kg", "кг"]),
    (Dim::Mass, 1000.0, "t", &["t", "т"]),
    (Dim::Mass, 0.453_592_37, "lb", &["lb", "lbs", "pound", "pounds", "фунт", "фунта", "фунтов", "фунты", "фунтах", "фунтів"]),
    (Dim::Mass, 0.028_349_523_125, "oz", &["oz", "ounce", "ounces", "унция", "унции", "унций", "унцій"]),
    (Dim::Data, 1.0, "B", &["b", "byte", "bytes", "байт"]),
    (Dim::Data, 1e3, "kB", &["kb", "кб"]),
    (Dim::Data, 1e6, "MB", &["mb", "мб"]),
    (Dim::Data, 1e9, "GB", &["gb", "гб"]),
    (Dim::Data, 1e12, "TB", &["tb", "тб"]),
    (Dim::Data, 1024.0, "KiB", &["kib", "киб", "кіб"]),
    (Dim::Data, 1_048_576.0, "MiB", &["mib", "миб", "міб"]),
    (Dim::Data, 1_073_741_824.0, "GiB", &["gib", "гиб", "гіб"]),
    (Dim::Data, 1_099_511_627_776.0, "TiB", &["tib", "тиб", "тіб"]),
    (Dim::Speed, 1.0, "m/s", &["m/s", "м/с"]),
    (Dim::Speed, 1.0 / 3.6, "km/h", &["km/h", "kmh", "км/ч", "км/год"]),
    (Dim::Speed, 0.44704, "mph", &["mph"]),
    (Dim::Volume, 1.0, "l", &["l", "л", "liters", "литров", "літрів"]),
    (Dim::Volume, 0.001, "ml", &["ml", "мл"]),
    (Dim::Volume, 3.785_411_784, "gal", &["gal", "gallon", "gallons", "галлон", "галлонов", "галонів"]),
    (Dim::Time, 1.0, "s", &["s", "sec", "seconds", "с", "сек", "секунд"]),
    (Dim::Time, 60.0, "min", &["min", "minutes", "мин", "минут", "минуты", "хв", "хвилин"]),
    (Dim::Time, 3600.0, "h", &["h", "hours", "ч", "часов", "часы", "год", "годин"]),
    (Dim::Time, 86400.0, "d", &["d", "days", "дней", "дни", "днів"]),
];

fn temperature(name: &str) -> Option<char> {
    Some(match name.trim_start_matches('°') {
        "c" | "celsius" | "с" | "цельсия" | "цельсий" => 'C',
        "f" | "fahrenheit" | "ф" | "фаренгейта" | "фаренгейт" => 'F',
        "k" | "kelvin" | "к" | "кельвина" => 'K',
        _ => return None,
    })
}

/// `100 km to mi`, `20 °C in F`, `5 дюймов в см`.
fn convert(q: &str) -> Option<String> {
    let low = q.to_lowercase();
    for link in [" to ", " in ", " в ", " у "] {
        // Overlapping matches too: the first "in" of "10 in in cm" is a unit.
        for at in (0..low.len()).filter(|i| low.is_char_boundary(*i) && low[*i..].starts_with(link)) {
            if let Some(v) = convert_parts(low[..at].trim(), low[at + link.len()..].trim()) {
                return Some(v);
            }
        }
    }
    None
}

fn convert_parts(from: &str, to: &str) -> Option<String> {
    let cut = from.char_indices().find(|(i, c)| !(c.is_ascii_digit() || *c == '.' || (*i == 0 && matches!(c, '-' | '+')))).map(|(i, _)| i)?;
    let n: f64 = from[..cut].parse().ok()?;
    let unit = from[cut..].trim();
    if let (Some(a), Some(b)) = (temperature(unit), temperature(to)) {
        let c = match a {
            'F' => (n - 32.0) / 1.8,
            'K' => n - 273.15,
            _ => n,
        };
        let v = match b {
            'F' => c * 1.8 + 32.0,
            'K' => c + 273.15,
            _ => c,
        };
        return Some(format!("{} {}", format_number(v), if b == 'K' { "K".into() } else { format!("°{b}") }));
    }
    let find = |name: &str| UNITS.iter().find(|u| u.3.contains(&name));
    let (a, b) = (find(unit)?, find(to)?);
    (a.0 == b.0).then(|| format!("{} {}", format_number(n * a.1 / b.1), b.2))
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
}

fn tokenize(s: &str) -> Option<Vec<Tok>> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let run = |ok: fn(char) -> bool| chars[i..].iter().take_while(|c| ok(**c)).collect::<String>();
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() || c == '.' {
            let n = run(|c| c.is_ascii_digit() || c == '.');
            i += n.chars().count();
            out.push(Tok::Num(n.parse().ok()?));
        } else if c.is_ascii_alphabetic() {
            let n = run(|c| c.is_ascii_alphanumeric());
            i += n.chars().count();
            out.push(Tok::Ident(n.to_ascii_lowercase()));
        } else {
            out.push(match c {
                '+' => Tok::Plus,
                '-' => Tok::Minus,
                '*' => Tok::Star,
                '/' => Tok::Slash,
                '%' => Tok::Percent,
                '^' => Tok::Caret,
                '√' => Tok::Ident("sqrt".into()),
                'π' => Tok::Ident("pi".into()),
                '(' => Tok::LParen,
                ')' => Tok::RParen,
                _ => return None,
            });
            i += 1;
        }
    }
    Some(out)
}

/// A value, and whether it was written as a percentage (`200 + 10%` adds a tenth of 200).
#[derive(Clone, Copy)]
struct Val {
    value: f64,
    percent: bool,
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn eat(&mut self, t: &Tok) -> bool {
        let yes = self.peek() == Some(t);
        self.pos += usize::from(yes);
        yes
    }

    fn expr(&mut self) -> Option<Val> {
        let mut l = self.term()?;
        loop {
            let sign = if self.eat(&Tok::Plus) {
                1.0
            } else if self.eat(&Tok::Minus) {
                -1.0
            } else {
                return Some(l);
            };
            let r = self.term()?;
            let part = if r.percent { l.value * r.value } else { r.value };
            l = Val { value: l.value + sign * part, percent: false };
        }
    }

    fn term(&mut self) -> Option<Val> {
        let mut l = self.unary()?;
        loop {
            if self.eat(&Tok::Star) {
                l = Val { value: l.value * self.unary()?.value, percent: false };
            } else if self.eat(&Tok::Slash) {
                l = Val { value: l.value / self.unary()?.value, percent: false };
            } else if self.eat(&Tok::Percent) {
                // Followed by a value it is the remainder, otherwise a percentage.
                l = if matches!(self.peek(), Some(Tok::Num(_) | Tok::Ident(_) | Tok::LParen)) {
                    Val { value: l.value % self.unary()?.value, percent: false }
                } else {
                    Val { value: l.value / 100.0, percent: true }
                };
            } else {
                return Some(l);
            }
        }
    }

    /// A minus binds weaker than a power: -2^2 is -4.
    fn unary(&mut self) -> Option<Val> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let v = if self.eat(&Tok::Minus) {
            self.unary().map(|v| Val { value: -v.value, ..v })
        } else if self.eat(&Tok::Plus) {
            self.unary()
        } else {
            self.power()
        };
        self.depth -= 1;
        v
    }

    fn power(&mut self) -> Option<Val> {
        let base = self.primary()?;
        if self.eat(&Tok::Caret) {
            return Some(Val { value: base.value.powf(self.unary()?.value), percent: false });
        }
        Some(base)
    }

    fn primary(&mut self) -> Option<Val> {
        let plain = |value| Some(Val { value, percent: false });
        let tok = self.peek()?.clone();
        self.pos += 1;
        match tok {
            Tok::Num(n) => plain(n),
            Tok::LParen => {
                let v = self.expr()?;
                self.eat(&Tok::RParen).then_some(Val { percent: false, ..v })
            }
            Tok::Ident(name) => {
                match name.as_str() {
                    "pi" => return plain(std::f64::consts::PI),
                    "e" => return plain(std::f64::consts::E),
                    _ => {}
                }
                let f: fn(f64) -> f64 = match name.as_str() {
                    "sqrt" => f64::sqrt,
                    "abs" => f64::abs,
                    "sin" => f64::sin,
                    "cos" => f64::cos,
                    "tan" => f64::tan,
                    "ln" => f64::ln,
                    "log" | "log10" | "lg" => f64::log10,
                    "log2" => f64::log2,
                    "round" => f64::round,
                    "floor" => f64::floor,
                    "ceil" => f64::ceil,
                    _ => return None,
                };
                let arg = if self.peek() == Some(&Tok::LParen) { self.primary()? } else if matches!(self.peek(), Some(Tok::Num(_))) { self.primary()? } else { return None };
                plain(f(arg.value))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(q: &str) -> String {
        evaluate(q).map(|a| a.value).unwrap_or_else(|| "-".into())
    }

    #[test]
    fn arithmetic() {
        assert_eq!(v("(2 + 3) * 4^2"), "80");
        assert_eq!(v("-2^2"), "-4");
        assert_eq!(v("2^-1"), "0.5");
        assert_eq!(v("2^3^2"), "512");
        assert_eq!(v("0.1+0.2"), "0.3");
        assert_eq!(v("sqrt(144) + 8"), "20");
        assert_eq!(v("√16"), "4");
        assert_eq!(v("6×7−2"), "40");
        assert_eq!(v("84÷2"), "42");
        assert_eq!(v("10 % 3"), "1");
        assert_eq!(v("1/1000000000000"), "1e-12");
    }

    #[test]
    fn percents_are_of_the_left_side() {
        assert_eq!(v("200 + 10%"), "220");
        assert_eq!(v("200 - 10%"), "180");
        assert_eq!(v("200 * 10%"), "20");
        assert_eq!(v("15%"), "0.15");
    }

    #[test]
    fn decimal_comma_and_thousands() {
        assert_eq!(v("1,5 + 1,5"), "3");
        assert_eq!(v("1,5 * 1,5"), "2,25");
        assert_eq!(v("1,250,000 + 1"), "1250001");
        assert_eq!(v("1,250.5 + 1"), "1251.5");
        assert_eq!(normalise("1,250", true), Some(("1250".into(), false)));
        assert_eq!(normalise("1,250", false), Some(("1.250".into(), true)));
    }

    #[test]
    fn what_is_not_a_calculation() {
        for q in ["42", "firefox", "c-d", "1 / 0", "2026-12-23", "044-555-12-12", "(", "2 +", "отчёт 2+2", "", "(5)"] {
            assert_eq!(v(q), "-", "{q}");
        }
        // Endless brackets are refused, not a stack overflow.
        assert_eq!(v(&"(".repeat(399)), "-");
        assert_eq!(v(&format!("{}1", "-".repeat(390))), "-");
    }

    #[test]
    fn units() {
        assert_eq!(v("100 c to f"), "212 °F");
        assert_eq!(v("-40 °F in C"), "-40 °C");
        assert_eq!(v("16 gb to mb"), "16000 MB");
        assert_eq!(v("10 in in cm"), "25.4 cm");
        assert_eq!(v("10 дюймов в см"), "25.4 cm");
        assert_eq!(v("2,5 км в м"), "2500 m");
        assert_eq!(v("90 km/h to m/s"), "25 m/s");
        assert_eq!(v("5 kg to km"), "-");
    }

    #[test]
    fn number_systems() {
        assert_eq!(v("0xff"), "255");
        assert_eq!(v("255 to hex"), "0xFF");
        assert_eq!(v("5 в bin"), "0b101");
        assert_eq!(v("0xzz"), "-");
    }
}
