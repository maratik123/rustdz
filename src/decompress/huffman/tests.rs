use crate::decompress::huffman::{
    BitReader, HuffmanDecoder, StreamBitReader, decode_stream, decode_stream_4,
};
use crate::error::Error;
use crate::test_util::{encode_4stream, encode_stream};
use std::assert_matches;

struct MockReader {
    bits: Vec<bool>,
    pos: usize,
}

impl MockReader {
    fn new(bits: &[bool]) -> Self {
        Self {
            bits: bits.to_vec(),
            pos: 0,
        }
    }
}

impl BitReader for MockReader {
    fn read_bits(&mut self, n: u8) -> Option<u32> {
        if self.pos + usize::from(n) > self.bits.len() {
            return None;
        }
        let mut v = 0u32;
        for i in 0..n {
            v = (v << 1) | u32::from(self.bits[self.pos + usize::from(i)]);
        }
        self.pos += usize::from(n);
        Some(v)
    }

    fn peek_bits(&mut self, n: u8) -> Option<u32> {
        if self.pos + usize::from(n) > self.bits.len() {
            return None;
        }
        let mut v = 0u32;
        for i in 0..n {
            v = (v << 1) | u32::from(self.bits[self.pos + usize::from(i)]);
        }
        Some(v)
    }

    fn skip_bits(&mut self, n: u8) -> Option<()> {
        if self.pos + usize::from(n) > self.bits.len() {
            return None;
        }
        self.pos += usize::from(n);
        Some(())
    }
}

fn bits(s: &str) -> Vec<bool> {
    s.chars().map(|c| c == '1').collect()
}

#[test]
fn known_table_decodes_symbols() {
    // RFC 8878 §4.2.1 example: weights [4,3,2,0,1,1], depth 4.
    let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
    // Codes: 0 -> 1, 1 -> 01, 2 -> 001, 4 -> 0000, 5 -> 0001.
    let mut reader = MockReader::new(&bits("10000"));
    assert_eq!(decoder.decode(&mut reader).unwrap(), 0);
    let mut reader = MockReader::new(&bits("01000"));
    assert_eq!(decoder.decode(&mut reader).unwrap(), 1);
    let mut reader = MockReader::new(&bits("00000"));
    assert_eq!(decoder.decode(&mut reader).unwrap(), 4);
    let mut reader = MockReader::new(&bits("00010"));
    assert_eq!(decoder.decode(&mut reader).unwrap(), 5);
}

#[test]
fn decodes_sequence_consuming_correct_bits() {
    let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
    // "0145" encoded as 1 01 0000 0001
    let mut reader = MockReader::new(&bits("10100000001"));
    assert_eq!(decoder.decode(&mut reader).unwrap(), 0);
    assert_eq!(decoder.decode(&mut reader).unwrap(), 1);
    assert_eq!(decoder.decode(&mut reader).unwrap(), 4);
    assert_eq!(decoder.decode(&mut reader).unwrap(), 5);
    assert_eq!(reader.pos, 11);
}

#[test]
fn read_bits_consumes_and_matches_peek_skip() {
    let mut reader = MockReader::new(&bits("10110"));
    let v = reader.read_bits(3).unwrap();
    assert_eq!(v, 0b101);
    assert_eq!(reader.pos, 3);
    let mut reader = MockReader::new(&bits("10110"));
    let peeked = reader.peek_bits(3).unwrap();
    reader.skip_bits(3).unwrap();
    assert_eq!(peeked, 0b101);
    assert_eq!(reader.pos, 3);
}

