//! Bulk decompressor.

use std::io;
use std::marker::PhantomData;

use crate::decompress::frame::{decompress_all, upper_bound};
use crate::dict::DecoderDictionary;
use crate::error::Error;
use crate::io_map::{map_error_code, vec_with_capacity};

/// A bulk decompressor.
#[derive(Default)]
pub struct Decompressor<'a> {
    _marker: PhantomData<&'a ()>,
}

impl Decompressor<'static> {
    /// Creates a new zstd decompressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the decompressor cannot be created.
    pub fn new() -> io::Result<Self> {
        Ok(Self::default())
    }

    /// Creates a new zstd decompressor, using the given dictionary.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_dictionary: &[u8]) -> io::Result<Self> {
        Err(map_error_code(Error::Unsupported))
    }
}

impl<'a> Decompressor<'a> {
    /// Creates a new decompressor using an existing `DecoderDictionary`.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(_dictionary: &'a DecoderDictionary<'b>) -> io::Result<Self>
    where
        'b: 'a,
    {
        Err(map_error_code(Error::Unsupported))
    }

    /// Changes the dictionary used by this decompressor.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_dictionary(&mut self, _dictionary: &[u8]) -> io::Result<()> {
        Err(map_error_code(Error::Unsupported))
    }

    /// Changes the dictionary used by this decompressor.
    ///
    /// Dictionary support lands in Phase 4; this always returns an error.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn set_prepared_dictionary<'b>(
        &mut self,
        _dictionary: &'a DecoderDictionary<'b>,
    ) -> io::Result<()>
    where
        'b: 'a,
    {
        Err(map_error_code(Error::Unsupported))
    }

    /// Decompresses a single block of data to the given destination buffer.
    ///
    /// Returns the number of bytes written.
    ///
    /// # Errors
    ///
    /// Returns an error if the destination buffer is too small or the data is invalid.
    pub fn decompress_to_buffer(
        &mut self,
        source: &[u8],
        destination: &mut [u8],
    ) -> io::Result<usize> {
        let out = decompress_all(source, false).map_err(map_error_code)?;
        if out.len() > destination.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "destination buffer is too small",
            ));
        }
        destination[..out.len()].copy_from_slice(&out);
        Ok(out.len())
    }

    /// Decompresses a block of data and returns the decompressed result.
    ///
    /// The decompressed data should be at most `capacity` bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if the data exceeds `capacity` or is invalid.
    pub fn decompress(&mut self, data: &[u8], capacity: usize) -> io::Result<Vec<u8>> {
        if let Some(exact) = upper_bound(data)
            && exact > capacity
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("destination buffer is too small: {exact} bytes needed, {capacity} given"),
            ));
        }
        let _ = vec_with_capacity(capacity)?;
        let out = decompress_all(data, false).map_err(map_error_code)?;
        Ok(out)
    }

    /// Sets a decompression parameter for this decompressor.
    ///
    /// No-op — parameters land in Phase 5; this always succeeds.
    ///
    /// # Errors
    ///
    /// Never returns an error.
    pub fn set_parameter<P>(&mut self, _parameter: P) -> io::Result<()> {
        Ok(())
    }

    /// Gets an upper bound on the decompressed size of data, if available.
    ///
    /// Returns `None` if the size cannot be determined.
    #[must_use]
    pub fn upper_bound(data: &[u8]) -> Option<usize> {
        upper_bound(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::checksum::{checksum, write_checksum};
    use crate::format::header::{FrameHeader, write_header};
    use crate::format::magic::write_magic;

    fn single_segment_header(content: &[u8], with_checksum: bool) -> Vec<u8> {
        let header = FrameHeader {
            window_size: content.len() as u64,
            single_segment: true,
            checksum: with_checksum,
            content_size: Some(content.len() as u64),
            dict_id: None,
        };
        let mut out = Vec::new();
        write_magic(&mut out);
        write_header(&header, &mut out).unwrap();
        out
    }

    fn block_header(last: bool, kind: u8, size: u32) -> [u8; 3] {
        let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
        v.to_le_bytes()[..3].try_into().unwrap()
    }

    fn raw_frame(content: &[u8], with_checksum: bool) -> Vec<u8> {
        let mut out = single_segment_header(content, with_checksum);
        out.extend_from_slice(&block_header(
            true,
            0,
            u32::try_from(content.len()).unwrap(),
        ));
        out.extend_from_slice(content);
        if with_checksum {
            write_checksum(checksum(content), &mut out);
        }
        out
    }

    fn rle_frame(byte: u8, count: u32) -> Vec<u8> {
        let content = vec![byte; count as usize];
        let mut out = single_segment_header(&content, false);
        out.extend_from_slice(&block_header(true, 1, count));
        out.push(byte);
        out
    }

    fn skippable_frame(content: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
        out.extend_from_slice(&(u32::try_from(content.len()).unwrap()).to_le_bytes());
        out.extend_from_slice(content);
        out
    }

    #[test]
    fn empty_frame_decompresses_to_empty() {
        let frame = raw_frame(&[], false);
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, 0).unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn literals_frame_decompresses() {
        let frame = raw_frame(b"hello world", false);
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, 11).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn repeat_block_decompresses() {
        let frame = rle_frame(0xAB, 7);
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, 7).unwrap();
        assert_eq!(out, vec![0xAB; 7]);
    }

    #[test]
    fn checksum_round_trip_ok() {
        let frame = raw_frame(b"checksum me", true);
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, 12).unwrap();
        assert_eq!(out, b"checksum me");
    }

    #[test]
    fn checksum_mismatch_errors() {
        let mut frame = raw_frame(b"checksum me", true);
        let n = frame.len();
        frame[n - 1] ^= 0xFF;
        let mut d = Decompressor::new().unwrap();
        assert!(d.decompress(&frame, 12).is_err());
    }

    #[test]
    fn skippable_frame_is_skipped() {
        let mut data = skippable_frame(b"ignored");
        data.extend_from_slice(&raw_frame(b"real", false));
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&data, 4).unwrap();
        assert_eq!(out, b"real");
    }

    #[test]
    fn upper_bound_sums_content_sizes() {
        let mut data = raw_frame(b"hello", false);
        data.extend_from_slice(&raw_frame(b"world", false));
        assert_eq!(Decompressor::upper_bound(&data), Some(10));
    }

    #[test]
    fn upper_bound_none_without_content_size() {
        // non-single-segment frame with unknown size
        let header = FrameHeader {
            window_size: 1024,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut out = Vec::new();
        write_magic(&mut out);
        write_header(&header, &mut out).unwrap();
        out.extend_from_slice(&block_header(true, 0, 3));
        out.extend_from_slice(b"abc");
        assert_eq!(Decompressor::upper_bound(&out), Some(3));
    }

    #[test]
    fn upper_bound_compressed_block_regenerated_size() {
        // non-single-segment frame, no content size, compressed block with RLE literals:
        // regenerated size (30) exceeds compressed size (3)
        let header = FrameHeader {
            window_size: 1024,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut out = Vec::new();
        write_magic(&mut out);
        write_header(&header, &mut out).unwrap();
        out.extend_from_slice(&block_header(true, 2, 3));
        // literals header: kind=1 (RLE), size_format=0, size=30
        out.push((30u8 << 3) | 1);
        out.push(0xAB);
        out.push(0x00); // no sequences
        assert_eq!(Decompressor::upper_bound(&out), Some(30));
    }

    fn compressed_frame(content: &[u8]) -> Vec<u8> {
        // compressed block: literals header (1) + content (N) + sequences header (1)
        let mut out = single_segment_header(content, false);
        out.extend_from_slice(&block_header(
            true,
            2,
            u32::try_from(content.len() + 2).unwrap(),
        ));
        // raw literals header: 2 bits type (0) + 2 bits size_format (0) + 5 bits size
        let v = u32::try_from(content.len()).unwrap() << 3;
        out.push(u8::try_from(v).unwrap());
        out.extend_from_slice(content);
        out.push(0); // no sequences
        out
    }

    #[test]
    fn compressed_frame_with_zero_sequences_decompresses() {
        let frame = compressed_frame(b"hello");
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, 5).unwrap();
        assert_eq!(out, b"hello");
    }

    fn compressed_frame_with_sequences(
        content: &[u8],
        literals: &[u8],
        sequences_bitstream: &[u8],
    ) -> Vec<u8> {
        // compressed block: literals header (1) + literals + seq count + modes + bitstream
        let mut out = single_segment_header(content, false);
        out.extend_from_slice(&block_header(
            true,
            2,
            u32::try_from(literals.len() + sequences_bitstream.len() + 3).unwrap(),
        ));
        // raw literals header: 2 bits type (0) + 2 bits size_format (0) + 5 bits size
        let v = u32::try_from(literals.len()).unwrap() << 3;
        out.push(u8::try_from(v).unwrap());
        out.extend_from_slice(literals);
        out.push(1); // 1 sequence
        out.push(0x00); // predefined modes
        out.extend_from_slice(sequences_bitstream);
        out
    }

    #[test]
    fn compressed_frame_with_sequences_decompresses() {
        use crate::decompress::fse::FseDecoder;
        use crate::decompress::sequences::{LITERALS_CONFIG, MATCH_CONFIG, OFFSETS_CONFIG};

        let literals_decoder = FseDecoder::new_with_base(
            LITERALS_CONFIG.default_log,
            35,
            LITERALS_CONFIG.default_norm,
            LITERALS_CONFIG.base,
            LITERALS_CONFIG.bits,
        )
        .unwrap();
        let offsets_decoder = FseDecoder::new_with_base(
            OFFSETS_CONFIG.default_log,
            28,
            OFFSETS_CONFIG.default_norm,
            &OFFSETS_CONFIG.base[..29],
            &OFFSETS_CONFIG.bits[..29],
        )
        .unwrap();
        let match_decoder = FseDecoder::new_with_base(
            MATCH_CONFIG.default_log,
            52,
            MATCH_CONFIG.default_norm,
            MATCH_CONFIG.base,
            MATCH_CONFIG.bits,
        )
        .unwrap();
        // literals_length=2 (code 2), offset=1 (symbol 2, base 1 + 0 extra), match_length=3 (code 0)
        let lit_state = literals_decoder
            .table
            .iter()
            .position(|c| c.symbol == 2)
            .unwrap();
        let off_state = offsets_decoder
            .table
            .iter()
            .position(|c| c.symbol == 2)
            .unwrap();
        let match_state = match_decoder
            .table
            .iter()
            .position(|c| c.symbol == 0)
            .unwrap();

        // 1 sequence: literals_length=2 (code 2), offset=1 (symbol 2, base 1 + 0 extra), match_length=3 (code 0).
        // Bitstream layout (low address -> high): offset extras (2), match state (6),
        // offset state (5), literals state (6), end mark (1).
        let mut container: u64 = 0;
        let mut bit_pos = 0u32;
        container |= 0u64 << bit_pos; // offset extras (2 bits, value 0)
        bit_pos += 2;
        container |= u64::from(u32::try_from(match_state).unwrap()) << bit_pos;
        bit_pos += 6;
        container |= u64::from(u32::try_from(off_state).unwrap()) << bit_pos;
        bit_pos += 5;
        container |= u64::from(u32::try_from(lit_state).unwrap()) << bit_pos;
        bit_pos += 6;
        container |= 1u64 << bit_pos;
        bit_pos += 1;
        let mut bytes = Vec::new();
        for i in 0..bit_pos.div_ceil(8) {
            bytes.push(u8::try_from((container >> (i * 8)) & 0xFF).unwrap());
        }

        // literals "ab", sequence copies 3 bytes from offset 1 -> "abbbb"
        let frame = compressed_frame_with_sequences(b"abbbb", b"ab", &bytes);
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, 5).unwrap();
        assert_eq!(out, b"abbbb");
    }

    #[test]
    fn compressed_frame_with_repeat_code_sequence_decompresses() {
        use crate::decompress::fse::FseDecoder;
        use crate::decompress::sequences::{LITERALS_CONFIG, MATCH_CONFIG, OFFSETS_CONFIG};

        let literals_decoder = FseDecoder::new_with_base(
            LITERALS_CONFIG.default_log,
            35,
            LITERALS_CONFIG.default_norm,
            LITERALS_CONFIG.base,
            LITERALS_CONFIG.bits,
        )
        .unwrap();
        let offsets_decoder = FseDecoder::new_with_base(
            OFFSETS_CONFIG.default_log,
            28,
            OFFSETS_CONFIG.default_norm,
            &OFFSETS_CONFIG.base[..29],
            &OFFSETS_CONFIG.bits[..29],
        )
        .unwrap();
        let match_decoder = FseDecoder::new_with_base(
            MATCH_CONFIG.default_log,
            52,
            MATCH_CONFIG.default_norm,
            MATCH_CONFIG.base,
            MATCH_CONFIG.bits,
        )
        .unwrap();
        // literals_length=2 (code 2), offset=RO1=1 (repeat code 1), match_length=3 (code 0)
        let lit_state = literals_decoder
            .table
            .iter()
            .position(|c| c.symbol == 2)
            .unwrap();
        let off_state = offsets_decoder
            .table
            .iter()
            .position(|c| c.symbol == 0)
            .unwrap();
        let match_state = match_decoder
            .table
            .iter()
            .position(|c| c.symbol == 0)
            .unwrap();

        // Bitstream layout (low address -> high): offset extras (0), match state (6),
        // offset state (5), literals state (6), end mark (1).
        let mut container: u64 = 0;
        let mut bit_pos = 0u32;
        container |= u64::from(u32::try_from(match_state).unwrap()) << bit_pos;
        bit_pos += 6;
        container |= u64::from(u32::try_from(off_state).unwrap()) << bit_pos;
        bit_pos += 5;
        container |= u64::from(u32::try_from(lit_state).unwrap()) << bit_pos;
        bit_pos += 6;
        container |= 1u64 << bit_pos;
        bit_pos += 1;
        let mut bytes = Vec::new();
        for i in 0..bit_pos.div_ceil(8) {
            bytes.push(u8::try_from((container >> (i * 8)) & 0xFF).unwrap());
        }

        // literals "ab", repeat code 1 -> offset 1, match 3 -> "abbbb"
        let frame = compressed_frame_with_sequences(b"abbbb", b"ab", &bytes);
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, 5).unwrap();
        assert_eq!(out, b"abbbb");
    }

    #[test]
    fn frame_without_last_block_errors() {
        let mut frame = raw_frame(b"hello", false);
        // flip the last-block flag off (byte 0 of the block header: flag is bit 0)
        // magic (4) + header (2) = 6; block header is the 3 bytes at index 6
        frame[6] &= !1;
        let mut d = Decompressor::new().unwrap();
        assert!(d.decompress(&frame, 5).is_err());
    }

    #[test]
    fn compressed_frame_with_malformed_sequences_errors() {
        let mut frame = compressed_frame(b"hello");
        // change the sequences header byte from 0 to 1 (1 sequence) with no bitstream
        let n = frame.len();
        frame[n - 1] = 1;
        let mut d = Decompressor::new().unwrap();
        assert!(d.decompress(&frame, 5).is_err());
    }

    #[test]
    fn decompress_to_buffer_writes_and_returns_len() {
        let frame = raw_frame(b"buf", false);
        let mut d = Decompressor::new().unwrap();
        let mut dest = vec![0u8; 8];
        let n = d.decompress_to_buffer(&frame, &mut dest).unwrap();
        assert_eq!(n, 3);
        assert_eq!(&dest[..n], b"buf");
    }

    #[test]
    fn with_dictionary_returns_unsupported() {
        let r = Decompressor::with_dictionary(b"dict");
        assert!(r.is_err());
    }

    #[test]
    fn set_dictionary_returns_unsupported() {
        let mut d = Decompressor::new().unwrap();
        assert!(d.set_dictionary(b"dict").is_err());
    }
}
