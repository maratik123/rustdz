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

/// Computes the frame checksum for `data` (XXH64, low 32 bits).
#[must_use]
pub fn checksum(data: &[u8]) -> u32 {
    let h = xxh64(data, 0);
    let bytes = h.to_le_bytes();
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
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

const XXH64_PRIME1: u64 = 0x9E37_79B1_85EB_CA87;
const XXH64_PRIME2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const XXH64_PRIME3: u64 = 0x1656_67B1_9E37_79F9;
const XXH64_PRIME4: u64 = 0x85EB_CA77_C2B2_AE63;
const XXH64_PRIME5: u64 = 0x27D4_EB2F_1656_67C5;

fn xxh64_round(acc: u64, input: u64) -> u64 {
    let acc = acc.wrapping_add(input.wrapping_mul(XXH64_PRIME2));
    acc.rotate_left(31).wrapping_mul(XXH64_PRIME1)
}

fn xxh64_merge(h: u64, v: u64) -> u64 {
    (h ^ xxh64_round(0, v))
        .wrapping_mul(XXH64_PRIME1)
        .wrapping_add(XXH64_PRIME4)
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

fn xxh64_process_chunks(data: &[u8], seed: u64) -> u64 {
    let mut v1 = seed.wrapping_add(XXH64_PRIME1).wrapping_add(XXH64_PRIME2);
    let mut v2 = seed.wrapping_add(XXH64_PRIME2);
    let mut v3 = seed;
    let mut v4 = seed.wrapping_sub(XXH64_PRIME1);
    let mut remaining = data;
    while remaining.len() >= 32 {
        v1 = xxh64_round(v1, read_u64(&remaining[0..8]));
        v2 = xxh64_round(v2, read_u64(&remaining[8..16]));
        v3 = xxh64_round(v3, read_u64(&remaining[16..24]));
        v4 = xxh64_round(v4, read_u64(&remaining[24..32]));
        remaining = &remaining[32..];
    }
    let mut h = v1
        .rotate_left(1)
        .wrapping_add(v2.rotate_left(7))
        .wrapping_add(v3.rotate_left(12))
        .wrapping_add(v4.rotate_left(18));
    h = xxh64_merge(h, v1);
    h = xxh64_merge(h, v2);
    h = xxh64_merge(h, v3);
    h = xxh64_merge(h, v4);
    h
}

fn xxh64_tail(remaining: &[u8], mut h: u64) -> u64 {
    let mut remaining = remaining;
    while remaining.len() >= 8 {
        let k = xxh64_round(0, read_u64(&remaining[0..8]));
        h ^= k;
        h = h
            .rotate_left(27)
            .wrapping_mul(XXH64_PRIME1)
            .wrapping_add(XXH64_PRIME4);
        remaining = &remaining[8..];
    }
    if remaining.len() >= 4 {
        h ^= u64::from(u32::from_le_bytes([
            remaining[0],
            remaining[1],
            remaining[2],
            remaining[3],
        ]))
        .wrapping_mul(XXH64_PRIME1);
        h = h
            .rotate_left(23)
            .wrapping_mul(XXH64_PRIME2)
            .wrapping_add(XXH64_PRIME3);
        remaining = &remaining[4..];
    }
    for &b in remaining {
        h ^= u64::from(b).wrapping_mul(XXH64_PRIME5);
        h = h.rotate_left(11).wrapping_mul(XXH64_PRIME1);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(XXH64_PRIME2);
    h ^= h >> 29;
    h = h.wrapping_mul(XXH64_PRIME3);
    h ^= h >> 32;
    h
}

fn xxh64(data: &[u8], seed: u64) -> u64 {
    let mut remaining = data;
    let h = if remaining.len() >= 32 {
        let h = xxh64_process_chunks(remaining, seed);
        remaining = &remaining[(remaining.len() / 32) * 32..];
        h
    } else {
        seed.wrapping_add(XXH64_PRIME5)
    };
    let h = h.wrapping_add(data.len() as u64);
    xxh64_tail(remaining, h)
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
        assert_eq!(checksum(b""), 0x51d8_e999);
        assert_eq!(checksum(b"hello"), 0x889f_6da3);
        assert_eq!(
            checksum(b"The quick brown fox jumps over the lazy dog"),
            0x1fda_71bc
        );
        assert_eq!(checksum(b"a"), 0xa98c_6e5b);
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
