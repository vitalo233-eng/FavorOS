//! New passwords, and how good one is.

use crate::store::random;
use crate::VaultError;
use zeroize::Zeroize;

const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const DIGITS: &[u8] = b"23456789";
const SYMBOLS: &[u8] = b"!@#$%^&*-_=+?.:";

pub const LENGTHS: std::ops::RangeInclusive<usize> = 8..=64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kinds {
    pub upper: bool,
    pub digits: bool,
    pub symbols: bool,
}

impl Kinds {
    pub const ALL: Kinds = Kinds { upper: true, digits: true, symbols: true };
}

/// A number below `n`, each as likely as the others: a plain remainder favours the small ones.
fn below(n: usize) -> Result<usize, VaultError> {
    debug_assert!((1..=256).contains(&n));
    let limit = 256 - 256 % n;
    loop {
        let b = random::<1>()?[0] as usize;
        if b < limit {
            return Ok(b % n);
        }
    }
}

/// Letters that look alike (l I 1, O 0) are left out. Every chosen kind occurs at least once:
/// sites ask for that.
pub fn password(length: usize, kinds: Kinds) -> Result<String, VaultError> {
    let length = length.clamp(*LENGTHS.start(), *LENGTHS.end());
    let mut sets = vec![LOWER];
    sets.extend(kinds.upper.then_some(UPPER));
    sets.extend(kinds.digits.then_some(DIGITS));
    sets.extend(kinds.symbols.then_some(SYMBOLS));
    let all = sets.concat();
    loop {
        let mut p = String::with_capacity(length);
        for _ in 0..length {
            p.push(all[below(all.len())?] as char);
        }
        // Thrown away whole and made again: putting a digit somewhere would make a pattern.
        if sets.iter().all(|s| p.bytes().any(|b| s.contains(&b))) {
            return Ok(p);
        }
        p.zeroize();
    }
}

pub fn new_id() -> String {
    hex::encode(random::<12>().unwrap_or_default())
}

/// What people type most, and what a guessing program tries first.
const COMMON: &[&str] = &[
    "password", "passwort", "qwerty", "azerty", "йцукен", "пароль", "admin", "welcome", "letmein", "iloveyou", "monkey", "dragon",
    "master", "login", "user", "root", "favor", "favoros", "football", "princess", "sunshine", "shadow", "superman", "batman",
    "love", "test", "guest", "hello", "secret", "google", "apple", "samsung", "привет", "любовь", "наташа", "саша", "андрей",
    "ukraine", "украина", "україна", "asdfgh", "zxcvbn", "qazwsx", "1q2w3e", "abc", "home", "family", "money",
];

/// Rows of the keyboard: neighbours are one choice, not many.
const ROWS: &[&str] = &["qwertyuiop", "asdfghjkl", "zxcvbnm", "йцукенгшщзхъ", "фывапролджэ", "ячсмитьбю", "1234567890"];

fn follows(a: char, b: char) -> bool {
    if a == b || a as i64 - b as i64 == 1 || b as i64 - a as i64 == 1 {
        return true;
    }
    ROWS.iter().any(|r| {
        let at = |c: char| r.chars().position(|x| x == c);
        matches!((at(a), at(b)), (Some(x), Some(y)) if x.abs_diff(y) == 1)
    })
}

/// Letters that look like a word: how many from the start of `s`, if they do.
fn word_like(s: &[char]) -> Option<usize> {
    let n = s.iter().take_while(|c| c.is_alphabetic()).count();
    let run = &s[..n];
    let vowel = |c: &char| "aeiouyаеёиоуыэюяіїє".contains(c.to_ascii_lowercase());
    let vowels = run.iter().filter(|c| vowel(c)).count();
    let shape = run.iter().skip(1).all(|c| c.is_lowercase()) && run.split(vowel).all(|cons| cons.len() < 4);
    (n >= 3 && shape && vowels * 6 >= n && vowels * 4 <= n * 3).then_some(n)
}

