//! What a Wi-Fi card can do (`iw list`, `iw dev`) and how it becomes an access point: which
//! channel, beside the Wi-Fi network of this computer or instead of it. No lists of models.

use std::collections::BTreeMap;

use crate::{Band, Why};

pub const POINT: &str = "AP";
pub const GROUP_OWNER: &str = "P2P-GO";
const CLIENT: &str = "managed";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channel {
    pub freq: u32,
    /// An access point may start here: allowed in this country, no radar to listen for.
    pub free: bool,
    /// The widest channel the country allows around it, MHz.
    pub widest: u32,
}

/// One line of «valid interface combinations».
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Combination {
    pub limits: Vec<(Vec<String>, u32)>,
    pub total: u32,
    pub channels: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Card {
    pub phy: String,
    pub modes: Vec<String>,
    pub channels: Vec<Channel>,
    pub combinations: Vec<Combination>,
    /// More interfaces can be made on it.
    pub adds: bool,
    pub sae: bool,
    pub ht40: bool,
    pub vht: bool,
    /// Wi-Fi 6 as an access point.
    pub he: bool,
}

/// An interface of a card (`iw dev`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Iface {
    pub phy: String,
    pub name: String,
    pub kind: String,
    pub ssid: String,
    pub freq: u32,
}

impl Iface {
    pub fn joined(&self) -> bool {
        self.kind == CLIENT && !self.ssid.is_empty() && self.freq > 0
    }
}

pub fn band_of(freq: u32) -> Band {
    match freq {
        2400..=2500 => Band::Ghz2,
        4900..=5924 => Band::Ghz5,
        5925..=7200 => Band::Ghz6,
        _ => Band::Auto,
    }
}

pub fn channel_number(freq: u32) -> u32 {
    match freq {
        2484 => 14,
        2400..=2483 => (freq - 2407) / 5,
        4900..=5924 => (freq - 5000) / 5,
        5925..=7200 => (freq - 5950) / 5,
        _ => 0,
    }
}

/// `#{ managed } <= 1, #{ AP, P2P-GO } <= 1, total <= 3, #channels <= 1`
fn combination(text: &str) -> Combination {
    let mut c = Combination::default();
    let number = |s: &str| s.split("<=").nth(1).and_then(|n| n.trim().split([',', ' ']).next()?.parse().ok()).unwrap_or(0);
    let mut rest = text;
    while let Some(at) = rest.find("#{") {
        let Some(end) = rest[at..].find('}') else { break };
        let kinds = rest[at + 2..at + end].split(',').map(|k| k.trim().to_string()).collect();
        rest = &rest[at + end + 1..];
        c.limits.push((kinds, number(rest)));
    }
    for part in rest.split(", ") {
        if part.trim_start().starts_with("total") {
            c.total = number(part);
        } else if part.trim_start().starts_with("#channels") {
            c.channels = number(part);
        }
    }
    c
}

