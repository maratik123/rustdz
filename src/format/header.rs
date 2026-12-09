//! Frame header parsing and serialization.

use crate::Error;

#[cfg(test)]
use std::assert_matches;

use super::checksum::checksum_flag;
use super::content_size::{content_size_fcs, parse_content_size, write_content_size};
use super::read_fixed_le;

/// Frame header fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameHeader {
    /// Minimum memory buffer size required to decompress the frame.
    pub window_size: u64,
    /// Whether the frame is a single segment.
    pub single_segment: bool,
    /// Whether a content checksum is present at the end of the frame.
    pub checksum: bool,
    /// Original uncompressed size, if known.
    pub content_size: Option<u64>,
    /// Dictionary ID, if present.
    pub dict_id: Option<u32>,
}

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

/// Serializes `header` into `out`.
///
/// `window_size` must be representable as `base + mantissa * (base >> 3)` with
/// `base = 1 << ilog2(window_size)` and `mantissa <= 7`; otherwise an error is returned.
/// `single_segment` with a content size >= 256 is allowed (FCS > 0).
///
/// # Errors
/// Returns an error if the header cannot be encoded.
pub fn write_header(header: &FrameHeader, out: &mut Vec<u8>) -> Result<(), Error> {
    if header.single_segment {
        let Some(size) = header.content_size else {
            return Err(Error::InvalidHeader);
        };
        if header.window_size != size {
            return Err(Error::InvalidHeader);
        }
    } else {
        if !(1024..=(1u64 << 41) + 7 * (1u64 << 38)).contains(&header.window_size) {
            return Err(Error::InvalidHeader);
        }
        let window_log = header.window_size.ilog2();
        let window_base = 1u64 << window_log;
        let mantissa_raw = header.window_size - window_base;
        if !mantissa_raw.is_multiple_of(window_base >> 3) || mantissa_raw / (window_base >> 3) > 7 {
            return Err(Error::InvalidHeader);
        }
        if let Some(size) = header.content_size
            && size < 256
        {
            return Err(Error::InvalidHeader);
        }
    }

    let fcs_code = content_size_fcs(header.content_size);
    let dict_code = match header.dict_id {
        None | Some(0) => 0,
        Some(id) if id < 256 => 1,
        Some(id) if id < 65536 => 2,
        Some(_) => 3,
    };

    let descriptor = dict_code
        | (u8::from(header.checksum) << 2)
        | (u8::from(header.single_segment) << 5)
        | (fcs_code << 6);
    out.push(descriptor);

    if !header.single_segment {
        let window_log = header.window_size.ilog2();
        let window_base = 1u64 << window_log;
        let mantissa = (header.window_size - window_base) / (window_base >> 3);
        if mantissa > 7 {
            return Err(Error::InvalidHeader);
        }
        out.push(
            u8::try_from(window_log - 10).map_err(Error::InvalidHeaderConversion)? << 3
                | u8::try_from(mantissa).map_err(Error::InvalidHeaderConversion)?,
        );
    }

    match header.dict_id {
        None | Some(0) => {}
        Some(id) if id < 256 => out.push(u8::try_from(id).map_err(Error::InvalidHeaderConversion)?),
        Some(id) if id < 65536 => {
            out.extend_from_slice(
                &u16::try_from(id)
                    .map_err(Error::InvalidHeaderConversion)?
                    .to_le_bytes(),
            );
        }
        Some(id) => out.extend_from_slice(&id.to_le_bytes()),
    }

    write_content_size(header.content_size, header.single_segment, out)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn header_non_single(
        window_size: u64,
        content_size: Option<u64>,
        dict_id: Option<u32>,
        checksum: bool,
    ) -> FrameHeader {
        FrameHeader {
            window_size,
            single_segment: false,
            checksum,
            content_size,
            dict_id,
        }
    }

    #[test]
    fn roundtrip_minimal() {
        let h = header_non_single(1 << 20, None, None, false);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed, h);
    }

    #[test]
    fn roundtrip_with_content_size_and_checksum() {
        let h = header_non_single(1 << 20, Some(1 << 20), None, true);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed, h);
    }

    #[test]
    fn roundtrip_with_dict_id() {
        for id in [1u32, 255, 256, 65535, 65536, 0xFFFF_FFFF] {
            let h = header_non_single(1 << 20, None, Some(id), false);
            let mut out = Vec::new();
            write_header(&h, &mut out).unwrap();
            let (parsed, rest) = parse_header(&out).unwrap();
            assert_eq!(rest, []);
            assert_eq!(parsed, h);
        }
    }

    #[test]
    fn roundtrip_single_segment() {
        let h = FrameHeader {
            window_size: 42,
            single_segment: true,
            checksum: false,
            content_size: Some(42),
            dict_id: None,
        };
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed, h);
    }

    #[test]
    fn roundtrip_single_segment_large_size() {
        let h = FrameHeader {
            window_size: 300,
            single_segment: true,
            checksum: false,
            content_size: Some(300),
            dict_id: None,
        };
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed, h);
    }

    #[test]
    fn write_rejects_single_segment_window_size_mismatch() {
        let h = FrameHeader {
            window_size: 100,
            single_segment: true,
            checksum: false,
            content_size: Some(42),
            dict_id: None,
        };
        let mut out = Vec::new();
        assert_matches!(write_header(&h, &mut out), Err(Error::InvalidHeader));
    }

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
    fn write_rejects_single_segment_without_size() {
        let h = FrameHeader {
            window_size: 0,
            single_segment: true,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut out = Vec::new();
        assert_matches!(write_header(&h, &mut out), Err(Error::InvalidHeader));
    }

    #[test]
    fn write_rejects_small_size_non_single_segment() {
        let h = header_non_single(1 << 20, Some(42), None, false);
        let mut out = Vec::new();
        assert_matches!(write_header(&h, &mut out), Err(Error::InvalidHeader));
    }

    #[test]
    fn write_rejects_non_representable_window() {
        let h = header_non_single(1025, None, None, false);
        let mut out = Vec::new();
        assert_matches!(write_header(&h, &mut out), Err(Error::InvalidHeader));
    }

    #[test]
    fn write_rejects_tiny_window() {
        let h = header_non_single(100, None, None, false);
        let mut out = Vec::new();
        assert_matches!(write_header(&h, &mut out), Err(Error::InvalidHeader));
    }

    #[test]
    fn write_rejects_oversized_window() {
        let h = header_non_single((1u64 << 41) + 8 * (1u64 << 38), None, None, false);
        let mut out = Vec::new();
        assert_matches!(write_header(&h, &mut out), Err(Error::InvalidHeader));
    }

    #[test]
    fn parse_consumes_only_header_bytes() {
        let h = header_non_single(1 << 20, Some(1 << 20), Some(7), true);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let mut full = out.clone();
        full.extend_from_slice(&[0xAA, 0xBB]);
        let (parsed, rest) = parse_header(&full).unwrap();
        assert_eq!(rest, [0xAA, 0xBB]);
        assert_eq!(parsed, h);
    }
}
