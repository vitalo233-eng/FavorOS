//! Tags: reading, writing and locking the NDEF message of a tag of type 2 (NTAG, Ultralight),
//! 4 (ISO-DEP: DESFire, NTAG 424) and 5 (ISO 15693: ICODE). Other cards are only told as such:
//! nothing on them is asked for.

use serde::{Deserialize, Serialize};

use crate::ndef::MAX_MESSAGE;

/// Sends a command to the tag in the field and waits for what it answers.
pub trait Radio {
    fn ask(&mut self, command: &[u8]) -> Result<Vec<u8>, Trouble>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trouble {
    /// The tag left the field or does not answer.
    Gone,
    /// The tag said no: a password, a lock.
    Refused,
    /// What is on the tag is broken.
    Broken,
    /// The message is longer than the tag.
    TooLong,
    /// Read back, it is not what was written.
    NotWritten,
    /// This kind of tag cannot do it.
    Unable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Type2,
    Type4,
    Type5,
    /// A card without a message anybody may read: of a bank, of a door, of transport.
    Card,
}

/// A tag as it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub kind: Kind,
    /// Bytes a message may have.
    pub room: usize,
    pub writable: bool,
    /// It can be made read only for good.
    pub lockable: bool,
    pub message: Vec<u8>,
    /// There is a message, but it makes no sense; it can be written over.
    pub broken: bool,
}

impl Found {
    pub fn card() -> Self {
        Self { kind: Kind::Card, room: 0, writable: false, lockable: false, message: Vec::new(), broken: false }
    }
}

/// Which protocol the tag was found with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protocol {
    Type2,
    IsoDep,
    Type5,
    Other,
}

pub fn read(r: &mut dyn Radio, p: &Protocol) -> Result<Found, Trouble> {
    match p {
        Protocol::Type2 => Ok(Memory::open(r, Kind::Type2)?.map_or_else(Found::card, |m| m.found)),
        Protocol::Type5 => Ok(Memory::open(r, Kind::Type5)?.map_or_else(Found::card, |m| m.found)),
        Protocol::IsoDep => type4::read(r),
        Protocol::Other => Ok(Found::card()),
    }
}

/// Writes the message and reads it back.
pub fn write(r: &mut dyn Radio, p: &Protocol, message: &[u8]) -> Result<Found, Trouble> {
    let before = read(r, p)?;
    if !before.writable {
        return Err(if before.kind == Kind::Card { Trouble::Unable } else { Trouble::Refused });
    }
    if message.len() > before.room {
        return Err(Trouble::TooLong);
    }
    match p {
        Protocol::Type2 => Memory::open(r, Kind::Type2)?.ok_or(Trouble::Unable)?.write(r, message)?,
        Protocol::Type5 => Memory::open(r, Kind::Type5)?.ok_or(Trouble::Unable)?.write(r, message)?,
        Protocol::IsoDep => type4::write(r, message)?,
        Protocol::Other => return Err(Trouble::Unable),
    }
    let after = read(r, p)?;
    if after.message == message { Ok(after) } else { Err(Trouble::NotWritten) }
}

/// Makes the tag read only. There is no way back.
pub fn lock(r: &mut dyn Radio, p: &Protocol) -> Result<Found, Trouble> {
    let before = read(r, p)?;
    if !before.lockable {
        return Err(Trouble::Unable);
    }
    // The access byte of the capability container: these bits can only be set.
    let cc = type2_read(r, 3)?;
    type2_write(r, 3, [cc[0], cc[1], cc[2], cc[3] | 0x0f])?;
    type2_write(r, 2, [0, 0, 0xff, 0xff])?;
    let after = read(r, p)?;
    // Chips known by their version have more lock bits behind the data. One that does not know
    // the question falls silent, so this comes last; the tag is read only already.
    if let Ok(v) = r.ask(&[0x60]) {
        let page = match (v.get(2), v.get(6)) {
            (Some(4), Some(0x0f)) => Some(0x28),
            (Some(4), Some(0x11)) => Some(0x82),
            (Some(4), Some(0x13)) => Some(0xe2),
            _ => None,
        };
        if let Some(page) = page {
            let _ = type2_write(r, page, [0xff, 0xff, 0xff, 0]);
        }
    }
    if after.writable { Err(Trouble::NotWritten) } else { Ok(after) }
}

