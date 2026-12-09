//! Content size field serialization.

use crate::error::Error;

use super::{FCS_2BYTE_MIN, FCS_4BYTE_MIN, FCS_8BYTE_MIN};

#[cfg(test)]
use std::assert_matches;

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
}
