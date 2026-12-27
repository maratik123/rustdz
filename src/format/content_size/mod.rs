//! Content size handling in the frame header.

pub(crate) const FCS_2BYTE_MIN: u64 = 256;
pub(crate) const FCS_2BYTE_MAX: u64 = 256 + 65535;
pub(crate) const FCS_8BYTE_MIN: u64 = 0xFFFF_FFFF;

pub mod parse;
pub mod write;

/// Content-size field kind, by size range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FcsKind {
    /// FCS 0: 1-byte field (written only for single-segment frames).
    One,
    /// FCS 1: 2-byte field, offset 256.
    Two,
    /// FCS 2: 4-byte field.
    Four,
    /// FCS 3: 8-byte field.
    Eight,
}

impl FcsKind {
    /// FCS ID (bits 6-7 of the frame header descriptor) for this kind.
    #[must_use]
    pub(crate) const fn id(self) -> u8 {
        match self {
            Self::One => 0,
            Self::Two => 1,
            Self::Four => 2,
            Self::Eight => 3,
        }
    }
}

/// Kind of content-size field for a known `size`.
///
/// Matches the C reference (`ZSTD_writeFrameHeader`): < 256 is flag 0,
/// 256..=65791 is flag 1, 65792..=0xFFFFFFFE is flag 2, >= 0xFFFFFFFF is flag 3.
#[must_use]
pub(crate) const fn fcs_kind_for(size: u64) -> FcsKind {
    if size < FCS_2BYTE_MIN {
        FcsKind::One
    } else if size <= FCS_2BYTE_MAX {
        FcsKind::Two
    } else if size < FCS_8BYTE_MIN {
        FcsKind::Four
    } else {
        FcsKind::Eight
    }
}

/// Returns the FCS ID (bits 6-7 of the frame header descriptor) for a known size.
///
/// Matches the C reference (`ZSTD_writeFrameHeader`): flag 0 means fewer than 256
/// bytes — a 1-byte field is written when `single_segment` is set, and no field
/// otherwise. Flag 1 is 256..=65791, flag 2 is 65792..=0xFFFFFFFE, flag 3 is
/// >= 0xFFFFFFFF. Returns 0 for an unknown size.
///
/// `single_segment` is kept for signature compatibility with the frame-header
/// callsite; the flag itself depends on the size only, as in the C reference.
#[must_use]
pub const fn content_size_fcs(size: Option<u64>, _single_segment: bool) -> u8 {
    let Some(s) = size else { return 0 };
    fcs_kind_for(s).id()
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
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFE), true), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFF), true), 3);
        assert_eq!(content_size_fcs(Some(u64::MAX), true), 3);
    }

    #[test]
    fn fcs_known_size_multi_segment() {
        assert_eq!(content_size_fcs(Some(42), false), 0);
        assert_eq!(content_size_fcs(Some(256), false), 1);
        assert_eq!(content_size_fcs(Some(65535 + 256), false), 1);
        assert_eq!(content_size_fcs(Some(65536 + 256), false), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFE), false), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFF), false), 3);
        assert_eq!(content_size_fcs(Some(u64::MAX), false), 3);
    }

    #[test]
    fn fcs_multi_segment_unknown_is_zero() {
        assert_eq!(content_size_fcs(None, false), 0);
    }

    #[test]
    fn fcs_kind_for_boundaries() {
        assert_eq!(fcs_kind_for(0), FcsKind::One);
        assert_eq!(fcs_kind_for(255), FcsKind::One);
        assert_eq!(fcs_kind_for(256), FcsKind::Two);
        assert_eq!(fcs_kind_for(65535 + 256), FcsKind::Two);
        assert_eq!(fcs_kind_for(65536 + 256), FcsKind::Four);
        assert_eq!(fcs_kind_for(0xFFFF_FFFE), FcsKind::Four);
        assert_eq!(fcs_kind_for(0xFFFF_FFFF), FcsKind::Eight);
        assert_eq!(fcs_kind_for(u64::MAX), FcsKind::Eight);
    }

    #[test]
    fn fcs_kind_id_matches_content_size_fcs() {
        for size in [
            0,
            255,
            256,
            65791,
            65792,
            0xFFFF_FFFE,
            0xFFFF_FFFF,
            u64::MAX,
        ] {
            assert_eq!(fcs_kind_for(size).id(), content_size_fcs(Some(size), false));
        }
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
            let single_segment = size < 256;
            let fcs = content_size_fcs(Some(size), single_segment);
            let mut out = Vec::new();
            write_content_size(Some(size), single_segment, &mut out).unwrap();
            assert_eq!(
                parse_content_size(single_segment, fcs, &out).unwrap(),
                (Some(size), &[][..])
            );
        }
    }
}