/// Still there? The cheapest question a tag answers without changing anything.
pub fn is_there(r: &mut dyn Radio, p: &Protocol) -> bool {
    match p {
        Protocol::Type2 => type2_read(r, 0).is_ok(),
        Protocol::Type5 => r.ask(&[0x02, 0x20, 0]).is_ok(),
        Protocol::IsoDep => r.ask(&type4::SELECT_NDEF).is_ok(),
        Protocol::Other => false,
    }
}

/// Four pages from `page` on; the chip begins anew after its last one.
fn type2_read(r: &mut dyn Radio, page: u8) -> Result<[u8; 16], Trouble> {
    r.ask(&[0x30, page])?.try_into().map_err(|_| Trouble::Refused)
}

fn type2_write(r: &mut dyn Radio, page: u8, d: [u8; 4]) -> Result<(), Trouble> {
    match r.ask(&[0xa2, page, d[0], d[1], d[2], d[3]])?.as_slice() {
        // Four bits of consent; some adapters answer with nothing.
        [] => Ok(()),
        [a] if a & 0x0f == 0x0a => Ok(()),
        _ => Err(Trouble::Refused),
    }
}

/// Types 2 and 5: a flat memory with blocks in it, one of which is the message.
struct Memory {
    kind: Kind,
    /// Bytes written at once.
    unit: usize,
    /// All bytes from the start of the chip, as far as the message was read.
    bytes: Vec<u8>,
    /// Positions a message may use, in order.
    free: Vec<usize>,
    /// Nothing says that there is a message yet: this is where to say it.
    say_at: Option<usize>,
    found: Found,
}

const TLV_NOTHING: u8 = 0;
const TLV_LOCKS: u8 = 1;
const TLV_RESERVED: u8 = 2;
const TLV_MESSAGE: u8 = 3;
const TLV_END: u8 = 0xfe;

impl Memory {
    fn fetch(r: &mut dyn Radio, kind: Kind, bytes: &mut Vec<u8>, unit: usize, upto: usize) -> Result<(), Trouble> {
        while bytes.len() < upto {
            let n = u8::try_from(bytes.len() / unit).map_err(|_| Trouble::Broken)?;
            if kind == Kind::Type2 {
                bytes.extend(type2_read(r, n)?);
            } else {
                let b = type5_block(r, n)?;
                if b.len() != unit {
                    return Err(Trouble::Broken);
                }
                bytes.extend(b);
            }
        }
        Ok(())
    }