/// Reads `iw list`.
pub fn cards(text: &str) -> Vec<Card> {
    let mut out: Vec<Card> = Vec::new();
    let mut section = "";
    let mut combos: Vec<String> = Vec::new();
    let finish = |out: &mut Vec<Card>, combos: &mut Vec<String>| {
        if let Some(c) = out.last_mut() {
            c.combinations = combos.drain(..).map(|t| combination(&t)).collect();
        }
        combos.clear();
    };
    for line in text.lines() {
        if let Some(phy) = line.strip_prefix("Wiphy ") {
            finish(&mut out, &mut combos);
            out.push(Card { phy: phy.trim().into(), ..Card::default() });
            section = "";
            continue;
        }
        let Some(card) = out.last_mut() else { continue };
        let t = line.trim();
        let depth = line.len() - line.trim_start().len();
        if depth == 1 {
            section = t;
            card.sae |= t == "Device supports SAE with AUTHENTICATE command";
            continue;
        }
        if t.starts_with("* [ SAE_OFFLOAD_AP ]") {
            card.sae = true;
        }
        if section == "Supported interface modes:" {
            card.modes.extend(t.strip_prefix("* ").map(String::from));
        } else if section == "Supported commands:" {
            card.adds |= t == "* new_interface";
        } else if section == "valid interface combinations:" {
            match t.strip_prefix("* ") {
                Some(first) => combos.push(first.into()),
                None => {
                    if let Some(c) = combos.last_mut() {
                        c.push(' ');
                        c.push_str(t);
                    }
                }
            }
        } else if section.starts_with("Band ") {
            card.ht40 |= t == "HT20/HT40";
            card.vht |= t.starts_with("VHT Capabilities");
            card.he |= t.strip_prefix("HE Iftypes:").is_some_and(|k| k.split(',').any(|k| k.trim() == POINT));
            // «* 5180.0 MHz [36] (22.0 dBm) (no IR, radar detection)»
            if let Some((freq, rest)) = t.strip_prefix("* ").and_then(|t| t.split_once(" MHz [")) {
                if let Ok(f) = freq.parse::<f64>() {
                    let free = !["disabled", "no IR", "radar detection", "passive scan"].iter().any(|w| rest.contains(w));
                    card.channels.push(Channel { freq: f as u32, free, widest: 80 });
                }
            }
        }
    }
    finish(&mut out, &mut combos);
    out
}

/// Reads `iw dev`.
pub fn ifaces(text: &str) -> Vec<Iface> {
    let mut out: Vec<Iface> = Vec::new();
    let mut phy = String::new();
    // «Unnamed/non-netdev interface» has a type of its own that belongs to nobody here.
    let mut named = false;
    for line in text.lines() {
        let t = line.trim();
        if let Some(n) = line.strip_prefix("phy#") {
            phy = format!("phy{}", n.trim());
            named = false;
        } else if let Some(n) = t.strip_prefix("Interface ") {
            out.push(Iface { phy: phy.clone(), name: n.into(), ..Iface::default() });
            named = true;
        } else if t.starts_with("Unnamed") {
            named = false;
        } else if let Some(i) = out.last_mut().filter(|_| named) {
            if let Some(k) = t.strip_prefix("type ") {
                i.kind = k.into();
            } else if let Some(s) = line.trim_start().strip_prefix("ssid ") {
                i.ssid = unescaped(s);
            } else if let Some(c) = t.strip_prefix("channel ") {
                let freq = c.split('(').nth(1).and_then(|c| c.split(' ').next());
                i.freq = freq.and_then(|f| f.parse::<f64>().ok()).unwrap_or(0.0) as u32;
            }
        }
    }
    out
}

/// How many networks were heard on each channel (`iw dev … scan dump`: nothing is searched anew).
pub fn heard(scan: &str) -> BTreeMap<u32, u32> {
    let mut out = BTreeMap::new();
    for f in scan.lines().filter_map(|l| l.trim().strip_prefix("freq: ")).filter_map(|f| f.trim().parse::<f64>().ok()) {
        *out.entry(f as u32).or_default() += 1;
    }
    out
}

impl Card {
    /// Reads `iw phy … channels`: how wide a channel may be.
    pub fn limit(&mut self, text: &str) {
        let mut freq = 0;
        for t in text.lines().map(str::trim) {
            if let Some((f, _)) = t.strip_prefix("* ").and_then(|t| t.split_once(" MHz")) {
                freq = f.parse::<f64>().unwrap_or(0.0) as u32;
            } else if let Some(w) = t.strip_prefix("Channel widths:") {
                let widest = if w.contains("80") { 80 } else if w.contains("40") { 40 } else { 20 };
                self.channels.iter_mut().filter(|c| c.freq == freq).for_each(|c| c.widest = widest);
            }
        }
    }

    /// The card may have a client and `kind` at once, on this many channels.
    fn beside_client(&self, kind: &str) -> u32 {
        let fits = |c: &&Combination| {
            let has = |k: &str| c.limits.iter().position(|(kinds, n)| *n > 0 && kinds.iter().any(|x| x == k));
            match (has(CLIENT), has(kind)) {
                (Some(a), Some(b)) => c.total >= 2 && (a != b || c.limits[a].1 >= 2),
                _ => false,
            }
        };
        self.combinations.iter().filter(fits).map(|c| c.channels).max().unwrap_or(0)
    }

