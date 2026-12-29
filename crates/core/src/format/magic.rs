//! Zstandard frame magic bytes.

use crate::error::Error;

#[cfg(test)]
use std::assert_matches;

/// 4 magic bytes.
pub const MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

/// Checks that `bytes` begins with the magic bytes.
///
/// # Errors
/// Returns an error if `bytes` is shorter than 4 bytes or does not start with the magic.
pub fn check_magic(bytes: &[u8]) -> Result<(), Error> {
    if bytes.starts_with(&MAGIC) {
        Ok(())
    } else {
        Err(Error::InvalidMagic)
    }
}

/// Appends the magic bytes to `out`.
pub fn write_magic(out: &mut Vec<u8>) {
    out.extend_from_slice(&MAGIC);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_bytes_match_constant() {
        assert_eq!(MAGIC, [0x28, 0xB5, 0x2F, 0xFD]);
    }

    #[test]
    fn check_magic_accepts_valid() {
        let mut buf = MAGIC.to_vec();
        buf.extend_from_slice(&[0, 0, 0, 0]);
        assert!(check_magic(&buf).is_ok());
    }

    #[test]
    fn check_magic_rejects_bad() {
        assert_matches!(
            check_magic(&[0x00, 0x00, 0x00, 0x00]),
            Err(Error::InvalidMagic)
        );
        assert_matches!(check_magic(&[0x28, 0xB5]), Err(Error::InvalidMagic));
        assert_matches!(check_magic(&[]), Err(Error::InvalidMagic));
    }

    #[test]
    fn write_magic_appends_bytes() {
        let mut out = Vec::new();
        write_magic(&mut out);
        assert_eq!(out, MAGIC);
        let mut out2 = vec![1, 2];
        write_magic(&mut out2);
        assert_eq!(out2, [1, 2, 0x28, 0xB5, 0x2F, 0xFD]);
    }
}