    /// `None`: there is no place for a message on it.
    fn open(r: &mut dyn Radio, kind: Kind) -> Result<Option<Self>, Trouble> {
        let (mut bytes, unit, start, end, writable, lockable);
        if kind == Kind::Type2 {
            unit = 4;
            bytes = type2_read(r, 0)?.to_vec();
            let cc = [bytes[12], bytes[13], bytes[14], bytes[15]];
            if cc[0] != 0xe1 || cc[1] >> 4 != 1 {
                return Ok(None);
            }
            (start, end) = (16, 16 + usize::from(cc[2]) * 8);
            // Lock bits of the first pages count as well: a write there would fail half way.
            let open = cc[3] == 0 && bytes[10] & 0xf0 == 0 && bytes[11] == 0;
            (writable, lockable) = (open, open && bytes[10] & 0x08 == 0);
        } else {
            bytes = type5_block(r, 0)?;
            unit = bytes.len();
            if !(4..=32).contains(&unit) || bytes[0] != 0xe1 || bytes[1] >> 6 != 1 {
                return Ok(None);
            }
            let long = bytes[2] == 0;
            if long {
                Self::fetch(r, kind, &mut bytes, unit, 8)?;
            }
            let size = if long { usize::from(u16::from_be_bytes([bytes[6], bytes[7]])) } else { usize::from(bytes[2]) };
            start = if long { 8 } else { 4 };
            // Blocks have a number of one byte here.
            end = (start + size * 8).min(unit * 256);
            (writable, lockable) = (bytes[1] & 0x0f == 0, false);
        }
        // A capability container that lies about the size: page numbers have one byte.
        let end = end.min(unit * 256);
        let mut reserved: Vec<(usize, usize)> = Vec::new();
        let mut at = start;
        let mut zeros = None;
        // Walk over the blocks until the message.
        let (len_at, say_at) = loop {
            while let Some(&(_, e)) = reserved.iter().find(|(s, e)| (*s..*e).contains(&at)) {
                at = e;
            }
            let new = |spot: usize| (spot + 3 <= end).then_some((spot + 1, Some(spot)));
            if at + 2 > end {
                // Nothing but zeros up to the end.
                let Some(found) = zeros.and_then(new) else { return Ok(None) };
                break found;
            }
            Self::fetch(r, kind, &mut bytes, unit, at + 2)?;
            if bytes[at] != TLV_NOTHING && bytes[at] != TLV_END {
                zeros = None;
            }
            match bytes[at] {
                TLV_NOTHING => {
                    zeros = zeros.or(Some(at));
                    at += 1;
                }
                TLV_MESSAGE => break (at + 1, None),
                TLV_END => {
                    let Some(found) = new(at) else { return Ok(None) };
                    break found;
                }
                t => {
                    let len = usize::from(bytes[at + 1]);
                    if len == 0xff || at + 2 + len > end {
                        return Ok(None);
                    }
                    Self::fetch(r, kind, &mut bytes, unit, at + 2 + len)?;
                    let v = &bytes[at + 2..at + 2 + len];
                    if let (TLV_LOCKS | TLV_RESERVED, [place, size, control], true) = (t, v, kind == Kind::Type2) {
                        let from = usize::from(place >> 4) * (1 << (control & 0x0f)) + usize::from(place & 0x0f);
                        let n = if *size == 0 { 256 } else { usize::from(*size) };
                        reserved.push((from, from + if t == TLV_LOCKS { n.div_ceil(8) } else { n }));
                    }
                    at += 2 + len;
                }
            }
        };
        // Reserved bytes between the two would need care nobody needs: no such tags are made.
        if say_at.is_some() && reserved.iter().any(|(s, e)| (*s..*e).contains(&len_at)) {
            return Ok(None);
        }
        let is_free = |i: &usize| !reserved.iter().any(|(s, e)| (*s..*e).contains(i));
        let free: Vec<usize> = (len_at..end).filter(is_free).collect();
        let room = free.len().saturating_sub(1);
        let room = if room > 254 { free.len().saturating_sub(3).max(254) } else { room }.min(MAX_MESSAGE);
        let mut m = Self { kind, unit, bytes, free, say_at, found: Found { kind, room, writable, lockable, message: Vec::new(), broken: false } };
        if say_at.is_none() {
            m.message(r)?;
        }
        Ok(Some(m))
    }

    fn message(&mut self, r: &mut dyn Radio) -> Result<(), Trouble> {
        let mut get = |i: usize| -> Result<u8, Trouble> {
            let at = *self.free.get(i).ok_or(Trouble::Broken)?;
            Self::fetch(r, self.kind, &mut self.bytes, self.unit, at + 1)?;
            Ok(self.bytes[at])
        };
        let (len, from) = match get(0)? {
            0xff => (usize::from(u16::from_be_bytes([get(1)?, get(2)?])), 3),
            l => (usize::from(l), 1),
        };
        if len > self.found.room {
            self.found.broken = true;
            return Ok(());
        }
        self.found.message = (0..len).map(|i| get(from + i)).collect::<Result<_, _>>()?;
        Ok(())
    }

    /// First the length becomes zero, then the message is written, then its length: a tag that is
    /// taken away in the middle is empty and not full of rubbish.
    fn write(mut self, r: &mut dyn Radio, message: &[u8]) -> Result<(), Trouble> {
        let mut new = if message.len() < 255 { vec![message.len() as u8] } else { [&[0xff][..], &(message.len() as u16).to_be_bytes()].concat() };
        new.extend(message);
        if new.len() < self.free.len() {
            new.push(TLV_END);
        }
        let last = self.free[new.len() - 1];
        let whole = (last / self.unit + 1) * self.unit;
        Self::fetch(r, self.kind, &mut self.bytes, self.unit, whole)?;
        let mut goal = self.bytes.clone();
        for (at, b) in self.free.iter().zip(&new) {
            goal[*at] = *b;
        }
        let (len, unit) = (self.free[0], self.unit);
        let first = len / unit;
        self.bytes[len] = 0;
        if let Some(at) = self.say_at {
            (self.bytes[at], goal[at]) = (TLV_MESSAGE, TLV_MESSAGE);
        }
        self.put(r, first, &self.bytes)?;
        if let Some(n) = self.say_at.map(|at| at / unit).filter(|n| *n != first) {
            self.put(r, n, &self.bytes)?;
        }
        for n in first + 1..whole / unit {
            if goal[n * unit..(n + 1) * unit] != self.bytes[n * unit..(n + 1) * unit] {
                self.put(r, n, &goal)?;
            }
        }
        self.put(r, first, &goal)
    }

