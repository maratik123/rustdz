//! Hash tables for match finding.

use crate::common::{read_le32, read_le64};
use crate::compress::params::MinMatch;

/// Hash from already-loaded LE views: `u32_le` is the low 4 bytes (used
/// for `mls ∈ {3, 4}`), `u64_le` the low 8 bytes (used for `mls ∈ {5..=8}`).
/// The unused view is ignored, mirroring `hash_ptr`'s read width per `mls`.
pub(crate) fn hash_value_from_le(u64_le: u64, u32_le: u32, mls: MinMatch, hlog: u8) -> u32 {
    let bits = hlog.min(32);
    let value: u64 = match mls {
        MinMatch::MinMatch3 => {
            u64::from(u32_le.wrapping_shl(32 - 24).wrapping_mul(506_832_829) >> (32 - bits))
        }
        MinMatch::MinMatch4 => u64::from(u32_le.wrapping_mul(2_654_435_761) >> (32 - bits)),
        MinMatch::MinMatch5 => (u64_le << (64 - 40)).wrapping_mul(889_523_592_379) >> (64 - bits),
        MinMatch::MinMatch6 => {
            (u64_le << (64 - 48)).wrapping_mul(227_718_039_650_203) >> (64 - bits)
        }
        MinMatch::MinMatch7 => {
            (u64_le << (64 - 56)).wrapping_mul(58_295_818_150_454_627) >> (64 - bits)
        }
        MinMatch::MinMatch8 => u64_le.wrapping_mul(0xCF1B_BCDC_B7A5_6463) >> (64 - bits),
    };
    // Every arm shifts right by `64 - bits` (or `32 - bits` for the u32
    // arms), so the result is < 2^bits <= 2^32 and the checked conversion
    // cannot fail; `unwrap_or(0)` is unreachable for valid `bits`.
    u32::try_from(value).unwrap_or(0)
}

/// Resize `table` to `1 << log` zeroed slots when it is empty (first use);
/// return whether it was empty. Non-empty tables are left untouched, so
/// persisted tables keep their contents across blocks.
pub(crate) fn ensure_table_size<T>(table: &mut Vec<T>, log: u8) -> bool
where
    T: Clone + Default,
{
    if table.is_empty() {
        table.resize(1usize << log, T::default());
        return true;
    }
    false
}

pub(crate) fn hash_ptr(data: &[u8], h_bits: u8, mls: MinMatch) -> u32 {
    match mls {
        MinMatch::MinMatch3 | MinMatch::MinMatch4 => {
            hash_value_from_le(0, read_le32(data, 0), mls, h_bits)
        }
        _ => hash_value_from_le(read_le64(data, 0), 0, mls, h_bits),
    }
}

/// Positional hash table: `hash` indexes a slot holding the latest position
/// stored for it (0 marks an empty slot; stored entries are `position + 1`).
///
pub(crate) struct HashTable {
    table: Vec<u32>,
    mask: u32,
}

impl HashTable {
    /// A table of `1 << log` slots. `log` above 31 degrades to an empty table
    /// (no panics in product code).
    pub(crate) fn new(log: u8) -> Self {
        let size = if log <= 31 { 1usize << log } else { 0 };
        Self {
            table: vec![0; size],
            mask: u32::try_from(size).map_or(0, |s| s - 1),
        }
    }

    /// Store `position` under `hash`, overwriting any prior entry in that slot.
    pub(crate) fn insert(&mut self, hash: u32, position: u32) {
        if self.table.is_empty() {
            return;
        }
        self.table[(hash & self.mask) as usize] = position.wrapping_add(1);
    }

