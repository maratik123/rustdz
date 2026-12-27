pub(crate) use crate::compress::consts::HASH_READ_SIZE;
use crate::compress::hash_table::{hash_long_from_le, hash_ptr, hash_small_from_le};
use crate::compress::params::MinMatch;

pub(crate) fn hash_long(data: &[u8], hlog: u8) -> usize {
    usize::try_from(hash_ptr(data, hlog, MinMatch::MinMatch8)).unwrap_or(0)
}

pub(crate) fn hash_small(data: &[u8], hlog: u8, mls: MinMatch) -> usize {
    usize::try_from(hash_ptr(data, hlog, mls)).unwrap_or(0)
}

/// Tagged dict-table lookup (C `ZSTD_SHORT_CACHE_TAG_BITS`): bucket is the
/// top `hlog` bits of the `hlog + 8` hash, tag is its low 8 bits. Returns 0
/// when the stored tag does not match, mirroring `dictTagsMatch*` checks.
pub(crate) fn dict_long_lookup(table: &[u32], u64_le: u64, dict_hlog: u8) -> usize {
    let full = hash_long_from_le(u64_le, dict_hlog + 8);
    let bucket = full >> 8;
    let entry = table
        .get(bucket & table.len().saturating_sub(1))
        .copied()
        .unwrap_or(0);
    if (entry as usize & 255) != (full & 255) {
        return 0;
    }
    (entry >> 8) as usize
}

pub(crate) fn dict_small_lookup(
    table: &[u32],
    u64_le: u64,
    u32_le: u32,
    mls: MinMatch,
    dict_hlog: u8,
) -> usize {
    let full = hash_small_from_le(u64_le, u32_le, mls, dict_hlog + 8);
    let bucket = full >> 8;
    let entry = table
        .get(bucket & table.len().saturating_sub(1))
        .copied()
        .unwrap_or(0);
    if (entry as usize & 255) != (full & 255) {
        return 0;
    }
    (entry >> 8) as usize
}

/// Native-endian fixed-width reads: identical to `common::read_ne32` /
/// `read_ne64` (0 on out-of-bounds), inlined. Hot-path positions are always
/// within `data`, but keep the bounds check instead of direct indexing so a
/// raw table with an out-of-range index can't panic.
pub(crate) fn ne32(data: &[u8], index: usize) -> u32 {
    data.get(index..)
        .and_then(|s| s.first_chunk::<4>())
        .map_or(0, |bytes| u32::from_ne_bytes(*bytes))
}

pub(crate) fn ne64(data: &[u8], index: usize) -> u64 {
    data.get(index..)
        .and_then(|s| s.first_chunk::<8>())
        .map_or(0, |bytes| u64::from_ne_bytes(*bytes))
}