    fn put(&self, r: &mut dyn Radio, n: usize, from: &[u8]) -> Result<(), Trouble> {
        let d = &from[n * self.unit..(n + 1) * self.unit];
        let n = u8::try_from(n).map_err(|_| Trouble::Broken)?;
        if self.kind == Kind::Type2 {
            return type2_write(r, n, d.try_into().map_err(|_| Trouble::Broken)?);
        }
        match r.ask(&[&[0x02, 0x21, n][..], d].concat())?.first() {
            Some(0) => Ok(()),
            _ => Err(Trouble::Refused),
        }
    }
}

fn type5_block(r: &mut dyn Radio, n: u8) -> Result<Vec<u8>, Trouble> {
    let a = r.ask(&[0x02, 0x20, n])?;
    match a.split_first() {
        Some((0, d)) if !d.is_empty() => Ok(d.to_vec()),
        _ => Err(Trouble::Refused),
    }
}

mod type4 {
    use super::*;

    pub const SELECT_NDEF: [u8; 13] = [0, 0xa4, 4, 0, 7, 0xd2, 0x76, 0, 0, 0x85, 1, 1, 0];

    /// `None`: the card said no.
    fn send(r: &mut dyn Radio, command: &[u8]) -> Result<Option<Vec<u8>>, Trouble> {
        let mut a = r.ask(command)?;
        let ok = a.ends_with(&[0x90, 0]);
        a.truncate(a.len().saturating_sub(2));
        Ok(ok.then_some(a))
    }

    fn select(r: &mut dyn Radio, file: [u8; 2]) -> Result<bool, Trouble> {
        Ok(send(r, &[0, 0xa4, 0, 0x0c, 2, file[0], file[1]])?.is_some())
    }

    fn part(r: &mut dyn Radio, at: usize, n: usize) -> Result<Vec<u8>, Trouble> {
        let a = send(r, &[0, 0xb0, (at >> 8) as u8, at as u8, n as u8])?.ok_or(Trouble::Refused)?;
        if a.is_empty() || a.len() > n { Err(Trouble::Broken) } else { Ok(a) }
    }

    struct Card {
        found: Found,
        /// Bytes sent to it at once.
        most: usize,
    }

    fn open(r: &mut dyn Radio) -> Result<Option<Card>, Trouble> {
        if send(r, &SELECT_NDEF)?.is_none() || !select(r, [0xe1, 3])? {
            return Ok(None);
        }
        let cc = part(r, 0, 15)?;
        // Length, version, the most it answers, the most it takes, then the message file.
        if cc.len() < 15 || cc[2] >> 4 == 0 || cc[7] != 4 || cc[8] < 6 {
            return Ok(None);
        }
        let two = |i: usize| usize::from(u16::from_be_bytes([cc[i], cc[i + 1]]));
        let (answers, takes, size) = (two(3).clamp(1, 250), two(5).clamp(1, 250), two(11).min(0x7fff));
        if cc[13] != 0 || size < 3 || !select(r, [cc[9], cc[10]])? {
            return Ok(None);
        }
        let room = (size - 2).min(MAX_MESSAGE);
        let head = part(r, 0, 2)?;
        let len = usize::from(u16::from_be_bytes(head.try_into().map_err(|_| Trouble::Broken)?));
        let broken = len > room;
        let len = if broken { 0 } else { len };
        let mut message = Vec::with_capacity(len);
        while message.len() < len {
            message.extend(part(r, 2 + message.len(), answers.min(len - message.len()))?);
        }
        Ok(Some(Card { found: Found { kind: Kind::Type4, room, writable: cc[14] == 0, lockable: false, message, broken }, most: takes }))
    }

