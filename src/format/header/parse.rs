//! Frame header parsing.

use crate::error::Error;

use super::super::checksum::checksum_flag;
use super::super::content_size::parse::parse_content_size;
use super::super::read_fixed_le;
use super::FrameHeader;

#[cfg(test)]
use std::assert_matches;

/// Parses a frame header from `bytes` (starting at the frame header descriptor byte).
///
/// Returns the parsed header and the remaining bytes. `single_segment` with FCS > 0
/// is accepted (the FCS field is read regardless of the single-segment flag).
///
/// # Errors
/// Returns an error if the bytes are too short or malformed.
pub fn parse_header(bytes: &[u8]) -> Result<(FrameHeader, &[u8]), Error> {
    let [descriptor, bytes @ ..] = bytes else {
        return Err(Error::InvalidHeader);
    };
    let descriptor = *descriptor;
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
        let [wl, bytes @ ..] = bytes else {
            return Err(Error::InvalidHeader);
        };
        let window_log = 10 + u32::from(wl >> 3);
        let window_base = 1u64 << window_log;
        (
            window_base + (window_base >> 3) * u64::from(wl & 0x07),
            bytes,
        )
    };
    let (dict_id, bytes) = match dict_code {
        0 => (None, bytes),
        1 => {
            let Some((v, rest)) = read_fixed_le::<1>(bytes) else {
                return Err(Error::InvalidHeader);
            };
            (
                Some(u32::try_from(v).map_err(|_| Error::InvalidHeader)?),
                rest,
            )
        }
        2 => {
            let Some((v, rest)) = read_fixed_le::<2>(bytes) else {
                return Err(Error::InvalidHeader);
            };
            (
                Some(u32::try_from(v).map_err(|_| Error::InvalidHeader)?),
                rest,
            )
        }
        3 => {
            let Some((v, rest)) = read_fixed_le::<4>(bytes) else {
                return Err(Error::InvalidHeader);
            };
            (
                Some(u32::try_from(v).map_err(|_| Error::InvalidHeader)?),
                rest,
            )
        }
        _ => return Err(Error::InvalidHeader),
    };

    let (content_size, bytes) = parse_content_size(single_segment, fcs_id, bytes)?;

    if single_segment {
        let Some(size) = content_size else {
            return Err(Error::InvalidHeader);
        };
        window_size = size;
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
}
