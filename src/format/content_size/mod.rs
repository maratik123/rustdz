//! Content size handling in the frame header.

pub(crate) const FCS_2BYTE_MIN: u64 = 256;
pub(crate) const FCS_4BYTE_MIN: u64 = 65536 + 256;
pub(crate) const FCS_8BYTE_MIN: u64 = 0xFFFF_FFFF;

pub mod parse;
pub mod write;

/// Returns the FCS ID (bits 6-7 of the frame header descriptor) for a known size.
///
/// Returns 0 for an unknown size.
#[must_use]
pub const fn content_size_fcs(size: Option<u64>) -> u8 {
    match size {
        None | Some(0..FCS_2BYTE_MIN) => 0,
        Some(FCS_2BYTE_MIN..FCS_4BYTE_MIN) => 1,
        Some(FCS_4BYTE_MIN..FCS_8BYTE_MIN) => 2,
        Some(_) => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::parse::parse_content_size;
    use super::write::write_content_size;
    use super::*;

    #[test]
    fn fcs_unknown_size() {
        assert_eq!(content_size_fcs(None), 0);
    }

    #[test]
    fn fcs_known_size() {
        assert_eq!(content_size_fcs(Some(0)), 0);
        assert_eq!(content_size_fcs(Some(255)), 0);
        assert_eq!(content_size_fcs(Some(256)), 1);
        assert_eq!(content_size_fcs(Some(65535 + 256)), 1);
        assert_eq!(content_size_fcs(Some(65536 + 256)), 2);
        assert_eq!(content_size_fcs(Some(65535 + 256 + 1)), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFE)), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFF)), 3);
        assert_eq!(content_size_fcs(Some(u64::MAX)), 3);
    }

    #[test]
    fn roundtrip() {
        for size in [
            0,
            1,
            255,
            256,
            65535,
            65536,
            65535 + 256,
            0xFFFF_FFFF,
            u64::MAX,
        ] {
            let fcs = content_size_fcs(Some(size));
            let single_segment = fcs == 0;
            let mut out = Vec::new();
            write_content_size(Some(size), single_segment, &mut out).unwrap();
            assert_eq!(
                parse_content_size(single_segment, fcs, &out).unwrap(),
                (Some(size), &[][..])
            );
        }
    }
}