    pub fn read(r: &mut dyn Radio) -> Result<Found, Trouble> {
        Ok(open(r)?.map_or_else(Found::card, |c| c.found))
    }

    fn put(r: &mut dyn Radio, at: usize, d: &[u8]) -> Result<(), Trouble> {
        send(r, &[&[0, 0xd6, (at >> 8) as u8, at as u8, d.len() as u8][..], d].concat())?.map(drop).ok_or(Trouble::Refused)
    }

    pub fn write(r: &mut dyn Radio, message: &[u8]) -> Result<(), Trouble> {
        let card = open(r)?.ok_or(Trouble::Unable)?;
        put(r, 0, &[0, 0])?;
        for (i, d) in message.chunks(card.most).enumerate() {
            put(r, 2 + i * card.most, d)?;
        }
        put(r, 0, &(message.len() as u16).to_be_bytes())
    }
}

/// Tags that exist only here, for the tests of this crate and of the program.
pub mod pretend {
    use super::*;

    pub struct Type2 {
        pub memory: Vec<u8>,
        /// Leaves the field after so many writes.
        pub writes_left: usize,
        pub asleep: bool,
        /// Answers what chip it is.
        pub version: Option<u8>,
    }

    impl Type2 {
        /// As it comes from the shop: 144 bytes, lock bits behind them.
        pub fn ntag213() -> Self {
            let mut memory = vec![0; 45 * 4];
            memory[0] = 4;
            memory[12..16].copy_from_slice(&[0xe1, 0x10, 0x12, 0]);
            memory[16..24].copy_from_slice(&[1, 3, 0xa0, 0x0c, 0x34, 3, 0, 0xfe]);
            Self { memory, writes_left: usize::MAX, asleep: false, version: Some(0x0f) }
        }

        pub fn ntag216() -> Self {
            let mut memory = vec![0; 231 * 4];
            memory[12..16].copy_from_slice(&[0xe1, 0x10, 0x6d, 0]);
            memory[16..19].copy_from_slice(&[3, 0, 0xfe]);
            Self { memory, writes_left: usize::MAX, asleep: false, version: Some(0x13) }
        }
    }

    impl Radio for Type2 {
        fn ask(&mut self, c: &[u8]) -> Result<Vec<u8>, Trouble> {
            if self.asleep {
                return Err(Trouble::Gone);
            }
            match *c {
                [0x30, page] if usize::from(page) * 4 < self.memory.len() => Ok((0..16).map(|i| self.memory[(usize::from(page) * 4 + i) % self.memory.len()]).collect()),
                [0xa2, page, ..] if c.len() == 6 && usize::from(page) * 4 < self.memory.len() && page > 1 => {
                    if self.writes_left == 0 {
                        self.asleep = true;
                        return Err(Trouble::Gone);
                    }
                    self.writes_left -= 1;
                    let at = usize::from(page) * 4;
                    let (lock, only) = (u16::from_le_bytes([self.memory[10], self.memory[11]]), page < 4);
                    if page < 16 && page > 2 && lock & (1 << page) != 0 {
                        self.asleep = true;
                        return Ok(vec![0]);
                    }
                    for i in 0..4 {
                        // The number of the chip stays; locks and the container only gain bits.
                        match (page, i) {
                            (2, 0 | 1) => {}
                            _ if only => self.memory[at + i] |= c[2 + i],
                            _ => self.memory[at + i] = c[2 + i],
                        }
                    }
                    Ok(vec![0x0a])
                }
                [0x60] if self.version.is_some() => Ok(vec![0, 4, 4, 2, 1, 0, self.version.unwrap_or_default(), 3]),
                _ => {
                    self.asleep = true;
                    Ok(vec![0])
                }
            }
        }
    }

    pub struct Type4 {
        pub file: Vec<u8>,
        pub open: Option<[u8; 2]>,
        pub read_only: bool,
    }

