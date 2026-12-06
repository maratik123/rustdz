//! Content size handling in the frame header.

use std::io;

/// Returns the FCS ID (bits 6-7 of the frame header descriptor) for a known size.
///
/// Returns 0 for an unknown size.
#[must_use]
pub fn content_size_fcs(size: Option<u64>) -> u8 {
    match size {
        None => 0,
        Some(s) => u8::from(s >= 256) + u8::from(s >= 65536 + 256) + u8::from(s >= 0xFFFF_FFFF),
    }
}

/// Parses the content size from the FCS ID and the bytes following the dictID.
///
/// `descriptor` is the frame header descriptor byte; its bits 6-7 select the FCS ID and bit 5
/// selects the single-segment flag. `bytes` is the content-size field (after the window log byte
/// and dictID).
///
/// Returns the parsed size and the remaining bytes.
///
/// # Errors
/// Returns an error if the FCS ID is invalid or the bytes are too short.
pub fn parse_content_size(descriptor: u8, bytes: &[u8]) -> Result<(Option<u64>, &[u8]), io::Error> {
    let fcs_id = descriptor >> 6;
    let single_segment = (descriptor >> 5) & 1 == 1;
    let err = || io::Error::new(io::ErrorKind::InvalidData, "invalid content size");
    match fcs_id {
        0 => {
            if single_segment {
                match bytes {
                    [b0, bytes @ ..] => Ok((Some(u64::from(*b0)), bytes)),
                    _ => Err(err()),
                }
            } else {
                Ok((None, bytes))
            }
        }
        1 => match bytes {
            [b0, b1, bytes @ ..] => {
                Ok((Some(u64::from(u16::from_le_bytes([*b0, *b1])) + 256), bytes))
            }
            _ => Err(err()),
        },
        2 => match bytes {
            [b0, b1, b2, b3, bytes @ ..] => Ok((
                Some(u64::from(u32::from_le_bytes([*b0, *b1, *b2, *b3]))),
                bytes,
            )),
            _ => Err(err()),
        },
        3 => match bytes {
            [b0, b1, b2, b3, b4, b5, b6, b7, bytes @ ..] => Ok((
                Some(u64::from_le_bytes([*b0, *b1, *b2, *b3, *b4, *b5, *b6, *b7])),
                bytes,
            )),
            _ => Err(err()),
        },
        _ => Err(err()),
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
) -> Result<(), io::Error> {
    let Some(s) = size else {
        return Ok(());
    };
    let err = || io::Error::new(io::ErrorKind::InvalidData, "content size out of range");
    if s < 256 {
        if single_segment {
            out.push(u8::try_from(s).map_err(|_| err())?);
        }
        return Ok(());
    }
    if s < 65536 + 256 {
        let v = u16::try_from(s - 256).map_err(|_| err())?;
        out.extend_from_slice(&v.to_le_bytes());
        return Ok(());
    }
    if s < 0xFFFF_FFFF {
        let v = u32::try_from(s).map_err(|_| err())?;
        out.extend_from_slice(&v.to_le_bytes());
        return Ok(());
    }
    out.extend_from_slice(&s.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    const DESC_SS_FCS0: u8 = 0x20;
    const DESC_NS_FCS0: u8 = 0;
    const DESC_NS_FCS1: u8 = 1 << 6;
    const DESC_NS_FCS2: u8 = 2 << 6;
    const DESC_NS_FCS3: u8 = 3 << 6;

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
        assert_eq!(content_size_fcs(Some(65535 + 256 + 1)), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFE)), 2);
        assert_eq!(content_size_fcs(Some(0xFFFF_FFFF)), 3);
        assert_eq!(content_size_fcs(Some(u64::MAX)), 3);
    }

    #[test]
    fn parse_unknown_non_single_segment() {
        assert_eq!(
            parse_content_size(DESC_NS_FCS0, &[]).unwrap(),
            (None, &[][..])
        );
    }

    #[test]
    fn parse_single_segment_small() {
        assert_eq!(
            parse_content_size(DESC_SS_FCS0, &[42]).unwrap(),
            (Some(42), &[][..])
        );
        assert_eq!(
            parse_content_size(DESC_SS_FCS0, &[0]).unwrap(),
            (Some(0), &[][..])
        );
    }

    #[test]
    fn parse_two_byte() {
        assert_eq!(
            parse_content_size(DESC_NS_FCS1, &[0, 0]).unwrap(),
            (Some(256), &[][..])
        );
        assert_eq!(
            parse_content_size(DESC_NS_FCS1, &[0xFF, 0xFF]).unwrap(),
            (Some(256 + 65535), &[][..])
        );
    }

    #[test]
    fn parse_four_byte() {
        let mut b = [0u8; 4];
        b[..2].copy_from_slice(&[0xFF, 0xFF]);
        assert_eq!(
            parse_content_size(DESC_NS_FCS2, &b).unwrap(),
            (Some(65535), &[][..])
        );
    }

    #[test]
    fn parse_eight_byte() {
        assert_eq!(
            parse_content_size(DESC_NS_FCS3, &[1, 0, 0, 0, 0, 0, 0, 0]).unwrap(),
            (Some(1), &[][..])
        );
        assert_eq!(
            parse_content_size(DESC_NS_FCS3, &u64::MAX.to_le_bytes()).unwrap(),
            (Some(u64::MAX), &[][..])
        );
    }

    #[test]
    fn parse_rejects_invalid_fcs() {
        assert_matches!(parse_content_size(0xC0, &[]), Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid content size");
    }

    #[test]
    fn parse_rejects_short_bytes() {
        assert_matches!(parse_content_size(DESC_SS_FCS0, &[]), Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid content size");
        assert_matches!(parse_content_size(DESC_NS_FCS1, &[0]), Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid content size");
        assert_matches!(parse_content_size(DESC_NS_FCS2, &[0, 0]), Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid content size");
        assert_matches!(parse_content_size(DESC_NS_FCS3, &[0; 7]), Err(e) if e.kind() == io::ErrorKind::InvalidData && e.to_string() == "invalid content size");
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
    fn write_small_non_single_segment_appends_nothing() {
        let mut out = Vec::new();
        write_content_size(Some(42), false, &mut out).unwrap();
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
            let descriptor = u8::from(single_segment) << 5 | fcs << 6;
            assert_eq!(
                parse_content_size(descriptor, &out).unwrap(),
                (Some(size), &[][..])
            );
        }
    }
}
