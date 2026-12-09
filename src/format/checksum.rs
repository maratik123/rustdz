//! Frame checksum handling (optional 4-byte field at the end of the frame).

use crate::error::Error;

#[cfg(test)]
use std::assert_matches;
use xxhash_rust::xxh64::xxh64;

/// Returns whether the checksum flag is set in the frame header descriptor.
#[must_use]
pub const fn checksum_flag(descriptor: u8) -> bool {
    (descriptor >> 2) & 1 == 1
}

/// Parses the 4-byte checksum from `bytes`.
///
/// # Errors
/// Returns an error if `bytes` is shorter than 4 bytes.
pub const fn parse_checksum(bytes: &[u8]) -> Result<u32, Error> {
    match bytes {
        &[b0, b1, b2, b3, ..] => Ok(u32::from_le_bytes([b0, b1, b2, b3])),
        _ => Err(Error::InvalidChecksum),
    }
}

/// Appends the checksum bytes to `out`.
pub fn write_checksum(checksum: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&checksum.to_le_bytes());
}

/// Computes the frame checksum for `data` (XXH64, seed 0, truncated to 32 bits).
#[must_use]
pub fn checksum(data: &[u8]) -> u32 {
    u32::try_from(xxh64(data, 0) & 0xFFFF_FFFF).unwrap_or(0)
}

/// Verifies that `data` matches the expected checksum.
///
/// # Errors
/// Returns an error if the checksum does not match.
pub fn verify_checksum(data: &[u8], expected: u32) -> Result<(), Error> {
    if checksum(data) == expected {
        Ok(())
    } else {
        Err(Error::ChecksumMismatch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_bit() {
        assert!(checksum_flag(0x04));
        assert!(!checksum_flag(0x00));
        assert!(checksum_flag(0x04 | 0x20 | 0xC0));
        assert!(!checksum_flag(0x01 | 0x20 | 0xC0));
    }

    #[test]
    fn parse_checksum_bytes() {
        assert_eq!(
            parse_checksum(&[0x28, 0xB5, 0x2F, 0xFD]).unwrap(),
            0xFD2F_B528
        );
        assert_eq!(parse_checksum(&[0, 0, 0, 0]).unwrap(), 0);
    }

    #[test]
    fn parse_checksum_rejects_short() {
        assert_matches!(parse_checksum(&[0, 0, 0]), Err(Error::InvalidChecksum));
        assert_matches!(parse_checksum(&[]), Err(Error::InvalidChecksum));
    }

    #[test]
    fn write_checksum_appends() {
        let mut out = Vec::new();
        write_checksum(0xFD2F_B528, &mut out);
        assert_eq!(out, [0x28, 0xB5, 0x2F, 0xFD]);
    }

    #[test]
    fn checksum_known_vectors() {
        assert_eq!(checksum(b""), 0x51d8_e999);
        assert_eq!(checksum(b"hello"), 0x889f_6da3);
        assert_eq!(
            checksum(b"The quick brown fox jumps over the lazy dog"),
            0x1fda_71bc
        );
        assert_eq!(checksum(b"a"), 0xa98c_6e5b);
        assert_eq!(
            checksum(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            0x3ef6_4798
        );
    }

    #[test]
    fn verify_checksum_ok() {
        let data = b"hello";
        let c = checksum(data);
        assert!(verify_checksum(data, c).is_ok());
    }

    #[test]
    fn verify_checksum_mismatch() {
        let data = b"hello";
        assert_matches!(
            verify_checksum(data, checksum(data) ^ 1),
            Err(Error::ChecksumMismatch)
        );
    }
}