    /// Return the stored position for `hash`, or `None` for an empty slot.
    pub(crate) fn lookup(&self, hash: u32) -> Option<u32> {
        if self.table.is_empty() {
            return None;
        }
        let entry = self.table[(hash & self.mask) as usize];
        if entry == 0 { None } else { Some(entry - 1) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{read_le32, read_le64};
    use crate::compress::params::MinMatch::{
        MinMatch3, MinMatch4, MinMatch5, MinMatch6, MinMatch7, MinMatch8,
    };

    #[test]
    fn ensure_table_size_resizes_empty_table_zeroed() {
        let mut table: Vec<u32> = Vec::new();
        assert!(ensure_table_size(&mut table, 4));
        assert_eq!(table, vec![0u32; 16]);
    }

    #[test]
    fn ensure_table_size_leaves_non_empty_table_untouched() {
        let mut table = vec![7u32, 8];
        assert!(!ensure_table_size(&mut table, 4));
        assert_eq!(table, vec![7u32, 8]);
    }

    #[test]
    fn ensure_table_size_works_for_byte_tables() {
        let mut table: Vec<u8> = Vec::new();
        assert!(ensure_table_size(&mut table, 3));
        assert_eq!(table, vec![0u8; 8]);
    }

    #[test]
    fn empty_lookup_returns_none() {
        let table = HashTable::new(4);
        assert_eq!(table.lookup(0), None);
    }

    #[test]
    fn insert_then_lookup_returns_position() {
        let mut table = HashTable::new(4);
        table.insert(0b1010, 7);
        assert_eq!(table.lookup(0b1010), Some(7));
    }

    #[test]
    fn insert_position_zero_is_not_treated_as_empty() {
        let mut table = HashTable::new(4);
        table.insert(3, 0);
        assert_eq!(table.lookup(3), Some(0));
    }

    #[test]
    fn lookup_masks_hash_to_table_size() {
        let mut table = HashTable::new(4); // mask = 15
        table.insert(20, 9);
        assert_eq!(table.lookup(20), Some(9));
        assert_eq!(table.lookup(4), Some(9));
    }

    #[test]
    fn overlapping_slot_keeps_latest_position() {
        let mut table = HashTable::new(4);
        table.insert(3, 1);
        table.insert(3, 2);
        assert_eq!(table.lookup(3), Some(2));
    }

    #[test]
    fn hash_ptr_matches_reference_hash4() {
        let data = [0x04, 0x03, 0x02, 0x01];
        assert_eq!(hash_ptr(&data, 8, MinMatch4), 195);
    }

    #[test]
    fn hash_ptr_matches_reference_hash8() {
        let data = [0x04, 0x03, 0x02, 0x01, 0x08, 0x07, 0x06, 0x05];
        assert_eq!(hash_ptr(&data, 12, MinMatch8), 1829);
    }

    #[test]
    fn hash_value_from_le_matches_hash_ptr_for_all_min_match() {
        let data = [0x04, 0x03, 0x02, 0x01, 0x08, 0x07, 0x06, 0x05];
        let u64_le = read_le64(&data, 0);
        let u32_le = read_le32(&data, 0);
        for mls in [
            MinMatch3, MinMatch4, MinMatch5, MinMatch6, MinMatch7, MinMatch8,
        ] {
            assert_eq!(
                hash_value_from_le(u64_le, u32_le, mls, 12),
                hash_ptr(&data, 12, mls),
                "mls {mls:?}"
            );
        }
    }

    #[test]
    fn hash_value_from_le_ignores_unused_view_and_clamps_hlog() {
        let data = [0x04, 0x03, 0x02, 0x01, 0x08, 0x07, 0x06, 0x05];
        // `u64_le` is unused for mls 3/4, `u32_le` unused for mls 5..=8.
        assert_eq!(
            hash_value_from_le(0xFFFF_FFFF_FFFF_FFFF, read_le32(&data, 0), MinMatch4, 8),
            hash_ptr(&data, 8, MinMatch4)
        );
        assert_eq!(
            hash_value_from_le(read_le64(&data, 0), 0xFFFF_FFFF, MinMatch8, 12),
            hash_ptr(&data, 12, MinMatch8)
        );
        // hlog above 32 clamps to 32, as in the previous per-variant bodies.
        assert_eq!(
            hash_value_from_le(read_le64(&data, 0), read_le32(&data, 0), MinMatch8, 40),
            hash_ptr(&data, 32, MinMatch8)
        );
        assert_eq!(
            hash_value_from_le(read_le64(&data, 0), read_le32(&data, 0), MinMatch3, 40),
            hash_ptr(&data, 32, MinMatch3)
        );
    }
}
