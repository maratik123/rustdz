//! Shared low-level helpers: little-endian reads, common-bytes counting,
//! match counting and highest-set-bit.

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
            // На little-endian trailing_zeros() / 8 даёт точное число совпавших байт
            #[cfg(target_endian = "little")]
            return matched + (diff.trailing_zeros() as usize / 8);

            #[cfg(target_endian = "big")]
            return matched + (diff.leading_zeros() as usize / 8);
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

#[cfg(test)]
mod tests {
    use super::*;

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