/// About how many bits a guessing program has to try.
pub fn bits(password: &str) -> f32 {
    let mut low: Vec<char> = password.to_lowercase().chars().collect();
    let plain: String = low
        .iter()
        .map(|c| match c {
            '0' => 'o',
            '1' | '!' => 'i',
            '3' => 'e',
            '4' | '@' => 'a',
            '5' | '$' => 's',
            '7' => 't',
            c => *c,
        })
        .collect();
    let has = |f: fn(char) -> bool| password.chars().any(f);
    let mut pool = 0.0f32;
    for (there, n) in [
        (has(|c| c.is_ascii_lowercase()), 26.0),
        (has(|c| c.is_ascii_uppercase()), 26.0),
        (has(|c| c.is_ascii_digit()), 10.0),
        (has(|c| c.is_ascii() && !c.is_ascii_alphanumeric()), 33.0),
        (has(|c| !c.is_ascii()), 40.0),
    ] {
        if there {
            pool += n;
        }
    }
    let each = pool.max(1.0).log2();
    let mut total = 0.0;
    let mut i = 0;
    let plain: Vec<char> = plain.chars().collect();
    let typed: Vec<char> = password.chars().collect();
    // Lower case can be longer than what was typed in a few alphabets; then no words are looked for.
    let same = typed.len() == low.len();
    while i < low.len() {
        let word = COMMON.iter().filter(|w| {
            let w: Vec<char> = w.chars().collect();
            low[i..].starts_with(&w) || plain[i..].starts_with(&w)
        });
        if let Some(n) = word.map(|w| w.chars().count()).max() {
            total += 9.0;
            i += n;
            continue;
        }
        // A year, or the end of a birthday.
        if i + 4 <= low.len() && low[i..i + 4].iter().all(char::is_ascii_digit) && matches!((low[i], low[i + 1]), ('1', '9') | ('2', '0')) {
            total += 7.0;
            i += 4;
            continue;
        }
        // A word is one try of a list of words, not of all letters.
        if same && (i == 0 || !low[i - 1].is_alphabetic()) {
            if let Some(n) = word_like(&typed[i..]) {
                total += (n as f32 * each).min(12.0 + 0.3 * n as f32);
                i += n;
                continue;
            }
        }
        if low[i] == ' ' {
            total += 1.0;
            i += 1;
            continue;
        }
        total += if i > 0 && follows(low[i - 1], low[i]) { 1.0 } else { each };
        i += 1;
    }
    low.zeroize();
    let mut typed = typed;
    typed.zeroize();
    total
}

/// 0 nothing typed, 1 weak, 2 fair, 3 good, 4 strong.
pub fn strength(password: &str) -> u8 {
    match bits(password) {
        b if b <= 0.0 => 0,
        b if b < 38.0 => 1,
        b if b < 54.0 => 2,
        b if b < 72.0 => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sign_is_as_likely() {
        // 63 signs of 256 values: a remainder would give the first four a fifth more.
        let n = LOWER.len() + UPPER.len() + DIGITS.len() + SYMBOLS.len();
        let mut seen = vec![0u32; n];
        let rounds = 2000 * n as u32;
        for _ in 0..rounds {
            seen[below(n).unwrap()] += 1;
        }
        let worst = seen.iter().map(|&s| (s as f32 / 2000.0 - 1.0).abs()).fold(0.0, f32::max);
        assert!(worst < 0.13, "{worst}");
    }

    #[test]
    fn length_and_kinds_are_kept() {
        for len in [8, 24, 64] {
            for _ in 0..50 {
                let p = password(len, Kinds::ALL).unwrap();
                assert_eq!(p.len(), len);
                for set in [LOWER, UPPER, DIGITS, SYMBOLS] {
                    assert!(p.bytes().any(|b| set.contains(&b)), "{len}");
                }
            }
        }
        let p = password(20, Kinds { upper: false, digits: true, symbols: false }).unwrap();
        assert!(p.bytes().all(|b| LOWER.contains(&b) || DIGITS.contains(&b)));
        assert_eq!(password(0, Kinds::ALL).unwrap().len(), 8);
        assert_eq!(password(usize::MAX, Kinds::ALL).unwrap().len(), 64);
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn weak_passwords_are_called_weak() {
        for weak in ["12345678", "password", "P@ssw0rd1", "qwertyuiop", "aaaaaaaaaaaaaa", "Пароль2024", "favoros1990", "abcdefghijkl", "Qwerty123!"] {
            assert_eq!(strength(weak), 1, "{weak} {}", bits(weak));
        }
        assert_eq!(strength(""), 0);
        assert!(strength("k7Rw2pTz") >= 2);
        assert!(strength("correct horse battery staple") >= 3);
        assert_eq!(strength(&password(20, Kinds::ALL).unwrap()), 4);
    }
}
