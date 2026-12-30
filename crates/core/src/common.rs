//! Shared low-level helpers: little-endian reads, common-bytes counting,
//! match counting and highest-set-bit.

pub(crate) fn read_le32(data: &[u8], index: usize) -> u32 {
    if let Some(bytes) = data.get(index..).and_then(|data| data.first_chunk()) {
        u32::from_le_bytes(*bytes)
    } else {
        0
    }
}

pub(crate) fn read_ne32(data: &[u8], index: usize) -> u32 {
    if let Some(bytes) = data.get(index..).and_then(|data| data.first_chunk()) {
        u32::from_ne_bytes(*bytes)
    } else {
        0
    }
}

pub(crate) fn read_le64(data: &[u8], index: usize) -> u64 {
    if let Some(bytes) = data.get(index..).and_then(|data| data.first_chunk()) {
        u64::from_le_bytes(*bytes)
    } else {
        0
    }
}

pub(crate) fn read_ne64(data: &[u8], index: usize) -> u64 {
    if let Some(bytes) = data.get(index..).and_then(|data| data.first_chunk()) {
        u64::from_ne_bytes(*bytes)
    } else {
        0
    }
}

/// Mirrors C `ZSTD_count` (64-bit fast path then tail). `p_in_limit` is
/// `iLimit` (or `iend` for the repcode paths).
pub(crate) fn count_match(data: &[u8], ins: usize, match_pos: usize, p_in_limit: usize) -> usize {
    // Ограничиваем оба среза заранее — это убирает все bounds checks внутри цикла
    let max_len = p_in_limit
        .saturating_sub(ins)
        .min(data.len().saturating_sub(ins))
        .min(data.len().saturating_sub(match_pos));

    // .get() гарантирует отсутствие паники, даже если передали ins > data.len()
    let (Some(src), Some(mat)) = (
        data.get(ins..ins + max_len),
        data.get(match_pos..match_pos + max_len),
    ) else {
        return 0;
    };

    let mut matched = 0;

    // 1. Сравниваем блоками по 8 байт (u64)
    let (src_chunks, src_remainder) = src.as_chunks::<8>();
    let (mat_chunks, mat_remainder) = mat.as_chunks::<8>();

    for (s, m) in src_chunks.iter().zip(mat_chunks.iter()) {
        let s_val = u64::from_ne_bytes(*s);
        let m_val = u64::from_ne_bytes(*m);
        let diff = s_val ^ m_val;
        if diff != 0 {
            // On little-endian, trailing_zeros() / 8 (big-endian: leading_zeros() / 8) gives the exact number of matching bytes
            return matched
                + cfg_select! {
                    target_endian = "little" => {
                        diff.trailing_zeros()
                    }
                    target_endian = "big" => {
                        diff.leading_zeros()
                    }
                } as usize
                    / 8;
        }
        matched += 8;
    }

    // 2. Добиваем остаток (0..7 байт)
    matched += src_remainder
        .iter()
        .zip(mat_remainder.iter())
        .take_while(|(a, b)| a == b)
        .count();

    matched
}

/// Highest set bit position (C: `ZSTD_highbit32`; 0 for value 0).
pub(crate) const fn highbit32(val: u32) -> u32 {
    if val == 0 { 0 } else { val.ilog2() }
}

const REP_HISTORY_ARRAY_LEN: u32 = 3;

type RepHistoryArray = [u32; REP_HISTORY_ARRAY_LEN as usize];

/// Repcode history: the three most recent raw offsets, most recent first.
/// The initial history is `[1, 4, 8]` (C `repStartValue`).
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct RepHistory {
    /// The three raw offsets, most recent first.
    pub arr: RepHistoryArray,
}

impl RepHistory {
    /// Initial repcode history `[1, 4, 8]` (C `repStartValue`).
    #[must_use]
    pub const fn new() -> Self {
        Self { arr: [1, 4, 8] }
    }

    /// Invalidated repcode history `[0, 0, 0]`.
    #[must_use]
    pub const fn zero() -> Self {
        Self { arr: [0, 0, 0] }
    }

    /// Number of repcode history entries.
    pub const LEN: u32 = REP_HISTORY_ARRAY_LEN;

