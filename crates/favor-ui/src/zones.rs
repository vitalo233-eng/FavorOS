//! Every time zone of the world for the installer and Settings: city and country in English,
//! Russian and Ukrainian (Unicode CLDR, see tools/timezones.py), sorted by UTC offset, with
//! search across all languages, zone ids and offsets ("+3", "utc+05:30").

const DATA: &str = include_str!("../data/timezones.tsv");

#[derive(Debug, Clone, PartialEq)]
pub struct Zone {
    pub id: &'static str,
    pub offset_min: i32,
    pub en: &'static str,
    pub ru: &'static str,
    pub uk: &'static str,
    /// Main city of the zone (degrees, north / east positive).
    pub lat: f64,
    pub lon: f64,
}

pub fn all() -> Vec<Zone> {
    DATA.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&'static str> = l.split('\t').collect();
            Some(Zone {
                id: f.first()?,
                offset_min: f.get(1)?.parse().ok()?,
                en: f.get(2)?,
                ru: f.get(3)?,
                uk: f.get(4)?,
                lat: f.get(5).and_then(|v| v.parse().ok()).unwrap_or(0.0),
                lon: f.get(6).and_then(|v| v.parse().ok()).unwrap_or(0.0),
            })
        })
        .collect()
}

/// "+02:00", "-03:30", "±00:00".
pub fn offset_text(min: i32) -> String {
    if min == 0 {
        return "±00:00".into();
    }
    let sign = if min < 0 { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", min.abs() / 60, min.abs() % 60)
}

impl Zone {
    pub fn name(&self, lang: &str) -> &'static str {
        match lang {
            "ru" => self.ru,
            "uk" => self.uk,
            "en" => self.en,
            _ => favor_config::i18n::cldr_of(lang, &format!("@zone.{}", self.id)).unwrap_or(self.en),
        }
    }

    /// "(UTC+02:00) Киев, Украина" — the way people know time zones from Windows.
    pub fn label(&self, lang: &str) -> String {
        if self.id == "UTC" {
            return self.name(lang).to_string();
        }
        format!("(UTC{}) {}", offset_text(self.offset_min), self.name(lang))
    }

    fn haystack(&self, lang: &str) -> String {
        let h = self.offset_min / 60;
        let local = if matches!(lang, "ru" | "uk" | "en") { "" } else { self.name(lang) };
        format!(
            "{} {} {} {} {} utc{} {}{} gmt{}",
            self.id,
            self.en,
            self.ru,
            self.uk,
            local,
            offset_text(self.offset_min),
            if self.offset_min < 0 { "-" } else { "+" },
            h.abs(),
            offset_text(self.offset_min)
        )
        .to_lowercase()
        .replace('_', " ")
    }
}

/// Old zone names still found in configs → current ones.
pub fn canonical(id: &str) -> &str {
    match id {
        "Europe/Kiev" => "Europe/Kyiv",
        "Asia/Calcutta" => "Asia/Kolkata",
        "Asia/Saigon" => "Asia/Ho_Chi_Minh",
        "Asia/Katmandu" => "Asia/Kathmandu",
        "America/Buenos_Aires" => "America/Argentina/Buenos_Aires",
        "Etc/UTC" | "Etc/GMT" | "GMT" | "Zulu" => "UTC",
        "US/Eastern" => "America/New_York",
        "US/Pacific" => "America/Los_Angeles",
        "W-SU" => "Europe/Moscow",
        o => o,
    }
}

/// Index of a zone id in `zones` (legacy names understood).
pub fn index_of(zones: &[Zone], id: &str) -> Option<usize> {
    let id = canonical(id);
    zones.iter().position(|z| z.id == id)
}

/// Coordinates of the main city of a zone (legacy names understood).
pub fn coords(id: &str) -> Option<(f64, f64)> {
    let id = canonical(id);
    DATA.lines().find_map(|l| {
        let f: Vec<&str> = l.split('\t').collect();
        (f.first() == Some(&id)).then(|| Some((f.get(5)?.parse().ok()?, f.get(6)?.parse().ok()?)))?
    })
}

