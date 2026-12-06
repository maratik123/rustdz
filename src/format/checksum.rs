//! Frame checksum handling (optional 4-byte field at the end of the frame).

use std::io;

/// Returns whether the checksum flag is set in the frame header descriptor.
#[must_use]
pub fn checksum_flag(descriptor: u8) -> bool {
    (descriptor >> 4) & 1 == 1
}

/// Parses the 4-byte checksum from `bytes`.
///
/// # Errors
/// Returns an error if `bytes` is shorter than 4 bytes.
pub fn parse_checksum(bytes: &[u8]) -> Result<u32, io::Error> {
    if bytes.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid checksum",
        ));
    }
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Appends the checksum bytes to `out`.
pub fn write_checksum(checksum: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&checksum.to_le_bytes());
}

/// Computes the frame checksum for `data` (XXH32, seed 0).
#[must_use]
pub fn checksum(data: &[u8]) -> u32 {
    xxh32(data, 0)
}

/// Verifies that `data` matches the expected checksum.
///
/// # Errors
/// Returns an error if the checksum does not match.
pub fn verify_checksum(data: &[u8], expected: u32) -> Result<(), io::Error> {
    if checksum(data) == expected {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "checksum mismatch",
        ))
    }
}

const PRIME32_1: u32 = 0x9E37_79B1;
const PRIME32_2: u32 = 0x85EB_CA77;
const PRIME32_3: u32 = 0xC2B2_AE3D;
const PRIME32_4: u32 = 0x27D4_EB2F;
const PRIME32_5: u32 = 0x1656_67B1;

fn xxh32_round(acc: u32, input: u32) -> u32 {
    acc.wrapping_add(input.wrapping_mul(PRIME32_2))
        .rotate_left(13)
        .wrapping_mul(PRIME32_1)
}

fn xxh32_avalanche(mut hash: u32) -> u32 {
    hash ^= hash >> 15;
    hash = hash.wrapping_mul(PRIME32_2);
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(PRIME32_3);
    hash ^= hash >> 16;
    hash
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn xxh32_finalize(mut hash: u32, remaining: &[u8]) -> u32 {
    let mut remaining = remaining;
    while remaining.len() >= 4 {
        hash = hash.wrapping_add(read_u32(&remaining[0..4]).wrapping_mul(PRIME32_3));
        hash = hash.rotate_left(17).wrapping_mul(PRIME32_4);
        remaining = &remaining[4..];
    }
    for &b in remaining {
        hash = hash.wrapping_add(u32::from(b).wrapping_mul(PRIME32_5));
        hash = hash.rotate_left(11).wrapping_mul(PRIME32_1);
    }
    xxh32_avalanche(hash)
}

fn xxh32(data: &[u8], seed: u32) -> u32 {
    let mut remaining = data;
    let mut h32 = if remaining.len() >= 16 {
        let mut v1 = seed.wrapping_add(PRIME32_1).wrapping_add(PRIME32_2);
        let mut v2 = seed.wrapping_add(PRIME32_2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(PRIME32_1);
        while remaining.len() > 15 {
            v1 = xxh32_round(v1, read_u32(&remaining[0..4]));
            v2 = xxh32_round(v2, read_u32(&remaining[4..8]));
            v3 = xxh32_round(v3, read_u32(&remaining[8..12]));
            v4 = xxh32_round(v4, read_u32(&remaining[12..16]));
            remaining = &remaining[16..];
        }
        v1.rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18))
    } else {
        seed.wrapping_add(PRIME32_5)
    };
    h32 = h32.wrapping_add(u32::try_from(data.len()).unwrap_or(u32::MAX));
    xxh32_finalize(h32, remaining)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_bit() {
        assert!(checksum_flag(0x10));
        assert!(!checksum_flag(0x00));
        assert!(checksum_flag(0x10 | 0x20 | 0xC0));
        assert!(!checksum_flag(0x0F | 0x20 | 0xC0));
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
        assert!(parse_checksum(&[0, 0, 0]).is_err());
        assert!(parse_checksum(&[]).is_err());
    }

    #[test]
    fn write_checksum_appends() {
        let mut out = Vec::new();
        write_checksum(0xFD2F_B528, &mut out);
        assert_eq!(out, [0x28, 0xB5, 0x2F, 0xFD]);
    }

    #[test]
    fn checksum_known_vectors() {
        assert_eq!(checksum(b""), 0x02cc_5d05);
        assert_eq!(checksum(b"hello"), 0xfb00_77f9);
        assert_eq!(
            checksum(b"The quick brown fox jumps over the lazy dog"),
            0xe85e_a4de
        );
        assert_eq!(checksum(b"a"), 0x550d_7456);
        assert_eq!(
            checksum(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            0x3ac2_9e22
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
        assert!(verify_checksum(data, checksum(data) ^ 1).is_err());
    }
}
