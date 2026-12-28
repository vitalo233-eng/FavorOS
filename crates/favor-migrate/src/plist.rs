//! Apple's binary property lists, as far as bookmarks need them.

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Text(String),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
    /// Numbers, dates, data.
    Other,
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn list(&self) -> &[Value] {
        match self {
            Value::List(l) => l,
            _ => &[],
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    offsets: Vec<usize>,
    ref_size: usize,
    /// A damaged file may point into itself: the whole has a limit.
    left: u32,
}

fn number(b: &[u8]) -> usize {
    b.iter().fold(0usize, |n, x| (n << 8) | usize::from(*x))
}

pub fn read(data: &[u8]) -> Option<Value> {
    if !data.starts_with(b"bplist00") {
        return None;
    }
    let end = data.get(data.len().checked_sub(32)?..)?;
    let (offset_size, ref_size) = (usize::from(end[6]), usize::from(end[7]));
    let (count, top, table) = (number(&end[8..16]), number(&end[16..24]), number(&end[24..32]));
    if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) || count > data.len() {
        return None;
    }
    let all = data.get(table..table.checked_add(count.checked_mul(offset_size)?)?)?;
    let offsets = all.chunks(offset_size).map(number).collect();
    Reader { data, offsets, ref_size, left: 5_000_000 }.value(top, 0)
}

impl Reader<'_> {
    fn part(&self, at: usize, len: usize) -> Option<&[u8]> {
        self.data.get(at..at.checked_add(len)?)
    }

    /// How long it is and where it begins.
    fn length(&self, at: usize) -> Option<(usize, usize)> {
        let low = usize::from(self.data.get(at)? & 15);
        if low < 15 {
            return Some((low, at + 1));
        }
        let size = 1usize << (self.data.get(at + 1)? & 15).min(3);
        Some((number(self.part(at + 2, size)?), at + 2 + size))
    }

    fn refs(&self, at: usize, n: usize) -> Option<Vec<usize>> {
        Some(self.part(at, n.checked_mul(self.ref_size)?)?.chunks(self.ref_size).map(number).collect())
    }

    fn value(&mut self, index: usize, depth: u32) -> Option<Value> {
        self.left = self.left.checked_sub(1)?;
        if depth > 100 {
            return None;
        }
        let at = *self.offsets.get(index)?;
        let kind = self.data.get(at)? >> 4;
        if !matches!(kind, 5 | 6 | 0xA | 0xD) {
            return Some(Value::Other);
        }
        let (n, from) = self.length(at)?;
        Some(match kind {
            5 => Value::Text(String::from_utf8_lossy(self.part(from, n)?).into_owned()),
            6 => {
                let units: Vec<u16> = self.part(from, n.checked_mul(2)?)?.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                Value::Text(String::from_utf16_lossy(&units))
            }
            0xA => Value::List(self.refs(from, n)?.into_iter().map(|r| self.value(r, depth + 1)).collect::<Option<_>>()?),
            _ => {
                let all = self.refs(from, n.checked_mul(2)?)?;
                let (keys, values) = all.split_at(n);
                let mut map = Vec::with_capacity(n);
                for (k, v) in keys.iter().zip(values) {
                    if let Value::Text(k) = self.value(*k, depth + 1)? {
                        map.push((k, self.value(*v, depth + 1)?));
                    }
                }
                Value::Map(map)
            }
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Writes one, for tests: one byte for a number of an object, two for an offset.
    pub fn write(v: &Value) -> Vec<u8> {
        fn head(kind: u8, n: usize) -> Vec<u8> {
            if n < 15 {
                vec![kind << 4 | n as u8]
            } else {
                vec![kind << 4 | 15, 0x11, (n >> 8) as u8, n as u8]
            }
        }
        fn put(v: &Value, all: &mut Vec<Vec<u8>>) -> u8 {
            let bytes = match v {
                Value::Text(t) if t.is_ascii() => [head(5, t.len()), t.as_bytes().to_vec()].concat(),
                Value::Text(t) => {
                    let u: Vec<u16> = t.encode_utf16().collect();
                    [head(6, u.len()), u.iter().flat_map(|c| c.to_be_bytes()).collect()].concat()
                }
                Value::List(l) => {
                    let refs: Vec<u8> = l.iter().map(|x| put(x, all)).collect();
                    [head(0xA, l.len()), refs].concat()
                }
                Value::Map(m) => {
                    let keys: Vec<u8> = m.iter().map(|(k, _)| put(&Value::Text(k.clone()), all)).collect();
                    let values: Vec<u8> = m.iter().map(|(_, x)| put(x, all)).collect();
                    [head(0xD, m.len()), keys, values].concat()
                }
                Value::Other => vec![0x09],
            };
            all.push(bytes);
            u8::try_from(all.len() - 1).unwrap()
        }
        let mut all = Vec::new();
        let top = put(v, &mut all);
        let mut out = b"bplist00".to_vec();
        let mut table = Vec::new();
        for o in &all {
            table.extend((out.len() as u16).to_be_bytes());
            out.extend(o);
        }
        let at = out.len() as u64;
        out.extend(table);
        out.extend([0, 0, 0, 0, 0, 0, 2, 1]);
        for n in [all.len() as u64, u64::from(top), at] {
            out.extend(n.to_be_bytes());
        }
        out
    }

    pub fn text(t: &str) -> Value {
        Value::Text(t.into())
    }

    pub fn map(m: &[(&str, Value)]) -> Value {
        Value::Map(m.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
    }

    #[test]
    fn what_was_written_is_read() {
        let v = map(&[("a", text("Привет, мир")), ("long", text(&"x".repeat(400))), ("l", Value::List(vec![Value::Other, text("b")]))]);
        assert_eq!(read(&write(&v)), Some(v));
    }

    #[test]
    fn damaged_files_are_refused() {
        let good = write(&map(&[("a", Value::List(vec![text("b"); 3]))]));
        for n in 0..good.len() {
            read(&good[..n]);
            for b in [0u8, 0x5F, 0xAF, 0xDF, 0xFF] {
                let mut bad = good.clone();
                bad[n] = b;
                read(&bad);
            }
        }
        assert_eq!(read(b"<?xml"), None);
    }
}
