//! Parts of the area at the end of the dock (top bar off): which are shown and in what order.
//! `Settings.dock.parts` keeps names in order, a hidden one with a `-` before it.

/// Every part in the order of a new system, and whether it is shown there.
pub const ALL: [(&str, bool); 6] =
    [("player", true), ("tray", true), ("layout", true), ("indicators", true), ("clock", true), ("power", true)];

/// All parts in the saved order. One the saved list does not know (added by an update) stands
/// after the part it follows in [`ALL`].
pub fn parts(saved: &[String]) -> Vec<(&'static str, bool)> {
    let mut out: Vec<(&'static str, bool)> = Vec::with_capacity(ALL.len());
    for s in saved {
        let (name, shown) = s.strip_prefix('-').map_or((s.as_str(), true), |n| (n, false));
        if let Some((id, _)) = ALL.iter().find(|(id, _)| *id == name) {
            if !out.iter().any(|(o, _)| o == id) {
                out.push((id, shown));
            }
        }
    }
    for (i, part) in ALL.iter().enumerate() {
        if !out.iter().any(|(o, _)| *o == part.0) {
            let after = ALL[..i].iter().rev().find_map(|(p, _)| out.iter().position(|(o, _)| o == p));
            out.insert(after.map_or(0, |a| a + 1), *part);
        }
    }
    out
}

/// What to keep in the settings for `parts`; nothing for those of a new system.
pub fn saved(parts: &[(&'static str, bool)]) -> Vec<String> {
    if parts == ALL {
        return Vec::new();
    }
    parts.iter().map(|(id, shown)| if *shown { id.to_string() } else { format!("-{id}") }).collect()
}

/// The part at `from` is put at `to`.
pub fn moved(saved_parts: &[String], from: usize, to: usize) -> Vec<String> {
    let mut p = parts(saved_parts);
    if from < p.len() {
        let part = p.remove(from);
        p.insert(to.min(p.len()), part);
    }
    saved(&p)
}

/// The part at `index` is shown or hidden.
pub fn shown(saved_parts: &[String], index: usize, on: bool) -> Vec<String> {
    let mut p = parts(saved_parts);
    if let Some(part) = p.get_mut(index) {
        part.1 = on;
    }
    saved(&p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(p: &[(&'static str, bool)]) -> Vec<&'static str> {
        p.iter().map(|(n, _)| *n).collect()
    }

    #[test]
    fn order_and_switches_survive_saving() {
        assert_eq!(parts(&[]), ALL.to_vec());
        let clock_first = moved(&[], 4, 0);
        assert_eq!(names(&parts(&clock_first)), ["clock", "player", "tray", "layout", "indicators", "power"]);
        let no_power = shown(&clock_first, 5, false);
        assert_eq!(parts(&no_power)[5], ("power", false));
        assert_eq!(names(&parts(&no_power)), names(&parts(&clock_first)));
        // Back as in a new system: nothing is kept.
        assert!(moved(&shown(&no_power, 5, true), 0, 4).is_empty());
        assert_eq!(moved(&[], 99, 0), Vec::<String>::new());
    }

    #[test]
    fn unknown_doubled_and_missing_parts() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let p = parts(&s(&["power", "weather", "-tray", "tray", "clock"]));
        assert_eq!(p.len(), ALL.len());
        assert!(p.contains(&("tray", false)));
        assert_eq!(names(&p), ["player", "power", "tray", "layout", "indicators", "clock"]);
    }
}
