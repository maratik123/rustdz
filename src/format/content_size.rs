//! Content size handling in the frame header.

use crate::Error;

#[cfg(test)]
use std::assert_matches;

const FCS_2BYTE_MIN: u64 = 256;
const FCS_4BYTE_MIN: u64 = 65536 + 256;
const FCS_8BYTE_MIN: u64 = 0xFFFF_FFFF;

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
                match bytes {
                    [b0, bytes @ ..] => Ok((Some(u64::from(*b0)), bytes)),
                    _ => Err(Error::InvalidContentSize),
                }
            } else {
                Ok((None, bytes))
            }
        }
        1 => match bytes {
            [b0, b1, bytes @ ..] => Ok((
                Some(u64::from(u16::from_le_bytes([*b0, *b1])) + FCS_2BYTE_MIN),
                bytes,
            )),
            _ => Err(Error::InvalidContentSize),
        },
        2 => match bytes {
            [b0, b1, b2, b3, bytes @ ..] => {
                let v = u64::from(u32::from_le_bytes([*b0, *b1, *b2, *b3]));
                if v < FCS_4BYTE_MIN {
                    return Err(Error::InvalidContentSize);
                }
                Ok((Some(v), bytes))
            }
            _ => Err(Error::InvalidContentSize),
        },
        3 => match bytes {
            [b0, b1, b2, b3, b4, b5, b6, b7, bytes @ ..] => Ok((
                Some(u64::from_le_bytes([*b0, *b1, *b2, *b3, *b4, *b5, *b6, *b7])),
                bytes,
            )),
            _ => Err(Error::InvalidContentSize),
        },
        _ => Err(Error::InvalidContentSize),
    }
}

/// Appends the encoded content-size field bytes to `out`.
///
/// `single_segment` selects the 1-byte encoding for sizes under 256; otherwise an unknown size
/// is written (no bytes).
///
/// # Errors
/// Returns an error if the size cannot be encoded.
pub fn write_content_size(
    size: Option<u64>,
    single_segment: bool,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let Some(s) = size else {
        return Ok(());
    };
    match s {
        0..FCS_2BYTE_MIN => {
            if single_segment {
                out.push(u8::try_from(s).map_err(Error::ContentSizeOutOfRange)?);
            } else {
                return Err(Error::InvalidContentSize);
            }
        }
        FCS_2BYTE_MIN..FCS_4BYTE_MIN => {
            let v = u16::try_from(s - FCS_2BYTE_MIN).map_err(Error::ContentSizeOutOfRange)?;
            out.extend_from_slice(&v.to_le_bytes());
        }
        FCS_4BYTE_MIN..FCS_8BYTE_MIN => {
            let v = u32::try_from(s).map_err(Error::ContentSizeOutOfRange)?;
            out.extend_from_slice(&v.to_le_bytes());
        }
        _ => out.extend_from_slice(&s.to_le_bytes()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
    fn parse_four_byte_below_min_errors() {
        let mut b = [0u8; 4];
        b[..2].copy_from_slice(&[0xFF, 0xFF]);
        assert_matches!(
            parse_content_size(false, 2, &b),
            Err(Error::InvalidContentSize)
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

    #[test]
    fn write_unknown_appends_nothing() {
        let mut out = Vec::new();
        write_content_size(None, false, &mut out).unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn write_small_single_segment() {
        let mut out = Vec::new();
        write_content_size(Some(42), true, &mut out).unwrap();
        assert_eq!(out, [42]);
    }

    #[test]
    fn write_small_non_single_segment_errors() {
        let mut out = Vec::new();
        assert_matches!(
            write_content_size(Some(42), false, &mut out),
            Err(Error::InvalidContentSize)
        );
        assert_eq!(out, []);
    }

    #[test]
    fn write_two_byte() {
        let mut out = Vec::new();
        write_content_size(Some(256), false, &mut out).unwrap();
        assert_eq!(out, [0, 0]);
        let mut out = Vec::new();
        write_content_size(Some(256 + 65535), false, &mut out).unwrap();
        assert_eq!(out, [0xFF, 0xFF]);
    }

    #[test]
    fn write_four_byte() {
        let mut out = Vec::new();
        write_content_size(Some(65536 + 256), false, &mut out).unwrap();
        assert_eq!(out, u32::to_le_bytes(65536 + 256));
    }

    #[test]
    fn write_eight_byte() {
        let mut out = Vec::new();
        write_content_size(Some(u64::MAX), false, &mut out).unwrap();
        assert_eq!(out, u64::MAX.to_le_bytes());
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