/// Indices of zones whose names (any language), id or offset contain every word of `query`.
pub fn filter(zones: &[Zone], query: &str) -> Vec<usize> {
    filter_in(zones, query, "en")
}

/// `filter`, also matching names in `lang`.
pub fn filter_in(zones: &[Zone], query: &str, lang: &str) -> Vec<usize> {
    let words: Vec<String> = query.to_lowercase().split_whitespace().map(String::from).collect();
    zones
        .iter()
        .enumerate()
        .filter(|(_, z)| {
            let h = z.haystack(lang);
            words.iter().all(|w| h.contains(w.as_str()))
        })
        .map(|(i, _)| i)
        .collect()
}

/// State behind a `SearchComboRow` of zones: the list in the UI language and what the search
/// currently shows.
pub struct Picker {
    zones: Vec<Zone>,
    lang: std::cell::RefCell<String>,
    shown: std::cell::RefCell<Vec<usize>>,
}

impl Picker {
    pub fn new(lang: &str) -> std::rc::Rc<Self> {
        let zones = all();
        let shown = (0..zones.len()).collect();
        std::rc::Rc::new(Self { zones, lang: std::cell::RefCell::new(lang.into()), shown: std::cell::RefCell::new(shown) })
    }

    pub fn set_lang(&self, lang: &str) {
        *self.lang.borrow_mut() = lang.into();
    }

    /// Items matching `query`, labelled in the current language.
    pub fn query(&self, query: &str) -> slint::ModelRc<slint::SharedString> {
        let lang = self.lang.borrow();
        let idx = filter_in(&self.zones, query, &lang);
        let v: Vec<slint::SharedString> = idx.iter().map(|i| self.zones[*i].label(&lang).into()).collect();
        *self.shown.borrow_mut() = idx;
        slint::ModelRc::new(slint::VecModel::from(v))
    }

    /// The zone behind row `row` of the last query.
    pub fn picked(&self, row: i32) -> Option<Zone> {
        let i = *self.shown.borrow().get(usize::try_from(row).ok()?)?;
        self.zones.get(i).cloned()
    }

    /// Label of a zone id (legacy names understood); the raw id when unknown.
    pub fn label_of(&self, id: &str) -> String {
        match index_of(&self.zones, id) {
            Some(i) => self.zones[i].label(&self.lang.borrow()),
            None => id.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_world_sorted_and_searchable() {
        let z = all();
        assert!(z.len() > 300, "{}", z.len());
        assert!(z.windows(2).all(|w| w[0].offset_min <= w[1].offset_min));
        let kyiv = &z[index_of(&z, "Europe/Kiev").unwrap()];
        assert_eq!(kyiv.label("ru"), "(UTC+02:00) Киев, Украина");
        assert_eq!(kyiv.label("uk"), "(UTC+02:00) Київ, Україна");
        // Any language, partial words, offsets.
        for q in ["киев", "київ", "kyiv", "Украина", "utc+02"] {
            assert!(filter(&z, q).iter().any(|i| z[*i].id == "Europe/Kyiv"), "{q}");
        }
        assert!(filter(&z, "нью йорк").iter().any(|i| z[*i].id == "America/New_York"));
        assert!(filter(&z, "+05:30").iter().any(|i| z[*i].id == "Asia/Kolkata"));
        assert_eq!(filter(&z, "").len(), z.len());
        assert_eq!(z[index_of(&z, "UTC").unwrap()].label("ru"), "Всемирное координированное время (UTC)");
        assert_eq!(coords("Europe/Kiev"), Some((50.4333, 30.5167)));
        assert_eq!(kyiv.label("de"), "(UTC+02:00) Kiew, Ukraine");
        assert!(filter_in(&z, "kiew", "de").iter().any(|i| z[*i].id == "Europe/Kyiv"));
        let p = Picker::new("uk");
        let _ = p.query("варшав");
        assert_eq!(p.picked(0).unwrap().id, "Europe/Warsaw");
        assert!(p.picked(5).is_none());
        assert_eq!(p.label_of("Europe/Kiev"), "(UTC+02:00) Київ, Україна");
    }
}
