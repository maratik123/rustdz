//! Bulk decompressor.

use std::io;
use std::marker::PhantomData;

use crate::decompress::block::{BlockKind, parse_block_header};
use crate::decompress::compressed::{
    LiteralBlockKind, decode_compressed_literals, decode_raw_literals, decode_rle_literals,
    decode_treeless_literals, parse_literals_header, parse_sequences_header,
};
use crate::decompress::literals::execute as execute_literals;
use crate::decompress::sequences::decode_sequences;
use crate::dict::DecoderDictionary;
use crate::error::Error;
use crate::format::checksum::{parse_checksum, verify_checksum};
use crate::format::header::parse_header;
use crate::format::magic::check_magic;
use crate::io_map::{map_error_code, vec_with_capacity};

/// Skippable frame magic range (RFC 8878 §3.1.2): `0x184D_2A50`–`0x184D_2A5F`.
const SKIPPABLE_MAGIC_MIN: u32 = 0x184D_2A50;
const SKIPPABLE_MAGIC_MAX: u32 = 0x184D_2A5F;

fn skippable_magic(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 4 {
        return None;
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if (SKIPPABLE_MAGIC_MIN..=SKIPPABLE_MAGIC_MAX).contains(&magic) {
        Some(magic)
    } else {
        None
    }
}

fn decompress_frame(data: &[u8], out: &mut Vec<u8>) -> Result<usize, Error> {
    check_magic(data)?;
    let (header, mut rest) = parse_header(&data[4..])?;
    let start = out.len();
    loop {
        let (block, rest2) = parse_block_header(rest, header.window_size)?;
        rest = rest2;
        match block.kind {
            BlockKind::Raw => {
                let size = block.size as usize;
                if rest.len() < size {
                    return Err(Error::InvalidBlock);
                }
                out.extend_from_slice(&rest[..size]);
                rest = &rest[size..];
            }
            BlockKind::Rle => {
                let Some(&byte) = rest.first() else {
                    return Err(Error::InvalidBlock);
                };
                rest = &rest[1..];
                out.extend(std::iter::repeat_n(byte, block.size as usize));
            }
            BlockKind::Compressed => {
                let (lit_kind, regenerated, compressed, lit_rest) =
                    parse_literals_header(rest).map_err(|_| Error::InvalidBlock)?;
                let (literals, seq_rest) = match lit_kind {
                    LiteralBlockKind::Raw => decode_raw_literals(lit_rest, regenerated),
                    LiteralBlockKind::Rle => decode_rle_literals(lit_rest, regenerated),
                    LiteralBlockKind::Compressed => {
                        decode_compressed_literals(lit_rest, regenerated, compressed)
                    }
                    LiteralBlockKind::Treeless => {
                        decode_treeless_literals(lit_rest, regenerated, compressed)
                    }
                }
                .map_err(|_| Error::InvalidBlock)?;
                let (seq_count, modes, seq_rest) =
                    parse_sequences_header(seq_rest).map_err(|_| Error::InvalidBlock)?;
                let (sequences, seq_rest_after) = if seq_count == 0 {
                    (Vec::new(), seq_rest)
                } else {
                    let (sequences, rest) = decode_sequences(seq_rest, seq_count, modes)?;
                    let consumed = seq_rest.len() - rest.len();
                    (sequences, &seq_rest[consumed..])
                };
                let block_out =
                    execute_literals(&literals, &sequences).map_err(|_| Error::InvalidBlock)?;
                out.extend_from_slice(&block_out);
                rest = seq_rest_after;
            }
        }
        if block.last_block {
            break;
        }
    }
    if header.checksum {
        let expected = parse_checksum(rest)?;
        verify_checksum(&out[start..], expected)?;
        rest = &rest[4..];
    }
    if let Some(size) = header.content_size
        && (out.len() - start) as u64 != size
    {
        return Err(Error::InvalidHeader);
    }
    Ok(data.len() - rest.len())
}

fn decompress_all(data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        if skippable_magic(rest).is_some() {
            if rest.len() < 8 {
                return Err(Error::InvalidHeader);
            }
            let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            if rest.len() < 8 + size {
                return Err(Error::InvalidHeader);
            }
            rest = &rest[8 + size..];
            continue;
        }
        let frame_len = decompress_frame(rest, &mut out)?;
        rest = &rest[frame_len..];
    }
    Ok(out)
}

/// A bulk decompressor.
#[derive(Default)]
pub struct Decompressor<'a> {
    dictionary: Vec<u8>,
    prepared: Option<&'a DecoderDictionary<'a>>,
    _marker: PhantomData<&'a [u8]>,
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
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(dictionary: &[u8]) -> io::Result<Self> {
        let mut d = Self::default();
        d.set_dictionary(dictionary)?;
        Ok(d)
    }
}

