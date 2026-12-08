//! SHA-512 crypt (`$6$salt$hash`, Ulrich Drepper's specification, as glibc `crypt(3)`): the
//! password hash in `/etc/shadow`, made here instead of calling an external `mkpasswd`.

use sha2::{Digest, Sha512};

const B64: &[u8] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ROUNDS: usize = 5000;

fn b64_from_24bit(out: &mut String, b2: u8, b1: u8, b0: u8, n: usize) {
    let mut w = ((b2 as u32) << 16) | ((b1 as u32) << 8) | b0 as u32;
    for _ in 0..n {
        out.push(B64[(w & 0x3f) as usize] as char);
        w >>= 6;
    }
}

/// `$6$<salt>$<hash>` for `password` with the given salt (up to 16 characters are used).
pub fn sha512_crypt(password: &[u8], salt: &str) -> String {
    let salt = &salt.as_bytes()[..salt.len().min(16)];
    // Digest B: password, salt, password.
    let b = Sha512::new().chain_update(password).chain_update(salt).chain_update(password).finalize();
    // Digest A.
    let mut a = Sha512::new();
    a.update(password);
    a.update(salt);
    let mut n = password.len();
    while n > 64 {
        a.update(b);
        n -= 64;
    }
    a.update(&b[..n]);
    let mut n = password.len();
    while n > 0 {
        if n & 1 == 1 {
            a.update(b);
        } else {
            a.update(password);
        }
        n >>= 1;
    }
    let a = a.finalize();
    // Digest DP → P sequence.
    let mut dp = Sha512::new();
    for _ in 0..password.len() {
        dp.update(password);
    }
    let dp = dp.finalize();
    let p: Vec<u8> = dp.iter().cycle().take(password.len()).copied().collect();
    // Digest DS → S sequence.
    let mut ds = Sha512::new();
    for _ in 0..(16 + a[0] as usize) {
        ds.update(salt);
    }
    let ds = ds.finalize();
    let s: Vec<u8> = ds.iter().cycle().take(salt.len()).copied().collect();
    // 5000 rounds.
    let mut c = a.to_vec();
    for i in 0..ROUNDS {
        let mut h = Sha512::new();
        if i & 1 == 1 {
            h.update(&p);
        } else {
            h.update(&c);
        }
        if i % 3 != 0 {
            h.update(&s);
        }
        if i % 7 != 0 {
            h.update(&p);
        }
        if i & 1 == 1 {
            h.update(&c);
        } else {
            h.update(&p);
        }
        c = h.finalize().to_vec();
    }
    let mut out = format!("$6${}$", String::from_utf8_lossy(salt));
    const ORDER: [(usize, usize, usize); 21] = [
        (0, 21, 42), (22, 43, 1), (44, 2, 23), (3, 24, 45), (25, 46, 4), (47, 5, 26), (6, 27, 48),
        (28, 49, 7), (50, 8, 29), (9, 30, 51), (31, 52, 10), (53, 11, 32), (12, 33, 54),
        (34, 55, 13), (56, 14, 35), (15, 36, 57), (37, 58, 16), (59, 17, 38), (18, 39, 60),
        (40, 61, 19), (62, 20, 41),
    ];
    for (x, y, z) in ORDER {
        b64_from_24bit(&mut out, c[x], c[y], c[z], 4);
    }
    b64_from_24bit(&mut out, 0, 0, c[63], 2);
    out
}

/// A random 16-character salt from the kernel's random source.
pub fn random_salt() -> Option<String> {
    let mut buf = [0u8; 16];
    // SAFETY: getrandom fills our buffer.
    let n = unsafe { libc::getrandom(buf.as_mut_ptr().cast(), buf.len(), 0) };
    (n == 16).then(|| buf.iter().map(|b| B64[(*b & 0x3f) as usize] as char).collect())
}

/// `/etc/shadow` hash for a password (`None` for an empty password).
pub fn hash_password(password: &str) -> Option<String> {
    if password.is_empty() {
        return None;
    }
    Some(sha512_crypt(password.as_bytes(), &random_salt()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specification_vectors() {
        assert_eq!(
            sha512_crypt(b"Hello world!", "saltstring"),
            "$6$saltstring$svn8UoSVapNtMuq1ukKS4tPQd8iKwSMHWjl/O817G3uBnIFNjnQJuesI68u4OTLiBFdcbYEdFCoEOfaS35inz1"
        );
        assert_eq!(
            sha512_crypt(b"we have a short salt string but not a short password", "short"),
            "$6$short$qmfj2meTBr5G2EAGIJ4vjX7RpefsD4JzpEyTAeEUJdzdxlBS6pe8gdMHm5zFftaFSj/2p2bjBwyVS9ZhWpLZt."
        );
        // Longer than one SHA-512 block, non-ASCII (checked against `openssl passwd -6`).
        assert_eq!(
            sha512_crypt("a password that is clearly longer than sixty-four bytes, Привет мир! 1234567890".as_bytes(), "LongSaltString16"),
            "$6$LongSaltString16$W2zOK/0ZqXfq/6r8KJBKjOLlOYMKgf9Q/jyP0WWcHv6vEToSYmswkq2e0IgS.ze/i1ML6acnrAsldijqbb.IF/"
        );
        let h = hash_password("test1234").unwrap();
        assert!(h.starts_with("$6$") && h.len() > 100);
        assert_eq!(h, sha512_crypt(b"test1234", &h[3..19]));
        assert!(hash_password("").is_none());
    }
}
