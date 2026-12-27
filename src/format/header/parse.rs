//! Frame header parsing.

use crate::error::Error;
use std::num::NonZeroU32;

use super::super::checksum::checksum_flag;
use super::super::content_size::parse::parse_content_size;
use super::FrameHeader;

use crate::format::{read_fixed_le8, read_fixed_le16, read_fixed_le32};
#[cfg(test)]
use std::assert_matches;

/// C reference `ZSTD_WINDOWLOG_MAX`: 31 on 64-bit, 30 on 32-bit.
const WINDOWLOG_MAX: u32 = if cfg!(target_pointer_width = "64") {
    31
} else {
    30
};

/// Parses a frame header from `bytes` (starting at the frame header descriptor byte).
///
/// Returns the parsed header and the remaining bytes. `single_segment` with FCS > 0
/// is accepted (the FCS field is read regardless of the single-segment flag).
///
/// # Errors
/// Returns an error if the bytes are too short or malformed.
pub fn parse_header(bytes: &[u8]) -> Result<(FrameHeader, &[u8]), Error> {
    let (&[descriptor], bytes) = bytes.split_first_chunk().ok_or(Error::InvalidHeader)?;
    if descriptor & 0x08 != 0 {
        return Err(Error::InvalidHeader);
    }
    let dict_code = descriptor & 0x03;
    let checksum = checksum_flag(descriptor);
    let single_segment = (descriptor >> 5) & 1 == 1;
    let fcs_id = descriptor >> 6;

    let (mut window_size, bytes) = if single_segment {
        (0u64, bytes)
    } else {
        let ([wl], bytes) = bytes.split_first_chunk().ok_or(Error::InvalidHeader)?;
        let window_log = 10 + u32::from(wl >> 3);
        if window_log > WINDOWLOG_MAX {
            return Err(Error::InvalidHeader);
        }
        let window_base = 1u64 << window_log;
        (
            window_base + (window_base >> 3) * u64::from(wl & 0x07),
            bytes,
        )
    };
    let (dict_id, bytes) = match dict_code {
        0 => (None, bytes),
        1 => {
            let (v, rest) = read_fixed_le8(bytes).ok_or(Error::InvalidHeader)?;
            (NonZeroU32::new(u32::from(v)), rest)
        }
        2 => {
            let (v, rest) = read_fixed_le16(bytes).ok_or(Error::InvalidHeader)?;
            (NonZeroU32::new(u32::from(v)), rest)
        }
        3 => {
            let (v, rest) = read_fixed_le32(bytes).ok_or(Error::InvalidHeader)?;
            (NonZeroU32::new(v), rest)
        }
        _ => return Err(Error::InvalidHeader),
    };

    let (content_size, bytes) = parse_content_size(single_segment, fcs_id, bytes)?;

    if single_segment {
        window_size = content_size.ok_or(Error::InvalidHeader)?;
    }

    Ok((
        FrameHeader {
            window_size,
            single_segment,
            checksum,
            content_size,
            dict_id,
        },
        bytes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rejects_reserved_bit() {
        let bytes = [0x08, 0x00];
        assert_matches!(parse_header(&bytes), Err(Error::InvalidHeader));
    }

    #[test]
    fn parse_rejects_short() {
        assert_matches!(parse_header(&[]), Err(Error::InvalidHeader));
        assert_matches!(parse_header(&[0x00]), Err(Error::InvalidHeader)); // missing window descriptor
    }

    #[test]
    fn parse_rejects_window_log_above_max() {
        // Window descriptor encodes windowLog 32..=41, above ZSTD_WINDOWLOG_MAX
        // on both 64-bit (31) and 32-bit (30).
        for window_log in 32..=41u32 {
            let bytes = [0x00, u8::try_from((window_log - 10) << 3).unwrap()];
            assert_matches!(
                parse_header(&bytes),
                Err(e) if matches!(e, Error::InvalidHeader)
                    && e.to_string() == "invalid frame header"
            );
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn parse_accepts_window_log_31() {
        let bytes = [0x00, u8::try_from((31 - 10) << 3).unwrap()];
        let (parsed, rest) = parse_header(&bytes).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed.window_size, 1u64 << 31);
    }

    #[cfg(target_pointer_width = "32")]
    #[test]
    fn parse_rejects_window_log_31() {
        let bytes = [0x00, u8::try_from((31 - 10) << 3).unwrap()];
        assert_matches!(
            parse_header(&bytes),
            Err(e) if matches!(e, Error::InvalidHeader)
                && e.to_string() == "invalid frame header"
        );
    }
}
