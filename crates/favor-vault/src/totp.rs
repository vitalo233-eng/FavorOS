//! One-time codes (RFC 6238): a plain Base32 key or the `otpauth://` address behind a QR code.

use favor_config::tr;
use ring::hmac;
use zeroize::Zeroizing;

pub struct Totp {
    key: Zeroizing<Vec<u8>>,
    digits: u32,
    pub period: u64,
    alg: hmac::Algorithm,
}

fn base32(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(Vec::with_capacity(text.len()));
    let (mut bits, mut have) = (0u32, 0u8);
    for c in text.chars() {
        let v = match c.to_ascii_uppercase() {
            ' ' | '\t' | '-' | '=' => continue,
            c @ 'A'..='Z' => c as u32 - 'A' as u32,
            c @ '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return None,
        };
        bits = bits << 5 | v;
        have += 5;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    (!out.is_empty() && out.len() <= 1024).then_some(out)
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(b.get(i + 1)), hex(b.get(i + 2))) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Totp {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let bad = || tr!("Ключ для кодов не распознан: нужны буквы A–Z и цифры 2–7 или адрес otpauth://.", "The key for the codes is not recognised: letters A–Z and digits 2–7 are needed, or an otpauth:// address.", "Ключ для кодів не розпізнано: потрібні літери A–Z і цифри 2–7 або адреса otpauth://.");
        let mut t = Self { key: Zeroizing::default(), digits: 6, period: 30, alg: hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY };
        let scheme = "otpauth://";
        if !text.get(..scheme.len()).is_some_and(|s| s.eq_ignore_ascii_case(scheme)) {
            t.key = base32(text).ok_or_else(bad)?;
            return Ok(t);
        }
        let rest = &text[scheme.len()..];
        if !rest.get(..5).is_some_and(|k| k.eq_ignore_ascii_case("totp/")) {
            return Err(tr!("Поддерживаются только коды по времени (totp).", "Only codes by time (totp) are supported.", "Підтримуються лише коди за часом (totp)."));
        }
        let query = rest.split_once('?').map_or("", |(_, q)| q);
        for (k, v) in query.split('&').filter_map(|p| p.split_once('=')) {
            let v = Zeroizing::new(unescape(v));
            match k.to_ascii_lowercase().as_str() {
                "secret" => t.key = base32(&v).ok_or_else(bad)?,
                "digits" => t.digits = v.parse().ok().filter(|d| (6..=8).contains(d)).ok_or_else(bad)?,
                "period" => t.period = v.parse().ok().filter(|p| (5..=300).contains(p)).ok_or_else(bad)?,
                "algorithm" => {
                    t.alg = match v.to_ascii_uppercase().as_str() {
                        "SHA1" => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
                        "SHA256" => hmac::HMAC_SHA256,
                        "SHA512" => hmac::HMAC_SHA512,
                        _ => return Err(bad()),
                    }
                }
                _ => {}
            }
        }
        if t.key.is_empty() {
            return Err(bad());
        }
        Ok(t)
    }

    /// The code at this time and for how many seconds it stays.
    pub fn code(&self, unix: u64) -> (String, u64) {
        let tag = hmac::sign(&hmac::Key::new(self.alg, &self.key), &(unix / self.period).to_be_bytes());
        let mac = tag.as_ref();
        let at = (mac[mac.len() - 1] & 15) as usize;
        let n = u32::from_be_bytes([mac[at], mac[at + 1], mac[at + 2], mac[at + 3]]) & 0x7fff_ffff;
        let code = format!("{:0width$}", n % 10u32.pow(self.digits), width = self.digits as usize);
        (code, self.period - unix % self.period)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_of_the_standard() {
        // RFC 6238, appendix B.
        let sha1 = Totp::parse("otpauth://totp/A:b?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8").unwrap();
        assert_eq!(sha1.code(59), ("94287082".into(), 1));
        assert_eq!(sha1.code(20_000_000_000).0, "65353130");
        let key256 = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZA";
        let sha256 = Totp::parse(&format!("otpauth://totp/x?algorithm=SHA256&digits=8&secret={key256}%3D%3D%3D%3D")).unwrap();
        assert_eq!(sha256.code(59).0, "46119246");
        // Plain keys as sites show them.
        assert_eq!(Totp::parse("gezd gnbv gy3t qojq gezd gnbv gy3t qojq").unwrap().code(59).0, "287082");
    }

    #[test]
    fn nonsense_is_refused() {
        for bad in ["", "  ", "0189", "пароль", "otpauth://totp/x", "otpauth://hotp/x?secret=GEZDGNBV&counter=1", "otpauth://totp/x?secret=GEZDGNBV&period=0", "otpauth://totp/x?secret=GEZDGNBV&digits=99", "otpauth:/", "otpauth://é"] {
            assert!(Totp::parse(bad).is_err(), "{bad}");
        }
    }
}
