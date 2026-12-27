use crate::common::{read_le32, read_le64};
pub(crate) use crate::compress::consts::HASH_READ_SIZE;
use crate::compress::hash_table::hash_value_from_le;
use crate::compress::params::MinMatch;

pub(crate) fn hash_long(data: &[u8], hlog: u8) -> usize {
    hash_value_from_le(read_le64(data, 0), 0, MinMatch::MinMatch8, hlog) as usize
}

pub(crate) fn hash_small(data: &[u8], hlog: u8, mls: MinMatch) -> usize {
    match mls {
        MinMatch::MinMatch3 | MinMatch::MinMatch4 => {
            hash_value_from_le(0, read_le32(data, 0), mls, hlog) as usize
        }
        _ => hash_value_from_le(read_le64(data, 0), 0, mls, hlog) as usize,
    }
}

/// Tagged dict-table lookup (C `ZSTD_SHORT_CACHE_TAG_BITS`): bucket is the
/// top `hlog` bits of the `hlog + 8` hash, tag is its low 8 bits. Returns 0
/// when the stored tag does not match, mirroring `dictTagsMatch*` checks.
pub(crate) fn dict_long_lookup(table: &[u32], u64_le: u64, dict_hlog: u8) -> usize {
    let full = hash_value_from_le(u64_le, 0, MinMatch::MinMatch8, dict_hlog + 8) as usize;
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
    let full = hash_value_from_le(u64_le, u32_le, mls, dict_hlog + 8) as usize;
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
