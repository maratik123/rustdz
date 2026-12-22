//! Match finding: longest-match search over a `HashTable` (Phase 3, scaffold).

use super::hash_table::{HashTable, hash_ptr};
use crate::compress::params::MinMatch;

/// A match: `offset` is the distance back from the search position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Match {
    pub offset: u32,
    pub length: u32,
}

/// Search for the match at `pos` (0-based index in `data`). Only stored
/// positions within the last `window_size` bytes are eligible. Returns `None`
/// when no match of length >= `min_len` is found.
// positions stored must be < pos; caller inserts past positions progressively.
pub(crate) fn longest_match(
    data: &[u8],
    table: &HashTable,
    pos: usize,
    window_size: usize,
    min_len: usize,
    h_bits: u8,
    mls: MinMatch,
) -> Option<Match> {
    if pos >= data.len() {
        return None;
    }
    let hash = hash_ptr(&data[pos..], h_bits, mls);
    let stored = table.lookup(hash)? as usize;
    if stored >= pos || pos - stored > window_size {
        return None;
    }
    let mut length = 0usize;
    while pos + length < data.len() && data[pos + length] == data[stored + length] {
        length += 1;
    }
    if length < min_len {
        return None;
    }
    // offsets/lengths can't exceed u32 in practice; saturate rather than truncate.
    Some(Match {
        offset: u32::try_from(pos - stored).unwrap_or(u32::MAX),
        length: u32::try_from(length).unwrap_or(u32::MAX),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::params::MinMatch::MinMatch4;

    fn table_before(data: &[u8], pos: usize, h_bits: u8) -> HashTable {
        let mut table = HashTable::new(h_bits);
        for p in 0..pos {
            let h = hash_ptr(&data[p..], h_bits, MinMatch4);
            table.insert(h, u32::try_from(p).unwrap_or(u32::MAX));
        }
        table
    }

    #[test]
    fn finds_known_match() {
        let data = b"ABCDEFABCDEFG"; // match at 6 back to 0 ("ABCDEF", len 6)
        let table = table_before(data, 6, 8);
        let m = longest_match(data, &table, 6, 64, 4, 8, MinMatch4).expect("match");
        assert_eq!(m.offset, 6);
        assert_eq!(m.length, 6);
    }

    #[test]
    fn respects_min_match_length() {
        let data = b"ABCABC"; // match at 3: "ABC", len 3 < 4
        let table = table_before(data, 3, 8);
        assert_eq!(longest_match(data, &table, 3, 64, 4, 8, MinMatch4), None);
    }

    #[test]
    fn respects_window_size() {
        let mut data = vec![0u8; 44];
        data[10..14].copy_from_slice(b"QRSX");
        data[40..44].copy_from_slice(b"QRSX");
        let table = table_before(&data, 40, 8);
        assert_eq!(longest_match(&data, &table, 40, 20, 4, 8, MinMatch4), None);
        let m = longest_match(&data, &table, 40, 40, 4, 8, MinMatch4).expect("match");
        assert_eq!(m.offset, 30);
        assert_eq!(m.length, 4);
    }

    #[test]
    fn no_match_returns_none() {
        let data = b"abc";
        let table = table_before(data, 2, 8);
        assert_eq!(longest_match(data, &table, 2, 64, 4, 8, MinMatch4), None);
    }

    #[test]
    fn pos_at_or_past_end_returns_none() {
        let data = b"ABCDEF";
        let table = table_before(data, 3, 8);
        assert_eq!(longest_match(data, &table, 6, 64, 4, 8, MinMatch4), None);
        assert_eq!(longest_match(data, &table, 5, 64, 4, 8, MinMatch4), None);
    }

    #[test]
    fn empty_table_returns_none() {
        let data = b"ABCDEFABCDEF";
        let table = HashTable::new(8);
        assert_eq!(longest_match(data, &table, 4, 64, 4, 8, MinMatch4), None);
    }

    #[test]
    fn stored_position_not_strictly_before_pos_returns_none() {
        let data = b"ABCDEF";
        let mut table = HashTable::new(8);
        let h = hash_ptr(&data[4..], 8, MinMatch4);
        table.insert(h, 4);
        assert_eq!(longest_match(data, &table, 4, 64, 3, 8, MinMatch4), None);
    }

    #[test]
    fn ignores_stored_positions_at_or_after_pos() {
        let data = b"ABCDEFABCDEFG";
        let mut table = table_before(data, 6, 8);
        table.insert(hash_ptr(&data[8..], 8, MinMatch4), 8); // future position
        assert_eq!(
            longest_match(data, &table, 6, 64, 4, 8, MinMatch4),
            longest_match(data, &table_before(data, 6, 8), 6, 64, 4, 8, MinMatch4)
        );
    }
}
