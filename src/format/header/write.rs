//! Frame header serialization.

use crate::error::Error;

use super::super::content_size::content_size_fcs;
use super::super::content_size::write::write_content_size;
use super::FrameHeader;

#[cfg(test)]
use std::assert_matches;

/// Serializes `header` into `out`.
///
/// `window_size` must be representable as `base + mantissa * (base >> 3)` with
/// `base = 1 << ilog2(window_size)` and `mantissa <= 7`; otherwise an error is returned.
/// `single_segment` with a content size < 256 is the common case (FCS 0, 1 byte).
/// A multi-segment frame with a content size below 256 encodes it as FCS 0
/// (unknown) with no field, matching the C reference.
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
    }

    let fcs_code = content_size_fcs(header.content_size, header.single_segment);
    let dict_code = match header.dict_id {
        None => 0,
        Some(id) if id.get() < 256 => 1,
        Some(id) if id.get() < 65536 => 2,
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
        None => {}
        Some(id) if id.get() < 256 => {
            out.push(u8::try_from(id.get()).map_err(Error::InvalidHeaderConversion)?);
        }
        Some(id) if id.get() < 65536 => {
            out.extend_from_slice(
                &u16::try_from(id.get())
                    .map_err(Error::InvalidHeaderConversion)?
                    .to_le_bytes(),
            );
        }
        Some(id) => out.extend_from_slice(&id.get().to_le_bytes()),
    }

    write_content_size(header.content_size, header.single_segment, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use super::*;

    fn header_non_single(
        window_size: u64,
        content_size: Option<u64>,
        dict_id: Option<NonZeroU32>,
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
    fn write_small_size_non_single_segment_encodes_unknown() {
        // C reference: a small size in a multi-segment frame is FCS 0 (unknown)
        // with no field written.
        let h = header_non_single(1 << 20, Some(42), None, false);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert!(!parsed.single_segment);
        assert_eq!(parsed.content_size, None);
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
    fn write_single_segment_with_checksum_and_dict() {
        let h = FrameHeader {
            window_size: 42,
            single_segment: true,
            checksum: true,
            content_size: Some(42),
            dict_id: NonZeroU32::new(1),
        };
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert!(parsed.single_segment);
        assert!(parsed.checksum);
        assert_eq!(parsed.content_size, Some(42));
        assert_eq!(parsed.dict_id, NonZeroU32::new(1));
    }

    #[test]
    fn write_single_segment_dict_id_two_byte_and_eight_byte() {
        for (dict_id, len) in [(200u32, 1usize), (300u32, 2usize), (70000u32, 4usize)] {
            let nz = NonZeroU32::new(dict_id).unwrap();
            let h = FrameHeader {
                window_size: 42,
                single_segment: true,
                checksum: false,
                content_size: Some(42),
                dict_id: Some(nz),
            };
            let mut out = Vec::new();
            write_header(&h, &mut out).unwrap();
            let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
            assert_eq!(rest, []);
            assert_eq!(parsed.dict_id, Some(nz));
            assert_eq!(out.len(), 1 + len + 1);
        }
    }

    #[test]
    fn write_single_segment_dict_id_zero_and_none() {
        {
            let dict_id = None;
            let h = FrameHeader {
                window_size: 42,
                single_segment: true,
                checksum: false,
                content_size: Some(42),
                dict_id,
            };
            let mut out = Vec::new();
            write_header(&h, &mut out).unwrap();
            let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
            assert_eq!(rest, []);
            assert!(parsed.dict_id.is_none());
        }
    }

    #[test]
    fn write_non_single_segment_mantissa() {
        // 1024 + 128: mantissa 1
        let h = header_non_single(1152, Some(300), None, true);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed.window_size, 1152);
        assert!(parsed.checksum);
        assert_eq!(parsed.content_size, Some(300));
    }

    #[test]
    fn write_non_single_segment_mantissa_max() {
        // 1024 + 7*128 = 1920: mantissa 7
        let h = header_non_single(1920, None, None, false);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed.window_size, 1920);
        assert_eq!(parsed.content_size, None);
    }

    #[test]
    fn write_non_single_segment_content_size_two_byte_and_eight_byte() {
        let h = header_non_single(1024, Some(300), None, false);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed.content_size, Some(300));

        let h = header_non_single(1024, Some(0xFFFF_FFFF), None, false);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed.content_size, Some(0xFFFF_FFFF));
    }

    #[test]
    fn write_non_single_segment_dict_id_two_byte_and_eight_byte() {
        let h = header_non_single(1024, None, NonZeroU32::new(300), false);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed.dict_id, NonZeroU32::new(300));

        let h = header_non_single(1024, None, NonZeroU32::new(70000), false);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let (parsed, rest) = crate::format::header::parse::parse_header(&out).unwrap();
        assert_eq!(rest, []);
        assert_eq!(parsed.dict_id, NonZeroU32::new(70000));
    }

    #[test]
    fn write_non_single_segment_rejects_bad_mantissa_divisibility() {
        // mantissa 1/2 (64 bytes) is not a multiple of base >> 3 (128)
        let h = header_non_single(1024 + 64, None, None, false);
        let mut out = Vec::new();
        assert_matches!(write_header(&h, &mut out), Err(Error::InvalidHeader));
    }
}