    impl Radio for Type4 {
        fn ask(&mut self, c: &[u8]) -> Result<Vec<u8>, Trouble> {
            let no = Ok(vec![0x6a, 0x82]);
            let size = self.file.len() as u16;
            let cc = [&[0, 15, 0x20, 0, 0x3b, 0, 0x34, 4, 6, 0xe1, 4][..], &size.to_be_bytes(), &[0, if self.read_only { 0xff } else { 0 }]].concat();
            match c {
                _ if c == type4::SELECT_NDEF => Ok(vec![0x90, 0]),
                [0, 0xa4, 0, 0x0c, 2, a, b] => {
                    self.open = Some([*a, *b]);
                    Ok(vec![0x90, 0])
                }
                [0, 0xb0, h, l, n] => {
                    let from = if self.open == Some([0xe1, 3]) { &cc } else { &self.file };
                    let at = usize::from(*h) << 8 | usize::from(*l);
                    from.get(at..at + usize::from(*n)).map_or(no, |d| Ok([d, &[0x90, 0]].concat()))
                }
                [0, 0xd6, h, l, n, d @ ..] if !self.read_only && d.len() == usize::from(*n) && *n <= 0x34 => {
                    let at = usize::from(*h) << 8 | usize::from(*l);
                    match self.file.get_mut(at..at + d.len()) {
                        Some(f) => {
                            f.copy_from_slice(d);
                            Ok(vec![0x90, 0])
                        }
                        None => no,
                    }
                }
                _ => no,
            }
        }
    }

    pub struct Type5 {
        pub memory: Vec<u8>,
    }

    impl Radio for Type5 {
        fn ask(&mut self, c: &[u8]) -> Result<Vec<u8>, Trouble> {
            let at = c.get(2).map_or(usize::MAX, |n| usize::from(*n) * 4);
            match (c, self.memory.get_mut(at..at.saturating_add(4))) {
                ([2, 0x20, _], Some(b)) => Ok([&[0][..], b].concat()),
                ([2, 0x21, _, d @ ..], Some(b)) if d.len() == 4 => {
                    b.copy_from_slice(d);
                    Ok(vec![0])
                }
                _ => Ok(vec![1, 0x10]),
            }
        }
    }

    /// A card that knows nothing of messages, as one of a bank.
    pub struct Bank;

    impl Radio for Bank {
        fn ask(&mut self, _: &[u8]) -> Result<Vec<u8>, Trouble> {
            Ok(vec![0x6a, 0x82])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pretend::*;
    use super::*;

    fn message(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + 1) as u8).collect()
    }

    #[test]
    fn a_new_ntag_takes_a_message() {
        let mut t = Type2::ntag213();
        let f = read(&mut t, &Protocol::Type2).unwrap();
        assert_eq!((f.room, f.writable, f.lockable, f.message.len()), (137, true, true, 0));
        for n in [1, 3, 40, 137, 0] {
            assert_eq!(write(&mut t, &Protocol::Type2, &message(n)).unwrap().message, message(n), "{n} bytes");
            // What was before the message and behind the data is as it was.
            assert_eq!(t.memory[16..21], [1, 3, 0xa0, 0x0c, 0x34]);
            assert_eq!(t.memory[160..], [0; 20]);
        }
        assert_eq!(write(&mut t, &Protocol::Type2, &message(138)), Err(Trouble::TooLong));
        assert!(!t.asleep);
    }

    #[test]
    fn long_messages_have_long_lengths() {
        let mut t = Type2::ntag216();
        assert_eq!(read(&mut t, &Protocol::Type2).unwrap().room, 868);
        for n in [254, 255, 868] {
            assert_eq!(write(&mut t, &Protocol::Type2, &message(n)).unwrap().message, message(n));
        }
    }

    #[test]
    fn a_tag_taken_away_is_empty_and_not_broken() {
        for n in 0..12 {
            let mut t = Type2::ntag213();
            write(&mut t, &Protocol::Type2, &message(30)).unwrap();
            t.writes_left = n;
            let new = [9; 40];
            let r = write(&mut t, &Protocol::Type2, &new);
            (t.asleep, t.writes_left) = (false, usize::MAX);
            let left = read(&mut t, &Protocol::Type2).unwrap().message;
            match n {
                0 => assert_eq!(left, message(30)),
                _ if r.is_ok() => assert_eq!(left, new),
                _ => assert_eq!(left, [0u8; 0], "after {n} writes"),
            }
        }
    }

