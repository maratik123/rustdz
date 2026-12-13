//! Shared low-level helpers: little-endian reads, common-bytes counting,
//! match counting and highest-set-bit.

/// Little-endian read; short/missing data reads as zero (mirrors the
/// scaffold in `hash_table.rs`).
pub(crate) fn read_le16(data: &[u8], index: usize) -> u16 {
    let bytes = data.get(index..index + 2).unwrap_or(&[0, 0]);
    u16::from_le_bytes([bytes[0], bytes[1]])
}

pub(crate) fn read_le32(data: &[u8], index: usize) -> u32 {
    let bytes = data.get(index..index + 4).unwrap_or(&[0, 0, 0, 0]);
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub(crate) fn read_le64(data: &[u8], index: usize) -> u64 {
    let bytes = data.get(index..index + 8).unwrap_or(&[0; 8]);
    let mut arr = [0u8; 8];
    arr.copy_from_slice(bytes);
    u64::from_le_bytes(arr)
}

/// Number of leading bytes common to the first 8 bytes at `match_pos`/`ins`.
/// Mirrors C `ZSTD_NbCommonBytes` on little-endian 64-bit reads:
/// `trailing_zeros64 >> 3`.
pub(crate) const fn nb_common_bytes(diff: u64) -> usize {
    (diff.trailing_zeros() >> 3) as usize
}

/// Mirrors C `ZSTD_count` (64-bit fast path, 32/16/byte tail). `p_in_limit` is
/// `iLimit` (or `iend` for the repcode paths).
pub(crate) fn count_match(data: &[u8], ins: usize, match_pos: usize, p_in_limit: usize) -> usize {
    let p_start = ins;
    let p_loop_limit = p_in_limit.saturating_sub(size_of::<usize>() - 1);
    let mut ins = ins;
    let mut mpos = match_pos;
    if ins < p_loop_limit {
        let diff = read_le64(data, mpos) ^ read_le64(data, ins);
        if diff != 0 {
            return nb_common_bytes(diff);
        }
        ins += 8;
        mpos += 8;
        while ins < p_loop_limit {
            let diff = read_le64(data, mpos) ^ read_le64(data, ins);
            if diff == 0 {
                ins += 8;
                mpos += 8;
                continue;
            }
            ins += nb_common_bytes(diff);
            return ins - p_start;
        }
    }
    if ins < p_in_limit.saturating_sub(3) && read_le32(data, mpos) == read_le32(data, ins) {
        ins += 4;
        mpos += 4;
    }
    if ins < p_in_limit.saturating_sub(1) && read_le16(data, mpos) == read_le16(data, ins) {
        ins += 2;
        mpos += 2;
    }
    if ins < p_in_limit && data.get(mpos) == data.get(ins) && data.get(mpos).is_some() {
        ins += 1;
    }
    ins - p_start
}

/// Number of bytes of match at `ins` starting at `match_pos`, capped at `iend`.
/// Equivalent to the C `ZSTD_count` (byte loops; same accounting).
pub(crate) const fn count_match_simple(
    data: &[u8],
    ins: usize,
    match_pos: usize,
    iend: usize,
) -> usize {
    let mut n = 0usize;
    while ins + n < iend && match_pos + n < data.len() && data[ins + n] == data[match_pos + n] {
        n += 1;
    }
    n
}

/// Highest set bit position (C: `ZSTD_highbit32`; 0 for value 0).
pub(crate) const fn highbit32(val: u32) -> u32 {
    if val == 0 { 0 } else { val.ilog2() }
}