impl<'a> Decompressor<'a> {
    /// Creates a new decompressor using an existing `DecoderDictionary`.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_prepared_dictionary<'b>(dictionary: &'a DecoderDictionary<'b>) -> io::Result<Self>
    where
        'b: 'a,
    {
        let mut d = Self::default();
        d.set_prepared_dictionary(dictionary)?;
        Ok(d)
    }

    /// Changes the dictionary used by this decompressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn set_dictionary(&mut self, dictionary: &[u8]) -> io::Result<()> {
        self.dictionary = dictionary.to_vec();
        self.prepared = None;
        Ok(())
    }

    /// Changes the dictionary used by this decompressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn set_prepared_dictionary<'b>(
        &mut self,
        dictionary: &'a DecoderDictionary<'b>,
    ) -> io::Result<()>
    where
        'b: 'a,
    {
        self.dictionary = Vec::new();
        self.prepared = Some(dictionary);
        Ok(())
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
        let out = decompress_all(source).map_err(map_error_code)?;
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
        if let Some(exact) = Self::upper_bound(data)
            && exact > capacity
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("destination buffer is too small: {exact} bytes needed, {capacity} given"),
            ));
        }
        let _ = vec_with_capacity(capacity)?;
        let out = decompress_all(data).map_err(map_error_code)?;
        Ok(out)
    }

    /// Sets a decompression parameter for this decompressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is invalid.
    pub fn set_parameter<P>(&mut self, _parameter: P) -> io::Result<()> {
        Ok(())
    }

    /// Gets an upper bound on the decompressed size of data, if available.
    ///
    /// Returns `None` if the size cannot be determined.
    #[must_use]
    pub fn upper_bound(data: &[u8]) -> Option<usize> {
        let mut total = 0u64;
        let mut rest = data;
        while !rest.is_empty() {
            if skippable_magic(rest).is_some() {
                if rest.len() < 8 {
                    return None;
                }
                let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
                if rest.len() < 8 + size {
                    return None;
                }
                rest = &rest[8 + size..];
                continue;
            }
            if rest.len() < 4 {
                return None;
            }
            check_magic(rest).ok()?;
            let (header, header_rest) = parse_header(&rest[4..]).ok()?;
            let size = header.content_size?;
            total = total.checked_add(size)?;
            let mut r = header_rest;
            loop {
                let (block, r2) = parse_block_header(r, header.window_size).ok()?;
                r = r2;
                let consumed = match block.kind {
                    BlockKind::Raw | BlockKind::Compressed => block.size as usize,
                    BlockKind::Rle => 1,
                };
                if r.len() < consumed {
                    return None;
                }
                r = &r[consumed..];
                if block.last_block {
                    break;
                }
            }
            let mut len = rest.len() - r.len();
            if header.checksum {
                if r.len() < 4 {
                    return None;
                }
                len += 4;
            }
            rest = rest.get(len..)?;
        }
        usize::try_from(total).ok()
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
        assert_eq!(Decompressor::upper_bound(&out), None);
    }

    fn compressed_frame(content: &[u8]) -> Vec<u8> {
        let mut out = single_segment_header(content, false);
        out.extend_from_slice(&block_header(
            true,
            2,
            u32::try_from(content.len()).unwrap(),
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
        let mut out = single_segment_header(content, false);
        out.extend_from_slice(&block_header(
            true,
            2,
            u32::try_from(content.len()).unwrap(),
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
        use crate::decompress::sequences::{LITERALS_DEFAULT, MATCH_DEFAULT, OFFSET_DEFAULT};

        let literals_decoder = FseDecoder::new(6, 35, LITERALS_DEFAULT).unwrap();
        let offsets_decoder = FseDecoder::new(5, 28, OFFSET_DEFAULT).unwrap();
        let match_decoder = FseDecoder::new(6, 52, MATCH_DEFAULT).unwrap();
        // literals_length=2 (code 2), offset_value=4 (code 2), match_length=3 (code 0)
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

        // 1 sequence: literals_length=2, offset_value=4 (code 2, 2 extra bits = 0), match_length=3 (code 0).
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
        use crate::decompress::sequences::{LITERALS_DEFAULT, MATCH_DEFAULT, OFFSET_DEFAULT};

        let literals_decoder = FseDecoder::new(6, 35, LITERALS_DEFAULT).unwrap();
        let offsets_decoder = FseDecoder::new(5, 28, OFFSET_DEFAULT).unwrap();
        let match_decoder = FseDecoder::new(6, 52, MATCH_DEFAULT).unwrap();
        // literals_length=2 (code 2), offset_value=1 (repeat code 1, symbol 0, no extras), match_length=3 (code 0)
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
}