    #[test]
    fn a_tag_that_was_never_written() {
        // Zeros only; an end mark only; an end mark after another block, over a page border.
        for head in [&[][..], &[0xfe], &[0, 0, 0xfe], &[0xfd, 1, 7, 0xfe]] {
            let mut t = Type2::ntag216();
            t.memory[16..20].fill(0);
            t.memory[16..16 + head.len()].copy_from_slice(head);
            assert!(read(&mut t, &Protocol::Type2).unwrap().writable, "{head:?}");
            for n in [40, 400, 0] {
                assert_eq!(write(&mut t, &Protocol::Type2, &message(n)).unwrap().message, message(n), "{head:?}");
            }
        }
    }

    #[test]
    fn locks_in_the_middle_are_left_alone() {
        // Lock bits at byte 32 (page 8), 16 of them, and four reserved bytes at 40.
        let mut t = Type2::ntag216();
        t.memory[16..29].copy_from_slice(&[1, 3, 0x20, 16, 0x34, 2, 3, 0x28, 4, 0x34, 3, 0, 0xfe]);
        t.memory[32..34].copy_from_slice(&[0xaa, 0xbb]);
        t.memory[40..44].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(write(&mut t, &Protocol::Type2, &message(60)).unwrap().message, message(60));
        assert_eq!((&t.memory[32..34], &t.memory[40..44]), (&[0xaa, 0xbb][..], &[1, 2, 3, 4][..]));
    }

    #[test]
    fn a_locked_tag_is_read_only_for_good() {
        for version in [Some(0x0f), None] {
            let mut t = Type2::ntag213();
            t.version = version;
            write(&mut t, &Protocol::Type2, &message(9)).unwrap();
            let f = lock(&mut t, &Protocol::Type2).unwrap();
            assert_eq!((f.writable, f.lockable, f.message), (false, false, message(9)));
            assert_eq!(t.memory[160..163] == [0xff; 3], version.is_some());
            t.asleep = false;
            assert_eq!(write(&mut t, &Protocol::Type2, &message(1)), Err(Trouble::Refused));
            assert_eq!(lock(&mut t, &Protocol::Type2), Err(Trouble::Unable));
        }
    }

    #[test]
    fn a_smart_card_with_a_message() {
        let mut t = Type4 { file: vec![0; 400], open: None, read_only: false };
        for n in [0, 1, 300, 398] {
            assert_eq!(write(&mut t, &Protocol::IsoDep, &message(n)).unwrap().message, message(n));
        }
        assert_eq!(write(&mut t, &Protocol::IsoDep, &message(399)), Err(Trouble::TooLong));
        t.read_only = true;
        assert_eq!(write(&mut t, &Protocol::IsoDep, &message(1)), Err(Trouble::Refused));
        t.file[0] = 0xff;
        t.read_only = false;
        let f = read(&mut t, &Protocol::IsoDep).unwrap();
        assert!(f.broken && f.message.is_empty());
        assert_eq!(write(&mut t, &Protocol::IsoDep, &message(5)).unwrap().message, message(5));
    }

    #[test]
    fn a_tag_of_the_far_kind() {
        let mut t = Type5 { memory: [&[0xe1, 0x40, 0x0e, 1, 3, 0, 0xfe, 0][..], &[0; 120]].concat() };
        for n in [0, 5, 110] {
            assert_eq!(write(&mut t, &Protocol::Type5, &message(n)).unwrap().message, message(n));
        }
        t.memory[0] = 0;
        assert_eq!(read(&mut t, &Protocol::Type5).unwrap(), Found::card());
    }

    #[test]
    fn a_bank_card_is_a_card() {
        assert_eq!(read(&mut Bank, &Protocol::IsoDep).unwrap(), Found::card());
        assert_eq!(write(&mut Bank, &Protocol::IsoDep, &[1]), Err(Trouble::Unable));
        assert_eq!(lock(&mut Bank, &Protocol::IsoDep), Err(Trouble::Unable));
    }

    #[test]
    fn rubbish_on_a_tag_is_survived() {
        let mut x = 0x9e37_79b9_u32;
        for _ in 0..3000 {
            let mut t = Type2::ntag216();
            for b in &mut t.memory[14..80] {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                *b = if x & 0x300 == 0 { (x % 4) as u8 } else { x as u8 };
            }
            t.memory[15] = 0;
            t.memory[10..12].fill(0);
            let _ = read(&mut t, &Protocol::Type2);
            t.asleep = false;
            let _ = write(&mut t, &Protocol::Type2, &message((x % 90) as usize));
        }
    }
}
