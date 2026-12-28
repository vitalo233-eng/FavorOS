//! File names as text. Names are bytes in Linux; those that are no text, and line breaks and the
//! like, are written as `%XX`, so that every name comes back exactly.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

pub fn encode(p: &Path) -> String {
    let mut out = String::new();
    for chunk in p.as_os_str().as_bytes().utf8_chunks() {
        for c in chunk.valid().chars() {
            if c == '%' || c.is_control() {
                let mut b = [0; 4];
                for b in c.encode_utf8(&mut b).bytes() {
                    out += &format!("%{b:02X}");
                }
            } else {
                out.push(c);
            }
        }
        for b in chunk.invalid() {
            out += &format!("%{b:02X}");
        }
    }
    out
}

pub fn decode(s: &str) -> Option<PathBuf> {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    (!out.contains(&0)).then(|| PathBuf::from(OsStr::from_bytes(&out)))
}

/// A path inside a folder: no `..`, not absolute. Empty means the folder itself.
pub fn inside(s: &str) -> Option<PathBuf> {
    let p = decode(s)?;
    p.components().all(|c| matches!(c, Component::Normal(_))).then_some(p)
}

pub mod one {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(p: &Option<std::path::PathBuf>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&p.as_deref().map(super::encode).unwrap_or_default())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<std::path::PathBuf>, D::Error> {
        Ok(super::decode(&String::deserialize(d)?).filter(|p| p.is_absolute()))
    }
}

pub mod many {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(p: &[std::path::PathBuf], s: S) -> Result<S::Ok, S::Error> {
        p.iter().map(|p| super::encode(p)).collect::<Vec<_>>().serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<std::path::PathBuf>, D::Error> {
        Ok(Vec::<String>::deserialize(d)?.iter().filter_map(|s| super::decode(s)).filter(|p| p.is_absolute()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_comes_back() {
        for n in [&b"a b/\"c\" 'd'"[..], b"line\nbreak", b"100%", b"\xff\xfe name \xd0", "имя.txt".as_bytes(), b""] {
            let p = PathBuf::from(OsStr::from_bytes(n));
            let e = encode(&p);
            assert!(!e.contains('\n'));
            assert_eq!(decode(&e).unwrap(), p);
        }
        assert_eq!(encode(Path::new("имя")), "имя");
    }

    #[test]
    fn a_way_out_of_the_folder_is_refused() {
        for bad in ["../x", "a/../../b", "/etc/passwd", "%2E%2E/x", "%2Fetc", "a%00b", "%zz", "%"] {
            assert_eq!(inside(bad), None, "{bad}");
        }
        assert_eq!(inside("a/b").unwrap(), Path::new("a/b"));
    }
}
