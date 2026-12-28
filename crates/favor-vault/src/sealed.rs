//! Any bytes under a password, in the same kind of file as the vault but with its own mark:
//! what `favor-sync` carries between devices.

use crate::store::{Key, ROUNDS};
use crate::VaultError;
use zeroize::Zeroizing;

pub fn seal(mark: &[u8; 8], password: &str, plain: &[u8]) -> Result<Vec<u8>, VaultError> {
    Key::new(password, ROUNDS)?.seal_bytes(mark, Zeroizing::new(plain.to_vec()))
}

/// `Damaged` when it is another kind of file, `WrongPassword` also when it was changed on the way.
pub fn open(mark: &[u8; 8], password: &str, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    Key::for_blob(mark, password, blob)?.open_bytes(mark, blob)
}

/// Whether it looks like such a file, told without a password.
pub fn is_sealed(mark: &[u8; 8], blob: &[u8]) -> Result<(), VaultError> {
    crate::store::check_header(mark, blob)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_password_and_the_mark_open_it() {
        let b = seal(b"FAVTEST1", "pw", b"hello").unwrap();
        assert_eq!(&**open(b"FAVTEST1", "pw", &b).unwrap(), b"hello");
        assert!(matches!(open(b"FAVTEST1", "no", &b), Err(VaultError::WrongPassword)));
        assert!(matches!(open(b"FAVOTHER", "pw", &b), Err(VaultError::Damaged)));
        for i in [9, 20, 50, b.len() - 1] {
            let mut bad = b.clone();
            bad[i] ^= 1;
            assert!(open(b"FAVTEST1", "pw", &bad).is_err());
        }
        assert!(open(b"FAVTEST1", "pw", &b[..40]).is_err());
        assert!(!b.windows(5).any(|w| w == b"hello"));
    }
}
