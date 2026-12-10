//! Hash tables for match finding (Phase 3, scaffold).

/// Read the first 4 bytes of `data` as LE u32; short/missing data reads as zero.
fn read_le32(data: &[u8]) -> u32 {
    let bytes = data.get(0..4).unwrap_or(&[0, 0, 0, 0]);
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Read the first 8 bytes of `data` as LE u64; short/missing data reads as zero.
fn read_le64(data: &[u8]) -> u64 {
    let bytes = data.get(0..8).unwrap_or(&[0; 8]);
    let mut arr = [0u8; 8];
    arr.copy_from_slice(bytes);
    u64::from_le_bytes(arr)
}

// Scaffold: result is at most `h_bits` wide (h_bits clamped to <= 32), so the
// u64 -> u32 cast is never truncating.
#[expect(
    clippy::cast_possible_truncation,
    reason = "h_bits is clamped to <= 32"
)]
pub(crate) fn hash_ptr(data: &[u8], h_bits: u32, mls: u32) -> u32 {
    let bits = h_bits.min(32);
    let value: u64 = match mls {
        3 => {
            // C reference: ZSTD_hash3Ptr -> ZSTD_hash3(u, h, 0) — U32 arithmetic
            let u = read_le32(data);
            u64::from(u.wrapping_shl(32 - 24).wrapping_mul(506_832_829) >> (32 - bits))
        }
        5 => {
            let u = read_le64(data);
            (u << (64 - 40)).wrapping_mul(889_523_592_379) >> (64 - bits)
        }
        6 => {
            let u = read_le64(data);
            (u << (64 - 48)).wrapping_mul(227_718_039_650_203) >> (64 - bits)
        }
        7 => {
            let u = read_le64(data);
            (u << (64 - 56)).wrapping_mul(58_295_818_150_454_627) >> (64 - bits)
        }
        8 => {
            let u = read_le64(data);
            u.wrapping_mul(0xCF1B_BCDC_B7A5_6463) >> (64 - bits)
        }
        _ => {
            // C reference: ZSTD_hash4Ptr -> ZSTD_hash4(u, h, 0)
            let u = read_le32(data);
            u64::from(u.wrapping_mul(2_654_435_761) >> (32 - bits))
        }
    };
    value as u32
}

/// Positional hash table: `hash` indexes a slot holding the latest position
/// stored for it (0 marks an empty slot; stored entries are `position + 1`).
///
/// Not public yet (Phase 3 scaffold) — `pub(crate)` only.
pub(crate) struct HashTable {
    table: Vec<u32>,
    mask: u32,
}

impl HashTable {
    /// A table of `1 << log` slots. `log` above 31 degrades to an empty table
    /// (no panics in product code).
    pub(crate) fn new(log: u32) -> Self {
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
        assert_eq!(hash_ptr(&data, 8, 4), 195);
    }

    #[test]
    fn hash_ptr_matches_reference_hash8() {
        let data = [0x04, 0x03, 0x02, 0x01, 0x08, 0x07, 0x06, 0x05];
        assert_eq!(hash_ptr(&data, 12, 8), 1829);
    }
}
