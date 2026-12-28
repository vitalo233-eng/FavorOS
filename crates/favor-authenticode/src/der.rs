//! Walking through DER, nothing more: signatures and certificates are checked by ring and webpki.

#[derive(Clone, Copy, Debug)]
pub struct Item<'a> {
    pub tag: u8,
    pub body: &'a [u8],
    /// With the tag and the length.
    pub all: &'a [u8],
}

pub const INT: u8 = 0x02;
pub const BITS: u8 = 0x03;
pub const OCTETS: u8 = 0x04;
pub const OID: u8 = 0x06;
pub const UTC: u8 = 0x17;
pub const TIME: u8 = 0x18;
pub const SEQ: u8 = 0x30;
pub const SET: u8 = 0x31;

/// Takes the next item off `data`.
pub fn next<'a>(data: &mut &'a [u8]) -> Option<Item<'a>> {
    let d = *data;
    let (tag, first) = (*d.first()?, *d.get(1)? as usize);
    if tag & 0x1f == 0x1f {
        return None;
    }
    let (len, head) = match first {
        0..=0x7f => (first, 2),
        0x81..=0x84 => {
            let n = first - 0x80;
            (d.get(2..2 + n)?.iter().fold(0usize, |a, b| a << 8 | *b as usize), 2 + n)
        }
        _ => return None,
    };
    let end = head.checked_add(len)?;
    let item = Item { tag, body: d.get(head..end)?, all: &d[..end] };
    *data = &d[end..];
    Some(item)
}

/// The next item, when it has this tag; otherwise nothing is taken.
pub fn take<'a>(data: &mut &'a [u8], tag: u8) -> Option<Item<'a>> {
    let mut d = *data;
    let i = next(&mut d).filter(|i| i.tag == tag)?;
    *data = d;
    Some(i)
}

pub fn items(mut data: &[u8]) -> impl Iterator<Item = Item<'_>> {
    std::iter::from_fn(move || next(&mut data))
}

/// Seconds since 1970 of a UTCTime or GeneralizedTime.
pub fn time(i: Item) -> Option<i64> {
    let s = std::str::from_utf8(i.body).ok()?.strip_suffix('Z')?;
    let s = s.split('.').next()?;
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (y, s) = match (i.tag, s.len()) {
        (UTC, 12) => {
            let y: i64 = s[..2].parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, &s[2..])
        }
        (TIME, 14) => (s[..4].parse().ok()?, &s[4..]),
        _ => return None,
    };
    let n = |at: usize| s[at..at + 2].parse::<i64>().ok();
    let (m, d) = (n(0)?, n(2)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days since 1970, years starting in March.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + d - 1 - 719_468;
    Some(days * 86400 + n(4)? * 3600 + n(6)? * 60 + n(8)?)
}
