//! Countries in every language of the interface (Unicode CLDR, see tools/countries.py).

const DATA: &str = include_str!("../data/countries.tsv");

fn column(lang: &str) -> usize {
    let head = DATA.lines().next().unwrap_or_default();
    let at = |l: &str| head.split('\t').skip(1).position(|c| c == l);
    1 + at(lang).or_else(|| at("en")).unwrap_or(0)
}

/// `("UA", "Україна")` of all countries, by name.
pub fn all(lang: &str) -> Vec<(&'static str, &'static str)> {
    let col = column(lang);
    let mut v: Vec<_> = DATA
        .lines()
        .skip(1)
        .filter_map(|l| Some((l.split('\t').next()?, l.split('\t').nth(col)?)))
        .collect();
    v.sort_by_cached_key(|(_, n)| n.to_lowercase());
    v
}

/// Name of a country by its two letters; the letters when unknown.
pub fn name(code: &str, lang: &str) -> String {
    let col = column(lang);
    DATA.lines()
        .skip(1)
        .find(|l| l.split('\t').next() == Some(code))
        .and_then(|l| l.split('\t').nth(col))
        .unwrap_or(code)
        .to_string()
}

/// Countries whose name (in `lang` or English) or letters contain `query`.
pub fn find(query: &str, lang: &str) -> Vec<(&'static str, &'static str)> {
    let q = query.trim().to_lowercase();
    all(lang)
        .into_iter()
        .filter(|(c, n)| {
            q.is_empty() || c.to_lowercase() == q || n.to_lowercase().contains(&q) || name(c, "en").to_lowercase().contains(&q)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_names_every_country() {
        for l in crate::languages() {
            let v = all(l.code);
            assert!(v.len() > 240, "{}: {}", l.code, v.len());
            assert!(v.iter().all(|(c, n)| c.len() == 2 && !n.is_empty()), "{}", l.code);
        }
        assert_eq!(name("UA", "uk"), "Україна");
        assert_eq!(name("UA", "no such language"), "Ukraine");
        assert_eq!(name("??", "en"), "??");
        assert!(find("ukr", "ru").iter().any(|(c, _)| *c == "UA"));
        assert!(find("украин", "ru").iter().any(|(c, _)| *c == "UA"));
    }
}
