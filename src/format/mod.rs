//! Zstandard frame format helpers.

pub mod checksum;
pub mod content_size;
pub mod header;
pub mod magic;

/// Reads `N` little-endian bytes from `bytes`, returning the value and the rest.
/// Returns `None` if `bytes` is shorter than `N`.
pub(crate) fn read_fixed_le<const N: usize>(bytes: &[u8]) -> Option<(u64, &[u8])> {
    if bytes.len() < N {
        return None;
    }
    let (head, rest) = bytes.split_at(N);
    let mut v = 0u64;
    for (i, &b) in head.iter().enumerate() {
        v |= u64::from(b) << (8 * i);
    }
    Some((v, rest))
}
