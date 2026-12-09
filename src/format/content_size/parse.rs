//! Content size field parsing.

use crate::error::Error;

use super::super::read_fixed_le;
use super::FCS_2BYTE_MIN;

#[cfg(test)]
use std::assert_matches;

/// Parses the content size from the FCS ID and the bytes following the dictID.
///
/// `single_segment` selects the single-segment flag (bit 5 of the frame header descriptor) and
/// `fcs_id` selects the FCS ID (bits 6-7). `bytes` is the content-size field (after the window log
/// byte and dictID).
///
/// Returns the parsed size and the remaining bytes.
///
/// # Errors
/// Returns an error if the FCS ID is invalid or the bytes are too short.
pub fn parse_content_size(
    single_segment: bool,
    fcs_id: u8,
    bytes: &[u8],
) -> Result<(Option<u64>, &[u8]), Error> {
    match fcs_id {
        0 => {
            if single_segment {
                let Some((v, rest)) = read_fixed_le::<1>(bytes) else {
                    return Err(Error::InvalidContentSize);
                };
                Ok((Some(v), rest))
            } else {
                Ok((None, bytes))
            }
        }
        1 => {
            let Some((v, rest)) = read_fixed_le::<2>(bytes) else {
                return Err(Error::InvalidContentSize);
            };
            Ok((Some(v + FCS_2BYTE_MIN), rest))
        }
        2 => {
            let Some((v, rest)) = read_fixed_le::<4>(bytes) else {
                return Err(Error::InvalidContentSize);
            };
            Ok((Some(v), rest))
        }
        3 => {
            let Some((v, rest)) = read_fixed_le::<8>(bytes) else {
                return Err(Error::InvalidContentSize);
            };
            Ok((Some(v), rest))
        }
        _ => Err(Error::InvalidContentSize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_unknown_non_single_segment() {
        assert_eq!(parse_content_size(false, 0, &[]).unwrap(), (None, &[][..]));
    }

    #[test]
    fn parse_single_segment_small() {
        assert_eq!(
            parse_content_size(true, 0, &[42]).unwrap(),
            (Some(42), &[][..])
        );
        assert_eq!(
            parse_content_size(true, 0, &[0]).unwrap(),
            (Some(0), &[][..])
        );
    }

    #[test]
    fn parse_two_byte() {
        assert_eq!(
            parse_content_size(false, 1, &[0, 0]).unwrap(),
            (Some(256), &[][..])
        );
        assert_eq!(
            parse_content_size(false, 1, &[0xFF, 0xFF]).unwrap(),
            (Some(256 + 65535), &[][..])
        );
    }

    #[test]
    fn parse_four_byte_small_values_accepted() {
        // RFC 8878 Table 7: 4-byte values are read directly, no minimum/offset.
        let b = 0u32.to_le_bytes();
        assert_eq!(
            parse_content_size(false, 2, &b).unwrap(),
            (Some(0), &[][..])
        );
        let b = 18u32.to_le_bytes();
        assert_eq!(
            parse_content_size(false, 2, &b).unwrap(),
            (Some(18), &[][..])
        );
        let b = u32::MAX.to_le_bytes();
        assert_eq!(
            parse_content_size(false, 2, &b).unwrap(),
            (Some(u64::from(u32::MAX)), &[][..])
        );
    }

    #[test]
    fn parse_four_byte() {
        let v = 65536 + 256u32;
        let b = v.to_le_bytes();
        assert_eq!(
            parse_content_size(false, 2, &b).unwrap(),
            (Some(u64::from(v)), &[][..])
        );
    }

    #[test]
    fn parse_eight_byte() {
        assert_eq!(
            parse_content_size(false, 3, &[1, 0, 0, 0, 0, 0, 0, 0]).unwrap(),
            (Some(1), &[][..])
        );
        assert_eq!(
            parse_content_size(false, 3, &u64::MAX.to_le_bytes()).unwrap(),
            (Some(u64::MAX), &[][..])
        );
    }

    #[test]
    fn parse_rejects_invalid_fcs() {
        assert_matches!(
            parse_content_size(false, 4, &[]),
            Err(Error::InvalidContentSize)
        );
    }

    #[test]
    fn parse_rejects_short_bytes() {
        assert_matches!(
            parse_content_size(true, 0, &[]),
            Err(Error::InvalidContentSize)
        );
        assert_matches!(
            parse_content_size(false, 1, &[0]),
            Err(Error::InvalidContentSize)
        );
        assert_matches!(
            parse_content_size(false, 2, &[0, 0]),
            Err(Error::InvalidContentSize)
        );
        assert_matches!(
            parse_content_size(false, 3, &[0; 7]),
            Err(Error::InvalidContentSize)
        );
    }
}
