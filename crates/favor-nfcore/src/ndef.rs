//! NDEF: the records a tag carries (NFC Forum, NFC Data Exchange Format 1.0). Everything here
//! comes from strangers: lengths are checked before anything is taken.

/// More than any tag holds; a tag that claims more is not believed.
pub const MAX_MESSAGE: usize = 32 * 1024;
const MAX_RECORDS: usize = 64;

pub const EMPTY: u8 = 0;
pub const WELL_KNOWN: u8 = 1;
pub const MEDIA: u8 = 2;
pub const ABSOLUTE_URI: u8 = 3;
pub const EXTERNAL: u8 = 4;
const UNKNOWN: u8 = 5;
const UNCHANGED: u8 = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// What `kind` is written in: one of the constants above.
    pub format: u8,
    pub kind: Vec<u8>,
    pub id: Vec<u8>,
    pub payload: Vec<u8>,
}

impl Record {
    pub fn new(format: u8, kind: &[u8], payload: Vec<u8>) -> Self {
        Self { format, kind: kind.to_vec(), id: Vec::new(), payload }
    }
}

/// The message is broken: cut short, too long or against the rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Broken;

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Broken> {
        if n > self.0.len() {
            return Err(Broken);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    fn byte(&mut self) -> Result<u8, Broken> {
        Ok(self.take(1)?[0])
    }
}

/// The records of a message; an empty tag (one empty record or nothing) has none.
pub fn parse(message: &[u8]) -> Result<Vec<Record>, Broken> {
    if message.len() > MAX_MESSAGE {
        return Err(Broken);
    }
    let mut b = Bytes(message);
    let mut out: Vec<Record> = Vec::new();
    let mut chunked = false;
    let mut ended = message.is_empty();
    while !ended {
        let head = b.byte()?;
        let (begin, end, more, short, has_id) = (head & 0x80 != 0, head & 0x40 != 0, head & 0x20 != 0, head & 0x10 != 0, head & 0x08 != 0);
        if begin != (out.is_empty() && !chunked) || out.len() >= MAX_RECORDS {
            return Err(Broken);
        }
        let kind_len = usize::from(b.byte()?);
        let len = if short {
            usize::from(b.byte()?)
        } else {
            let l = b.take(4)?;
            u32::from_be_bytes([l[0], l[1], l[2], l[3]]) as usize
        };
        let id_len = if has_id { usize::from(b.byte()?) } else { 0 };
        let kind = b.take(kind_len)?.to_vec();
        let id = b.take(id_len)?.to_vec();
        let payload = b.take(len)?;
        let format = head & 7;
        if chunked {
            // The rest of a record cut in pieces.
            if format != UNCHANGED || kind_len != 0 || has_id {
                return Err(Broken);
            }
            out.last_mut().ok_or(Broken)?.payload.extend_from_slice(payload);
        } else {
            match format {
                EMPTY if kind_len + id_len + len != 0 => return Err(Broken),
                UNKNOWN if kind_len != 0 => return Err(Broken),
                UNCHANGED.. => return Err(Broken),
                _ => out.push(Record { format, kind, id, payload: payload.to_vec() }),
            }
        }
        if more && end {
            return Err(Broken);
        }
        chunked = more;
        ended = end;
    }
    out.retain(|r| r.format != EMPTY);
    Ok(out)
}

/// The message with these records; none: the message of an empty tag.
pub fn build(records: &[Record]) -> Vec<u8> {
    if records.is_empty() {
        return vec![0xd0, 0, 0];
    }
    let mut out = Vec::new();
    for (i, r) in records.iter().enumerate() {
        let (kind, id) = (&r.kind[..r.kind.len().min(255)], &r.id[..r.id.len().min(255)]);
        let short = r.payload.len() < 256;
        let mut head = r.format & 7;
        for (on, bit) in [(i == 0, 0x80), (i + 1 == records.len(), 0x40), (short, 0x10), (!id.is_empty(), 0x08)] {
            head |= if on { bit } else { 0 };
        }
        out.extend([head, kind.len() as u8]);
        if short {
            out.push(r.payload.len() as u8);
        } else {
            out.extend((r.payload.len() as u32).to_be_bytes());
        }
        if !id.is_empty() {
            out.push(id.len() as u8);
        }
        out.extend(kind);
        out.extend(id);
        out.extend(&r.payload);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_built_is_read_back() {
        let long = Record { id: b"x".to_vec(), ..Record::new(MEDIA, b"text/vcard", vec![7; 700]) };
        let all = vec![Record::new(WELL_KNOWN, b"U", b"\x04favoros.pp.ua".to_vec()), long, Record::new(EXTERNAL, b"a:b", vec![])];
        assert_eq!(parse(&build(&all)).unwrap(), all);
        assert_eq!(parse(&build(&[])).unwrap(), []);
        assert_eq!(parse(&[]).unwrap(), []);
    }

    #[test]
    fn a_record_in_pieces_is_put_together() {
        let m = [0xb1, 1, 2, b'T', 2, b'e', 0x36, 0, 1, b'n', 0x56, 0, 2, b'h', b'i'];
        assert_eq!(parse(&m).unwrap(), [Record::new(WELL_KNOWN, b"T", b"\x02enhi".to_vec())]);
    }

    #[test]
    fn a_lie_about_a_length_is_not_believed() {
        let good = build(&[Record::new(WELL_KNOWN, b"T", b"\x02enhi".to_vec()), Record::new(MEDIA, b"a/b", vec![1; 300])]);
        for n in 1..good.len() {
            assert_eq!(parse(&good[..n]), Err(Broken), "cut at {n}");
        }
        // Four gigabytes in a tag of ten bytes.
        assert_eq!(parse(&[0xc1, 1, 0xff, 0xff, 0xff, 0xff, b'T', 0]), Err(Broken));
        assert_eq!(parse(&[0xf1, 1, 1, b'T', 0]), Err(Broken), "a last record that goes on");
        assert_eq!(parse(&[0xd6, 0, 1, 0]), Err(Broken), "a piece without a beginning");
        assert_eq!(parse(&vec![0; MAX_MESSAGE + 1]), Err(Broken));
    }

    #[test]
    fn any_bytes_are_survived() {
        let mut x = 0x1234_5678_u32;
        for _ in 0..20_000 {
            let mut m = Vec::new();
            for _ in 0..(x % 40) {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                m.push(x as u8);
            }
            x = x.wrapping_add(1);
            if let Some(b) = m.first_mut() {
                *b |= 0x80;
            }
            let _ = parse(&m).map(|r| crate::content::read(&r));
        }
    }
}