#[test]
fn empty_table_rejected() {
    assert_matches!(HuffmanDecoder::new(&[]), Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table");
}

#[test]
fn single_symbol_rejected() {
    assert_matches!(HuffmanDecoder::new(&[1]), Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table");
}

#[test]
fn weight_out_of_range_rejected() {
    assert_matches!(HuffmanDecoder::new(&[16]), Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table");
}

#[test]
fn table_with_no_weight_one_symbols_rejected() {
    assert_matches!(HuffmanDecoder::new(&[2]), Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table");
}

#[test]
fn too_many_symbols_rejected() {
    let weights = vec![1u8; 257];
    assert_matches!(
        HuffmanDecoder::new(&weights),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn stream_end_mid_code_errors() {
    let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
    let mut reader = MockReader::new(&bits("1"));
    assert_matches!(decoder.decode(&mut reader), Err(e) if matches!(e, Error::UnexpectedEof) && e.to_string() == "unexpected end of bit stream");
}

#[test]
fn invalid_code_errors() {
    // weights [1,1,3]: sum = 6, depth 3, codes 0 -> 000, 1 -> 001, 2 -> 1
    let decoder = HuffmanDecoder::new(&[1, 1, 3]).unwrap();
    let mut reader = MockReader::new(&bits("110"));
    assert_matches!(decoder.decode(&mut reader), Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code");
}

#[test]
fn two_symbol_table() {
    let decoder = HuffmanDecoder::new(&[1, 1]).unwrap();
    let mut reader = MockReader::new(&bits("01"));
    assert_eq!(decoder.decode(&mut reader).unwrap(), 0);
    assert_eq!(decoder.decode(&mut reader).unwrap(), 1);
}

#[test]
fn stream_reader_decodes_1_stream() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    let src = encode_stream(&weights, &[0, 1, 4, 5]);
    let mut out = Vec::new();
    decode_stream(&decoder, &src, 4, &mut out).unwrap();
    assert_eq!(out, vec![0, 1, 4, 5]);
}

#[test]
fn stream_reader_rejects_empty_stream() {
    let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
    assert_matches!(
        decode_stream(&decoder, &[], 4, &mut Vec::new()),
        Err(e) if matches!(e, Error::UnexpectedEof) && e.to_string() == "unexpected end of bit stream"
    );
}

#[test]
fn stream_reader_rejects_zero_last_byte() {
    let decoder = HuffmanDecoder::new(&[4, 3, 2, 0, 1, 1]).unwrap();
    let src = vec![0x01, 0x00];
    assert_matches!(
        decode_stream(&decoder, &src, 4, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn stream_reader_rejects_invalid_code() {
    // weights [1,1,3]: codes 0 -> 000, 1 -> 001, 2 -> 0
    let decoder = HuffmanDecoder::new(&[1, 1, 3]).unwrap();
    let src = vec![0x1C];
    assert_matches!(
        decode_stream(&decoder, &src, 1, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn stream_reader_rejects_truncated_stream() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    let src = encode_stream(&weights, &[0, 1, 4, 5]);
    let truncated = &src[..src.len() - 1];
    assert_matches!(
        decode_stream(&decoder, truncated, 4, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

// --- 4-stream tests ---

#[test]
fn four_stream_decodes_with_jump_table() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    let seg1 = [0u8, 1, 4, 5];
    let seg2 = [0u8, 1, 4, 5];
    let seg3 = [0u8, 1, 4, 5];
    let seg4 = [0u8];
    let src = encode_4stream(&weights, &[&seg1, &seg2, &seg3, &seg4]);
    let mut out = Vec::new();
    decode_stream_4(&decoder, &src, 13, &mut out).unwrap();
    assert_eq!(out, vec![0, 1, 4, 5, 0, 1, 4, 5, 0, 1, 4, 5, 0]);
}

#[test]
fn four_stream_rejects_too_small_dst() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    let src = encode_4stream(&weights, &[&[0, 1], &[4, 5], &[0, 1], &[0, 1]]);
    assert_matches!(
        decode_stream_4(&decoder, &src, 5, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn four_stream_rejects_short_src() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    // < 6 bytes: no jump table (first_chunk); 6..=9 bytes: a stream is
    // necessarily empty, so StreamBitReader rejects it. Both are
    // UnexpectedEof now that the len() < 10 guard is dropped.
    assert_matches!(
        decode_stream_4(&decoder, &[0u8; 5], 8, &mut Vec::new()),
        Err(e) if matches!(e, Error::UnexpectedEof) && e.to_string() == "unexpected end of bit stream"
    );
    assert_matches!(
        decode_stream_4(&decoder, &[0u8; 6], 8, &mut Vec::new()),
        Err(e) if matches!(e, Error::UnexpectedEof) && e.to_string() == "unexpected end of bit stream"
    );
    assert_matches!(
        decode_stream_4(&decoder, &[0u8; 9], 8, &mut Vec::new()),
        Err(e) if matches!(e, Error::UnexpectedEof) && e.to_string() == "unexpected end of bit stream"
    );
}

#[test]
fn four_stream_rejects_overflow_length4() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    // jump table claims lengths exceeding src
    let mut src = Vec::new();
    src.extend_from_slice(&100u16.to_le_bytes());
    src.extend_from_slice(&100u16.to_le_bytes());
    src.extend_from_slice(&100u16.to_le_bytes());
    src.extend_from_slice(&[0u8; 4]);
    assert_matches!(
        decode_stream_4(&decoder, &src, 8, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn remaining_returns_unconsumed_head() {
    let src = vec![
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
        0x80,
    ];
    let mut reader = StreamBitReader::new(&src).unwrap();
    assert_eq!(reader.remaining(), &src[..8]);
    reader.skip_bits(63).unwrap();
    assert_eq!(reader.remaining(), &src[..8]);
    let _ = reader.is_unfinished();
    reader.skip_bits(1).unwrap();
    assert_eq!(reader.remaining(), &src[..0]);
}

#[test]
fn four_stream_rejects_bad_stream_end() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    // stream 1 with zero last byte -> endMark missing
    let mut src = Vec::new();
    src.extend_from_slice(&1u16.to_le_bytes());
    src.extend_from_slice(&1u16.to_le_bytes());
    src.extend_from_slice(&1u16.to_le_bytes());
    src.push(0x00);
    src.push(0x01);
    src.push(0x01);
    src.push(0x01);
    assert_matches!(
        decode_stream_4(&decoder, &src, 8, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn symbol_value_255_accepted() {
    // 256 symbols, two weight-1 symbols and the rest absent.
    let mut weights = vec![0u8; 256];
    weights[0] = 1;
    weights[255] = 1;
    assert_matches!(HuffmanDecoder::new(&weights), Ok(_));
}

#[test]
fn weight_15_is_rejected() {
    assert_matches!(
        HuffmanDecoder::new(&[1, 15, 1]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn last_bit_boundary_decodes() {
    // Decode exactly at the last available bit of the stream.
    let decoder = HuffmanDecoder::new(&[1, 1]).unwrap();
    let mut reader = MockReader::new(&bits("1"));
    assert_eq!(decoder.decode(&mut reader).unwrap(), 1);
}

#[test]
fn stream_exhaustion_mid_code_rejected() {
    // Stream ends exactly after the consumed bits of a partial code.
    let decoder = HuffmanDecoder::new(&[1, 1, 2]).unwrap();
    let mut reader = MockReader::new(&bits("1"));
    assert_matches!(decoder.decode(&mut reader), Err(e) if matches!(e, Error::UnexpectedEof) && e.to_string() == "unexpected end of bit stream");
}

#[test]
fn all_zero_weights_rejected() {
    assert_matches!(HuffmanDecoder::new(&[0]), Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table");
}

#[test]
fn single_weight_one_rejected() {
    assert_matches!(
        HuffmanDecoder::new(&[1, 2]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn odd_number_of_weight_one_symbols_rejected() {
    assert_matches!(
        HuffmanDecoder::new(&[1, 1, 2, 1]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn table_log_above_11_rejected() {
    // sum = 2048 + 1 + 1 = 2050 -> max_bits = 12 > 11.
    assert_matches!(
        HuffmanDecoder::new(&[12, 1, 1]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn zero_weight_symbols_are_skipped() {
    let decoder = HuffmanDecoder::new(&[0, 1, 1]).unwrap();
    let mut reader = MockReader::new(&bits("1"));
    assert_eq!(decoder.decode(&mut reader).unwrap(), 2);
}

#[test]
fn decode_stream_rejects_trailing_bytes() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    let mut src = encode_stream(&weights, &[0, 1, 4, 5]);
    src.push(0xFF);
    assert_matches!(
        decode_stream(&decoder, &src, 4, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn decode_stream_rejects_zero_dst_size() {
    let weights = [4, 3, 2, 0, 1, 1];
    let decoder = HuffmanDecoder::new(&weights).unwrap();
    let src = encode_stream(&weights, &[0, 1, 4, 5]);
    assert_matches!(
        decode_stream(&decoder, &src, 0, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}
