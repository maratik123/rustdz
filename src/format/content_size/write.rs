//! Content size field serialization.

use crate::error::Error;

use super::{FCS_2BYTE_MAX, FCS_2BYTE_MIN, FCS_4BYTE_MAX, FCS_4BYTE_MIN};

/// Appends the encoded content-size field bytes to `out`.
///
/// Matches the C reference (`ZSTD_writeFrameHeader` / `ZSTD_writeFrameContentSize`):
/// sizes under 256 use the 1-byte field only for single-segment frames (otherwise
/// the size is unknown and no field is written); 256..=65791 uses a LE16 field
/// with a 256 offset; 65792..=0xFFFFFFFE uses a LE32 field (direct);
/// >= 0xFFFFFFFF uses a LE64 field.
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
    if s < FCS_2BYTE_MIN {
        if single_segment {
            out.push(u8::try_from(s).map_err(Error::ContentSizeOutOfRange)?);
        }
        return Ok(());
    }
    if (FCS_2BYTE_MIN..=FCS_2BYTE_MAX).contains(&s) {
        let v = u16::try_from(s - FCS_2BYTE_MIN).map_err(Error::ContentSizeOutOfRange)?;
        out.extend_from_slice(&v.to_le_bytes());
        return Ok(());
    }
    if (FCS_4BYTE_MIN..=FCS_4BYTE_MAX).contains(&s) {
        let v = u32::try_from(s).map_err(Error::ContentSizeOutOfRange)?;
        out.extend_from_slice(&v.to_le_bytes());
        return Ok(());
    }
    // s >= FCS_8BYTE_MIN (0xFFFF_FFFF): 8-byte field
    out.extend_from_slice(&s.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_unknown_appends_nothing() {
        let mut out = Vec::new();
        write_content_size(None, false, &mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn write_small_single_segment() {
        let mut out = Vec::new();
        write_content_size(Some(42), true, &mut out).unwrap();
        assert_eq!(out, [42]);
    }

    #[test]
    fn write_small_non_single_segment_writes_nothing() {
        // C reference: multi-segment frames encode a small size as FCS 0
        // (unknown), leaving the field absent.
        let mut out = Vec::new();
        write_content_size(Some(42), false, &mut out).unwrap();
        assert!(out.is_empty());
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
    fn write_four_byte_includes_max_four_byte_value() {
        let mut out = Vec::new();
        write_content_size(Some(0xFFFF_FFFE), false, &mut out).unwrap();
        assert_eq!(out, 0xFFFF_FFFEu32.to_le_bytes());
    }

    #[test]
    fn write_eight_byte_at_u32_max() {
        let mut out = Vec::new();
        write_content_size(Some(0xFFFF_FFFF), false, &mut out).unwrap();
        assert_eq!(out, 0xFFFF_FFFFu64.to_le_bytes());
    }

    #[test]
    fn write_eight_byte() {
        let mut out = Vec::new();
        write_content_size(Some(u64::MAX), false, &mut out).unwrap();
        assert_eq!(out, u64::MAX.to_le_bytes());
    }
}