    pub fn is_point(&self) -> bool {
        self.adds && self.modes.iter().any(|m| m == POINT)
    }

    fn is_free(&self, freq: u32) -> bool {
        self.channels.iter().any(|c| c.freq == freq && c.free)
    }

    pub fn bands(&self) -> Vec<Band> {
        [Band::Ghz2, Band::Ghz5, Band::Ghz6]
            .into_iter()
            .filter(|b| self.channels.iter().any(|c| c.free && band_of(c.freq) == *b && (*b != Band::Ghz6 || (self.sae && self.he))))
            .collect()
    }

    /// The quietest channel of a band.
    fn quiet(&self, band: Band, heard: &BTreeMap<u32, u32>) -> Option<u32> {
        // On 2.4 GHz only these three do not disturb one another.
        let good = |f: u32| match band {
            Band::Ghz2 => [2412, 2437, 2462].contains(&f),
            // Primary channels where devices look for networks.
            Band::Ghz6 => channel_number(f) % 16 == 5,
            _ => true,
        };
        let near = |f: u32| {
            let reach = if band == Band::Ghz2 { 20 } else { 10 };
            heard.range(f - reach..=f + reach).map(|(_, n)| n).sum::<u32>()
        };
        let free = || self.channels.iter().filter(|c| c.free && band_of(c.freq) == band).map(|c| c.freq);
        // Wide channels first: 80 MHz, then 40 MHz.
        let best = |f: &u32| (std::cmp::Reverse(if band == Band::Ghz2 { 20 } else { self.width(*f).0 }), near(*f), *f);
        free().filter(|f| good(*f)).min_by_key(best).or_else(|| free().min_by_key(best))
    }

    fn any_quiet(&self, band: Band, heard: &BTreeMap<u32, u32>) -> Option<u32> {
        match band {
            // Every device has these two; 5 GHz is faster.
            Band::Auto => self.quiet(Band::Ghz5, heard).or_else(|| self.quiet(Band::Ghz2, heard)),
            // What another card had was chosen, or another country.
            b => self.quiet(b, heard).filter(|_| self.bands().contains(&b)).or_else(|| self.any_quiet(Band::Auto, heard)),
        }
    }

    /// Width in MHz and the middle of the channel around `freq`, as wide as the card and the
    /// country allow. On 2.4 GHz always 20: there is no room for more.
    pub fn width(&self, freq: u32) -> (u32, u32) {
        let first = match band_of(freq) {
            Band::Ghz5 if freq >= 5745 => 5745,
            Band::Ghz5 if freq >= 5500 => 5500,
            Band::Ghz5 => 5180,
            Band::Ghz6 => 5955,
            _ => return (20, freq),
        };
        let block = |n: u32| (freq >= first).then(|| first + (freq - first) / (20 * n) * 20 * n);
        let is_wide = |f: u32, w: u32| self.channels.iter().any(|c| c.freq == f && c.free && c.widest >= w);
        let whole = |start: u32, n: u32| (0..n).all(|i| is_wide(start + 20 * i, 20 * n));
        if let Some(s) = block(4).filter(|s| (self.vht || self.he) && whole(*s, 4)) {
            return (80, s + 30);
        }
        match block(2).filter(|s| self.ht40 && whole(*s, 2)) {
            Some(s) => (40, s + 10),
            None => (20, freq),
        }
    }
}

/// How the access point is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub phy: String,
    /// As the owner of a Wi-Fi Direct group: for other devices the same network, but many cards
    /// allow only this one on a channel of its own beside a Wi-Fi network.
    pub group_owner: bool,
    pub freq: u32,
    pub width: u32,
    pub middle: u32,
    /// Shares the channel with this client interface and has to follow it.
    pub follows: Option<String>,
    /// This client interface has to go for the time of sharing.
    pub stops: Option<String>,
    /// Not the band the person chose.
    pub other_band: bool,
    pub sae: bool,
    pub ht40: bool,
    pub vht: bool,
    pub he: bool,
}

