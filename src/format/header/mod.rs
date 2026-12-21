//! Frame header parsing and serialization.

use core::num::NonZeroU32;

pub mod parse;
pub mod write;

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
    pub dict_id: Option<NonZeroU32>,
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU32;

    use super::parse::parse_header;
    use super::write::write_header;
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
            let nz = core::num::NonZeroU32::new(id).unwrap();
            let h = header_non_single(1 << 20, None, Some(nz), false);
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
    fn parse_consumes_only_header_bytes() {
        let h = header_non_single(1 << 20, Some(1 << 20), core::num::NonZeroU32::new(7), true);
        let mut out = Vec::new();
        write_header(&h, &mut out).unwrap();
        let mut full = out.clone();
        full.extend_from_slice(&[0xAA, 0xBB]);
        let (parsed, rest) = parse_header(&full).unwrap();
        assert_eq!(rest, [0xAA, 0xBB]);
        assert_eq!(parsed, h);
    }
}
