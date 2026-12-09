//! Content size handling in the frame header.

pub(crate) const FCS_2BYTE_MIN: u64 = 256;
pub(crate) const FCS_2BYTE_MAX: u64 = 256 + 65535;
pub(crate) const FCS_4BYTE_MAX: u64 = 0xFFFF_FFFF;

pub mod parse;
pub mod write;

/// Returns the FCS ID (bits 6-7 of the frame header descriptor) for a known size.
///
/// Returns 0 for an unknown size. For a single-segment frame, a size below 256
/// uses the 1-byte field (FCS 0 with `single_segment` set); any other size uses
/// the descriptor's FCS 1/2/3 encoding. For a multi-segment frame, FCS 0 is only
/// emitted for an unknown size: a known size below 256 uses the 4-byte field
/// (FCS 2), since FCS 0 means "unknown" without a single-segment flag (RFC 8878, Table 4).
#[must_use]
pub const fn content_size_fcs(size: Option<u64>, single_segment: bool) -> u8 {
    match size {
        None => 0,
        Some(s) if single_segment && s <= 255 => 0,
        Some(s) if !single_segment && s <= 255 => 2,
        Some(s) if s <= FCS_2BYTE_MAX => 1,
        Some(s) if s <= FCS_4BYTE_MAX => 2,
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
        assert_eq!(content_size_fcs(None, false), 0);
    }

    #[test]
    fn fcs_known_size_single_segment() {
        assert_eq!(content_size_fcs(Some(0), true), 0);
        assert_eq!(content_size_fcs(Some(255), true), 0);
        assert_eq!(content_size_fcs(Some(256), true), 1);
        assert_eq!(content_size_fcs(Some(65535 + 256), true), 1);
        assert_eq!(content_size_fcs(Some(65536 + 256), true), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFF), true), 2);
        assert_eq!(content_size_fcs(Some(u64::MAX), true), 3);
    }

    #[test]
    fn fcs_known_size_multi_segment() {
        assert_eq!(content_size_fcs(Some(42), false), 2);
        assert_eq!(content_size_fcs(Some(256), false), 1);
        assert_eq!(content_size_fcs(Some(65535 + 256), false), 1);
        assert_eq!(content_size_fcs(Some(65536 + 256), false), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFF), false), 2);
        assert_eq!(content_size_fcs(Some(0x1_0000_0000), false), 3);
        assert_eq!(content_size_fcs(Some(u64::MAX), false), 3);
    }

    #[test]
    fn fcs_multi_segment_unknown_is_zero() {
        assert_eq!(content_size_fcs(None, false), 0);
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
            let fcs = content_size_fcs(Some(size), size < 256);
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