/// `needs_wifi`: the internet to share comes over a Wi-Fi network.
fn plan_on(card: &Card, clients: &[&Iface], band: Band, needs_wifi: bool, heard: &BTreeMap<u32, u32>) -> Result<Plan, Why> {
    if !card.is_point() {
        return Err(Why::NoPoint);
    }
    let make = |freq: u32, group_owner: bool, follows: Option<&Iface>, stops: Option<&Iface>| {
        let (width, middle) = card.width(freq);
        Plan {
            phy: card.phy.clone(),
            group_owner,
            freq,
            width,
            middle,
            follows: follows.map(|i| i.name.clone()),
            stops: stops.map(|i| i.name.clone()),
            other_band: band != Band::Auto && band_of(freq) != band,
            sae: card.sae,
            ht40: card.ht40,
            vht: card.vht,
            he: card.he,
        }
    };
    let own = card.any_quiet(band, heard);
    let (point, owner) = (card.beside_client(POINT), card.beside_client(GROUP_OWNER));
    let Some(wifi) = clients.iter().find(|c| c.joined()) else {
        // A client that joins nothing still takes its place on the card.
        let idle = clients.first().filter(|_| point == 0);
        return own.map(|f| make(f, false, None, idle.copied())).ok_or(Why::NoChannel);
    };
    let here = card.is_free(wifi.freq);
    let fits = band == Band::Auto || band_of(wifi.freq) == band;
    // The channel of the network first: the card does not have to jump between two.
    if here && fits && point > 0 {
        return Ok(make(wifi.freq, false, (point < 2).then_some(*wifi), None));
    }
    if let Some(f) = own {
        if point >= 2 {
            return Ok(make(f, false, None, None));
        }
        if owner >= 2 {
            return Ok(make(f, true, None, None));
        }
    }
    if here && point > 0 {
        return Ok(make(wifi.freq, false, Some(*wifi), None));
    }
    if here && owner > 0 {
        return Ok(make(wifi.freq, true, Some(*wifi), None));
    }
    if !needs_wifi {
        return own.map(|f| make(f, false, None, Some(*wifi))).ok_or(Why::NoChannel);
    }
    Err(if point == 0 && owner == 0 { Why::OneThing } else { Why::WifiChannel })
}

/// The best card for an access point: one that leaves the Wi-Fi network alone, if there is one.
pub fn plan(cards: &[Card], ifaces: &[Iface], band: Band, needs_wifi: bool, heard: &BTreeMap<u32, u32>) -> Result<Plan, Why> {
    let all: Vec<_> = cards
        .iter()
        .map(|c| {
            let clients: Vec<&Iface> = ifaces.iter().filter(|i| i.phy == c.phy && i.kind == CLIENT).collect();
            let joined = clients.iter().any(|i| i.joined());
            (joined, plan_on(c, &clients, band, needs_wifi && joined, heard))
        })
        .collect();
    let worth = |(joined, p): &(bool, Result<Plan, Why>)| match p {
        Ok(p) => u8::from(p.stops.is_some() && *joined) * 8 + u8::from(p.other_band) * 4 + u8::from(p.group_owner) * 2 + u8::from(*joined),
        Err(Why::NoPoint) => 255,
        Err(_) => 254,
    };
    all.into_iter().min_by_key(worth).map_or(Err(Why::NoCard), |(_, p)| p)
}

