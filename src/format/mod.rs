//! Zstandard frame format helpers.

pub mod checksum;
pub mod content_size;
pub mod header;
pub mod magic;

pub(crate) fn read_fixed_le8(bytes: &[u8]) -> Option<(u8, &[u8])> {
    let ([head], rest) = bytes.split_first_chunk()?;
    Some((*head, rest))
}

pub(crate) fn read_fixed_le16(bytes: &[u8]) -> Option<(u16, &[u8])> {
    let (head, rest) = bytes.split_first_chunk()?;
    Some((u16::from_le_bytes(*head), rest))
}

pub(crate) fn read_fixed_le32(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let (head, rest) = bytes.split_first_chunk()?;
    Some((u32::from_le_bytes(*head), rest))
}

pub(crate) fn read_fixed_le64(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let (head, rest) = bytes.split_first_chunk()?;
    Some((u64::from_le_bytes(*head), rest))
}
