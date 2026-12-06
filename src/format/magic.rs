//! Zstandard frame magic bytes.

use std::io;

/// Zstandard magic number (little-endian).
pub const MAGIC: u32 = 0xFD2F_B528;

/// Returns the 4 magic bytes.
#[must_use]
pub fn magic_bytes() -> [u8; 4] {
    MAGIC.to_le_bytes()
}

/// Checks that `bytes` begins with the magic bytes.
///
/// # Errors
/// Returns an error if `bytes` is shorter than 4 bytes or does not start with the magic.
pub fn check_magic(bytes: &[u8]) -> Result<(), io::Error> {
    match bytes {
        &[b0, b1, b2, b3, ..] if [b0, b1, b2, b3] == MAGIC.to_le_bytes() => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid magic bytes",
        )),
    }
}

/// Appends the magic bytes to `out`.
pub fn write_magic(out: &mut Vec<u8>) {
    out.extend_from_slice(&MAGIC.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn magic_bytes_match_constant() {
        assert_eq!(magic_bytes(), MAGIC.to_le_bytes());
        assert_eq!(magic_bytes(), [0x28, 0xB5, 0x2F, 0xFD]);
    }

    #[test]
    fn check_magic_accepts_valid() {
        let mut buf = magic_bytes().to_vec();
        buf.extend_from_slice(&[0, 0, 0, 0]);
        assert!(check_magic(&buf).is_ok());
    }

    #[test]
    fn check_magic_rejects_bad() {
        assert_matches!(check_magic(&[0x00, 0x00, 0x00, 0x00]), Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid magic bytes");
        assert_matches!(check_magic(&[0x28, 0xB5]), Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid magic bytes");
        assert_matches!(check_magic(&[]), Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid magic bytes");
    }

    #[test]
    fn write_magic_appends_bytes() {
        let mut out = Vec::new();
        write_magic(&mut out);
        assert_eq!(out, MAGIC.to_le_bytes());
        let mut out2 = vec![1, 2];
        write_magic(&mut out2);
        assert_eq!(out2, [1, 2, 0x28, 0xB5, 0x2F, 0xFD]);
    }
}