/// `iw` writes every byte of a name that is not plain ASCII as `\xd0`.
fn unescaped(s: &str) -> String {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        let code = b.get(i..i + 4).filter(|c| c.starts_with(b"\\x"));
        match code.and_then(|c| u8::from_str_radix(std::str::from_utf8(&c[2..]).ok()?, 16).ok()) {
            Some(v) => (out.push(v), i += 4),
            None => (out.push(b[i]), i += 1),
        };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const INTEL: &str = include_str!("../tests/iw-intel-ax211.txt");
    const DEV: &str = "phy#0\n\tUnnamed/non-netdev interface\n\t\twdev 0x2\n\t\taddr 02:00:00:00:00:42\n\t\ttype P2P-device\n\tInterface wlan0\n\t\tifindex 3\n\t\twdev 0x1\n\t\taddr 02:00:00:00:00:41\n\t\tssid Home 5G\n\t\ttype managed\n\t\tchannel 36 (5180 MHz), width: 80 MHz, center1: 5210 MHz\n";

    fn card(combos: &[&str], freqs: &[(u32, bool)]) -> Card {
        Card {
            phy: "phy0".into(),
            modes: vec!["managed".into(), POINT.into(), GROUP_OWNER.into()],
            channels: freqs.iter().map(|(freq, free)| Channel { freq: *freq, free: *free, widest: 80 }).collect(),
            combinations: combos.iter().map(|c| combination(c)).collect(),
            adds: true,
            sae: true,
            ht40: true,
            vht: true,
            he: true,
        }
    }

    #[test]
    fn names_of_networks_are_read_in_every_script() {
        assert_eq!(unescaped(r"\xd0\x94\xd0\xbe\xd0\xbc 5G\x20"), "Дом 5G ");
        assert_eq!(unescaped(r"a\x5cb \xZ"), r"a\b \xZ");
    }

    #[test]
    fn the_country_may_want_it_narrower() {
        let mut c = card(&[], &ALL);
        assert_eq!(c.width(5180), (80, 5210));
        c.limit("Band 2:\n\t* 5180 MHz [36] \n\t  Channel widths: 20MHz HT40+\n\t* 5200 MHz [40] \n\t  Channel widths: 20MHz HT40- VHT80\n");
        assert_eq!((c.width(5180), c.width(5220)), ((40, 5190), (40, 5230)));
        c.limit("\t* 5180 MHz [36] \n\t  Channel widths: 20MHz\n");
        assert_eq!(c.width(5180), (20, 5180));
    }

    fn joined(freq: u32) -> Vec<Iface> {
        vec![Iface { phy: "phy0".into(), name: "wlan0".into(), kind: "managed".into(), ssid: "Home".into(), freq }]
    }

    fn try_plan(c: &Card, freq: u32, band: Band, needs_wifi: bool) -> Result<Plan, Why> {
        plan(std::slice::from_ref(c), &joined(freq), band, needs_wifi, &BTreeMap::new())
    }

    const ONE: &str = "#{ managed } <= 1, #{ AP, P2P-client, P2P-GO } <= 1, #{ P2P-device } <= 1, total <= 3, #channels <= 1";
    const TWO_OWNER: &str = "#{ managed } <= 1, #{ P2P-client, P2P-GO } <= 1, #{ P2P-device } <= 1, total <= 3, #channels <= 2";
    const ALL: [(u32, bool); 7] = [(2412, true), (2437, true), (2462, true), (5180, true), (5200, true), (5220, true), (5240, true)];

    #[test]
    fn a_real_card_is_read() {
        let c = &cards(INTEL)[0];
        assert_eq!((c.phy.as_str(), c.adds, c.sae, c.ht40, c.vht, c.he), ("phy0", true, true, true, true, true));
        assert_eq!((c.beside_client(POINT), c.beside_client(GROUP_OWNER)), (1, 2));
        assert_eq!(c.combinations.len(), 2);
        assert_eq!(c.combinations[1].limits[1].0, ["AP", "P2P-client", "P2P-GO"]);
        assert_eq!(c.bands(), [Band::Ghz2], "5 GHz is «no IR» on it");
        let i = ifaces(DEV);
        assert_eq!(i.len(), 1);
        assert_eq!((i[0].name.as_str(), i[0].ssid.as_str(), i[0].freq), ("wlan0", "Home 5G", 5180));
        assert!(i[0].joined());
        // Its network is on a channel where it may not be an access point: it takes one of its own.
        let p = plan(std::slice::from_ref(c), &i, Band::Auto, true, &BTreeMap::new()).unwrap();
        assert!(p.group_owner && p.stops.is_none() && p.follows.is_none());
        assert_eq!((band_of(p.freq), p.width), (Band::Ghz2, 20));
    }

    #[test]
    fn the_channel_of_the_network_is_shared_when_it_may_be() {
        let c = card(&[ONE], &ALL);
        let p = try_plan(&c, 5200, Band::Auto, true).unwrap();
        assert_eq!((p.freq, p.width, p.middle, p.follows.as_deref()), (5200, 80, 5210, Some("wlan0")));
        assert!(!p.group_owner && p.stops.is_none());
        // Another band was chosen, but there is only one channel at a time.
        let p = try_plan(&c, 5200, Band::Ghz2, true).unwrap();
        assert_eq!((p.freq, p.other_band), (5200, true));
        // As a group owner it may have a second one.
        let p = try_plan(&card(&[ONE, TWO_OWNER], &ALL), 5200, Band::Ghz2, true).unwrap();
        assert_eq!((band_of(p.freq), p.group_owner, p.other_band, p.follows), (Band::Ghz2, true, false, None));
        let two = card(&["#{ managed, AP } <= 2, total <= 2, #channels <= 2"], &ALL);
        let p = try_plan(&two, 5200, Band::Ghz2, true).unwrap();
        assert_eq!((band_of(p.freq), p.group_owner, p.follows), (Band::Ghz2, false, None));
    }

    #[test]
    fn why_not_is_told_apart() {
        let single = card(&[], &ALL);
        assert_eq!(try_plan(&single, 5200, Band::Auto, true), Err(Why::OneThing));
        let p = try_plan(&single, 5200, Band::Auto, false).unwrap();
        assert_eq!(p.stops.as_deref(), Some("wlan0"), "the internet comes by cable: Wi-Fi gives way");
        let one = card(&["#{ managed } <= 1, #{ AP } <= 1, total <= 2, #channels <= 1"], &[(2412, true), (5260, false)]);
        assert_eq!(try_plan(&one, 5260, Band::Auto, true), Err(Why::WifiChannel));
        assert_eq!(try_plan(&card(&[ONE], &[(5260, false)]), 5260, Band::Auto, false), Err(Why::NoChannel));
        let mut no = single.clone();
        no.modes.retain(|m| m != POINT);
        assert_eq!(try_plan(&no, 5200, Band::Auto, true), Err(Why::NoPoint));
        assert_eq!(plan(&[], &[], Band::Auto, true, &BTreeMap::new()), Err(Why::NoCard));
        // `#{ managed, AP } <= 1` is one of them, not both.
        let either = card(&["#{ managed, AP } <= 1, #{ P2P-device } <= 1, total <= 2, #channels <= 1"], &ALL);
        assert_eq!(try_plan(&either, 5200, Band::Auto, true), Err(Why::OneThing));
    }

    #[test]
    fn a_second_card_takes_over() {
        let a = card(&[ONE], &ALL);
        let b = Card { phy: "phy1".into(), ..card(&[], &ALL) };
        let p = plan(&[a, b], &joined(5180), Band::Auto, true, &BTreeMap::new()).unwrap();
        assert_eq!((p.phy.as_str(), p.follows), ("phy1", None));
    }

    #[test]
    fn a_free_channel_is_quiet_and_wide() {
        let c = card(&[], &ALL);
        let heard = heard("BSS a\n\tfreq: 2412.0\nBSS b\n\tfreq: 2412\nBSS c\n\tfreq: 2437.0\n");
        assert_eq!(heard.get(&2412), Some(&2));
        assert_eq!(c.quiet(Band::Ghz2, &heard), Some(2462));
        assert_eq!(band_of(c.any_quiet(Band::Auto, &heard).unwrap()), Band::Ghz5);
        assert_eq!(band_of(c.any_quiet(Band::Ghz6, &heard).unwrap()), Band::Ghz5, "no 6 GHz here");
        let narrow = card(&[], &[(5180, true), (5200, true), (5220, false)]);
        assert_eq!(narrow.width(5200), (40, 5190));
        assert_eq!(narrow.width(5220), (20, 5220));
        assert_eq!(c.width(2437), (20, 2437));
        assert_eq!((channel_number(2437), channel_number(5180), channel_number(5975)), (6, 36, 5));
    }
}