    /// Push `value` as the most recent offset, shifting the previous two.
    pub const fn put(&mut self, value: u32) {
        self.arr = [value, self.arr[0], self.arr[1]];
    }

    /// The first two history entries.
    #[must_use]
    pub const fn arr_2(&self) -> [u32; 2] {
        [self.arr[0], self.arr[1]]
    }

    /// Replace the first two history entries, keeping the third.
    pub const fn set_arr_2(&mut self, input: [u32; 2]) {
        let [arr_2 @ .., _] = &mut self.arr;
        *arr_2 = input;
    }
}

// `Default` is the initial history, same as `new()`.
impl Default for RepHistory {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) const fn offset_to_offbase(offset: u32) -> u32 {
    offset + RepHistory::LEN
}
pub(crate) const fn try_offbase_to_offset(offbase: u32) -> Option<u32> {
    if offbase > RepHistory::LEN {
        Some(offbase - RepHistory::LEN)
    } else {
        None
    }
}

/// Adjusted repcode index from `off_base`/`ll0` (C: `ZSTD_updateRep` /
/// `ZSTD_resolveRepcodeToRawOffset`).
pub(crate) fn adjusted_repcode(off_base: u32, ll0: bool) -> u32 {
    off_base - 1 + u32::from(ll0)
}

/// Raw offset implied by a repcode index (C: `ZSTD_updateRep` /
/// `ZSTD_resolveRepcodeToRawOffset` / `ZSTD_internalDecompress`).
pub(crate) const fn repcode_value(rep: &RepHistory, rep_code: u32) -> u32 {
    match rep_code {
        0 => rep.arr[0],
        1 => rep.arr[1],
        RepHistory::LEN => rep.arr[0].wrapping_sub(1),
        _ => rep.arr[2],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_ne32_and_ne64_out_of_bounds_return_zero() {
        let data = [1u8, 2, 3];
        assert_eq!(read_ne32(&data, 0), 0);
        assert_eq!(read_ne64(&data, 0), 0);
        assert_eq!(read_ne32(&data, 10), 0);
        assert_eq!(read_ne64(&data, 10), 0);
        let full = [0x04, 0x03, 0x02, 0x01, 0x08, 0x07, 0x06, 0x05];
        assert_eq!(
            read_ne32(&full, 0),
            u32::from_ne_bytes([0x04, 0x03, 0x02, 0x01])
        );
        assert_eq!(
            read_ne64(&full, 0),
            u64::from_ne_bytes([0x04, 0x03, 0x02, 0x01, 0x08, 0x07, 0x06, 0x05])
        );
    }

    #[test]
    fn count_match_full_and_partial() {
        // Forward match, identical slice
        let data = [1u8, 2, 3, 4, 1, 2, 3, 4, 1, 2];
        assert_eq!(count_match(&data, 4, 0, 10), 6);
        // Mismatch at byte 4: matches 4 bytes
        let mut data2 = data;
        data2[4] = 99;
        assert_eq!(count_match(&data2, 4, 0, 10), 0);
        // Backward match
        let data3 = [1u8, 2, 3, 4, 1, 2];
        assert_eq!(count_match(&data3, 4, 0, 6), 2);
    }

    #[test]
    fn count_match_matches_same_bytes() {
        let data = [7u8; 32];
        assert_eq!(count_match(&data, 0, 0, 32), 32);
        assert_eq!(count_match(&data, 0, 4, 10), 10);
        assert_eq!(count_match(&data, 0, 4, 4), 4);
    }

    #[test]
    fn count_match_limit_beyond_buffer_does_not_panic() {
        let data = [1u8, 1, 1, 1, 1, 1, 1, 1, 2, 3];
        // limit beyond buffer end, forward match (match_pos > ins)... ins=0, match_pos=4
        assert_eq!(count_match(&data, 0, 4, 100), 4);
        // backward match
        let data2 = [1u8, 1, 1, 1, 1, 1, 1, 1];
        assert_eq!(count_match(&data2, 4, 0, 100), 4);
    }

    #[test]
    fn count_match_ins_beyond_buffer_returns_zero() {
        let data = [1u8; 8];
        assert_eq!(count_match(&data, 8, 0, 8), 0);
        assert_eq!(count_match(&data, 100, 0, 100), 0);
    }
}
