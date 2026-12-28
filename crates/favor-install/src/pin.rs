//! What the first setup takes as a PIN. The lock screen and Settings have the rest:
//! [`favor_bio::code`].

/// Longer ones are set in Settings.
pub const LENGTH: std::ops::RangeInclusive<usize> = 4..=8;

pub fn is_good(pin: &str) -> bool {
    LENGTH.contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

/// One digit all along, or digits in a row: what is tried first.
pub fn is_easy(pin: &str) -> bool {
    let steps: Vec<i16> = pin.as_bytes().windows(2).map(|w| i16::from(w[1]) - i16::from(w[0])).collect();
    !steps.is_empty() && (-1..=1).any(|s| steps.iter().all(|x| *x == s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easy_ones_are_told() {
        assert!(is_easy("1111") && is_easy("1234") && is_easy("87654321"));
        assert!(!is_easy("1357") && !is_easy("2580"));
        assert!(is_good("2580") && !is_good("258") && !is_good("25a0") && !is_good("123456789"));
    }
}
