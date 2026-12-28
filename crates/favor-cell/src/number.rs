//! Telephone numbers as people write them.

/// What a modem takes: digits, `+` at the front, `*` and `#`.
pub fn clean(typed: &str) -> Option<String> {
    let mut out = String::new();
    for c in typed.trim().chars() {
        match c {
            '0'..='9' | '*' | '#' => out.push(c),
            '+' if out.is_empty() => out.push(c),
            ' ' | '-' | '(' | ')' | '.' | '\u{a0}' | '\u{202f}' | '\u{2011}' => {}
            _ => return None,
        }
    }
    (out.chars().any(|c| c.is_ascii_digit()) && out.len() <= 40).then_some(out)
}

/// The same line, whether or not the code of the country is written.
pub fn same(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let digits = |s: &str| -> String { s.chars().filter(char::is_ascii_digit).collect() };
    // A name instead of a number, as shops and banks have: only as it is.
    if [a, b].iter().any(|s| s.chars().any(char::is_alphabetic)) {
        return false;
    }
    let (a, b) = (digits(a), digits(b));
    let n = a.len().min(b.len());
    n >= 9 && a[a.len() - 9..] == b[b.len() - 9..]
}

/// Codes for the operator and the device (`*100#`): not a call.
pub fn is_code(number: &str) -> bool {
    number.ends_with('#') && number.starts_with(['*', '#'])
}

/// Whether help comes when this is dialed. `of_card`: what the SIM card lists. The common ones of
/// the world are taken for such everywhere: a question too many does no harm.
pub fn is_emergency(number: &str, of_card: &[String]) -> bool {
    const COMMON: [&str; 21] =
        ["000", "08", "100", "101", "102", "103", "104", "108", "110", "111", "112", "113", "115", "117", "118", "119", "911", "990", "991", "995", "999"];
    COMMON.contains(&number) || of_card.iter().any(|n| n == number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_numbers_become_dialable() {
        assert_eq!(clean("+380 (44) 000-00-01").as_deref(), Some("+380440000001"));
        assert_eq!(clean("*100#").as_deref(), Some("*100#"));
        assert_eq!(clean("Bank"), None);
        assert_eq!(clean("+"), None);
        assert_eq!(clean("1+2"), None);
    }

    #[test]
    fn the_code_of_the_country_makes_no_other_line() {
        assert!(same("+380440000001", "0440000001"));
        assert!(!same("+380440000001", "+380440000002"));
        assert!(!same("Bank", "BANK 2"));
        assert!(!same("777", "1777"));
    }

    #[test]
    fn help_is_known_by_its_number() {
        assert!(is_emergency("112", &[]));
        assert!(is_emergency("1122", &["1122".into()]));
        assert!(!is_emergency("+380440000001", &[]));
        assert!(is_code("*100#") && !is_code("100"));
    }
}
