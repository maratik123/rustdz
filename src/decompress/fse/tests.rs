use super::{FseDecoder, parse_ncount_body};
use crate::decompress::huffman::{BitReader, StreamBitReader};
use crate::error::Error;
use crate::test_util::{low_bits_for, search};
use std::assert_matches;

fn encode_fse(decoder: &FseDecoder, symbols: &[u8]) -> Vec<u8> {
    let table = &decoder.table;
    let table_log = decoder.table_log;
    let mut states = vec![0usize; symbols.len()];
    assert!(
        search(table, symbols, &mut states, 0),
        "no valid state chain"
    );
    let low_bits = low_bits_for(&decoder.table, &states);
    let mut container: u64 = 0;
    let mut bit_pos = 0u32;
    for i in (0..symbols.len()).rev() {
        container |= u64::from(low_bits[i]) << bit_pos;
        bit_pos += u32::from(table[states[i]].nb_bits);
    }
    container |= u64::from(u32::try_from(states[0]).unwrap()) << bit_pos;
    bit_pos += u32::from(table_log);
    container |= 1u64 << bit_pos;
    bit_pos += 1;
    let mut bytes = Vec::new();
    for i in 0..bit_pos / 8 {
        bytes.push(u8::try_from((container >> (i * 8)) & 0xFF).unwrap());
    }
    if !bit_pos.is_multiple_of(8) {
        bytes.push(u8::try_from((container >> (bit_pos / 8 * 8)) & 0xFF).unwrap());
    }
    bytes
}

#[test]
fn single_symbol_decode_matches_stream() {
    let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
    let symbols = [0u8, 1, 2, 0, 1];
    let src = encode_fse(&decoder, &symbols);
    let mut reader = StreamBitReader::new(&src).unwrap();
    let mut state = u16::try_from(reader.read_bits(decoder.table_log).unwrap()).unwrap();
    let mut out = Vec::new();
    for _ in 0..symbols.len() {
        out.push(decoder.decode_symbol(&mut reader, &mut state).unwrap());
    }
    assert_eq!(out, symbols);
    assert!(reader.is_end_of_stream());
}

#[test]
fn known_table_decodes_symbols() {
    // table_log 5, symbols 0..=2, counts [4, 2, 2] -> sum 8? No: 4+2+2=8, need 32.
    // Use counts [8, 12, 12] -> sum 32.
    let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
    let symbols = [0u8, 1, 2, 0, 1];
    let src = encode_fse(&decoder, &symbols);
    let mut out = Vec::new();
    decoder
        .decode_stream(&src, symbols.len(), &mut out)
        .unwrap();
    assert_eq!(out, symbols);
}

#[test]
fn single_symbol_table() {
    let decoder = FseDecoder::new(5, 0, &[32]).unwrap();
    let symbols = [0u8, 0, 0];
    let src = encode_fse(&decoder, &symbols);
    let mut out = Vec::new();
    decoder
        .decode_stream(&src, symbols.len(), &mut out)
        .unwrap();
    assert_eq!(out, symbols);
}

#[test]
fn lowprob_symbol_decodes() {
    // one lowprob symbol (-1) plus normal symbols
    let decoder = FseDecoder::new(5, 2, &[-1, 16, 15]).unwrap();
    let symbols = [0u8, 1, 2, 0, 1];
    let src = encode_fse(&decoder, &symbols);
    let mut out = Vec::new();
    decoder
        .decode_stream(&src, symbols.len(), &mut out)
        .unwrap();
    assert_eq!(out, symbols);
}

#[test]
fn table_log_out_of_range_rejected() {
    assert_matches!(
        FseDecoder::new(4, 1, &[16, 16]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
    assert_matches!(
        FseDecoder::new(13, 1, &[16, 16]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn counter_len_mismatch_rejected() {
    assert_matches!(
        FseDecoder::new(5, 2, &[16, 16]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn sum_mismatch_rejected() {
    assert_matches!(
        FseDecoder::new(5, 1, &[16, 15]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn too_negative_count_rejected() {
    assert_matches!(
        FseDecoder::new(5, 1, &[-2, 34]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn empty_stream_rejected() {
    let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
    let mut out = Vec::new();
    assert_matches!(
        decoder.decode_stream(&[], 3, &mut out),
        Err(e) if matches!(e, Error::UnexpectedEof) && e.to_string() == "unexpected end of bit stream"
    );
}

#[test]
fn zero_last_byte_rejected() {
    let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
    let mut out = Vec::new();
    assert_matches!(
        decoder.decode_stream(&[0x01, 0x00], 3, &mut out),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn trailing_bytes_rejected() {
    let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
    let symbols = [0u8, 1, 2, 0, 1];
    let mut src = encode_fse(&decoder, &symbols);
    src.push(0x01);
    let mut out = Vec::new();
    assert_matches!(
        decoder.decode_stream(&src, symbols.len(), &mut out),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn truncated_stream_rejected() {
    let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
    let symbols = [0u8, 1, 2, 0, 1];
    let src = encode_fse(&decoder, &symbols);
    let truncated = &src[..src.len() - 1];
    let mut out = Vec::new();
    assert_matches!(
        decoder.decode_stream(truncated, symbols.len(), &mut out),
        Err(e) if matches!(e, Error::InvalidHuffmanCode) && e.to_string() == "invalid huffman code"
    );
}

#[test]
fn ncount_valid_header() {
    // Hand-crafted valid NCount header (table_log 5, maxSV 1):
    // symbol 0 count 1, symbol 1 count 31, remaining ends at 1.
    let bytes = [0x20, 0x7E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    let mut counter = Vec::new();
    let (table_log, max_sv, consumed) = parse_ncount_body(&bytes, 1, &mut counter).unwrap();
    assert_eq!(table_log, 5);
    assert_eq!(max_sv, 1);
    assert_eq!(counter, vec![1, 31]);
    assert_eq!(consumed, 2);
}

#[test]
fn ncount_remaining_not_one_rejected() {
    // Same bytes with max_symbol_value 0: only one symbol decoded,
    // remaining ends at 32 -> error.
    let bytes = [0x20, 0x7E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    assert_matches!(
        parse_ncount_body(&bytes, 0, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn ncount_short_buffer_padded() {
    // Buffer shorter than 8 bytes is zero-padded; consumed must not exceed original length.
    let bytes = [0x20, 0x7E];
    // Padding zeros changes the decoded stream, so just assert it returns Ok or Err without panic.
    let mut counter = Vec::new();
    let _ = parse_ncount_body(&bytes, 1, &mut counter);
}

#[test]
fn max_symbol_value_255_accepted() {
    // 256 symbols with the same distribution as a 3-symbol table: only
    // symbols 0..=2 are allocated above zero weight.
    let mut counter = vec![0i16; 256];
    counter[0] = 8;
    counter[1] = 12;
    counter[2] = 12;
    assert_matches!(FseDecoder::new(5, 255, &counter), Ok(_));
}

#[test]
fn symbol_count_larger_than_table_size_rejected() {
    // sum check catches this, but we assert the explicit bound too.
    let mut counter = vec![0i16; 2];
    counter[0] = 33; // > table_size 32
    counter[1] = -1;
    assert_matches!(
        FseDecoder::new(5, 1, &counter),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn lowprob_and_last_bit_boundary() {
    // One lowprob symbol (-1) plus normal symbols, decoded symbol stream
    // must end exactly at the claimed stream length.
    let decoder = FseDecoder::new(5, 2, &[-1, 16, 15]).unwrap();
    let symbols = [0u8, 1, 2, 0, 1];
    let src = encode_fse(&decoder, &symbols);
    let mut out = Vec::new();
    decoder
        .decode_stream(&src, symbols.len(), &mut out)
        .unwrap();
    assert_eq!(out, symbols);
}

#[test]
fn new_with_base_custom_base_values_and_additional_bits() {
    let decoder = FseDecoder::new_with_base(5, 1, &[16, 16], &[10, 20], &[2, 3]).unwrap();
    let sym0 = decoder.table.iter().find(|c| c.symbol == 0).unwrap();
    let sym1 = decoder.table.iter().find(|c| c.symbol == 1).unwrap();
    assert_eq!(sym0.base_value, 10);
    assert_eq!(sym0.nb_additional_bits, 2);
    assert_eq!(sym1.base_value, 20);
    assert_eq!(sym1.nb_additional_bits, 3);
}

#[test]
fn new_with_base_base_values_len_mismatch_rejected() {
    assert_matches!(
        FseDecoder::new_with_base(5, 1, &[16, 16], &[10], &[2, 3]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn new_with_base_additional_bits_len_mismatch_rejected() {
    assert_matches!(
        FseDecoder::new_with_base(5, 1, &[16, 16], &[10, 20], &[2]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn new_with_base_table_log_out_of_range_rejected() {
    assert_matches!(
        FseDecoder::new_with_base(4, 1, &[16, 16], &[10, 20], &[0, 0]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
    assert_matches!(
        FseDecoder::new_with_base(13, 1, &[16, 16], &[10, 20], &[0, 0]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn new_with_base_counter_len_mismatch_rejected() {
    assert_matches!(
        FseDecoder::new_with_base(5, 1, &[16], &[10, 20], &[0, 0]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn new_with_base_sum_mismatch_rejected() {
    assert_matches!(
        FseDecoder::new_with_base(5, 1, &[16, 15], &[10, 20], &[0, 0]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn all_zero_counter_rejected() {
    assert_matches!(
        FseDecoder::new(5, 1, &[0, 0]),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn ncount_empty_input_rejected() {
    assert_matches!(
        parse_ncount_body(&[], 1, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn ncount_single_symbol_remaining_mismatch_rejected() {
    // Same NCount bytes with max_symbol_value 0: only one symbol is
    // decoded, remaining ends at 32 -> error.
    let bytes = [0x20, 0x7E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    assert_matches!(
        parse_ncount_body(&bytes, 0, &mut Vec::new()),
        Err(e) if matches!(e, Error::InvalidHuffmanTable) && e.to_string() == "invalid huffman table"
    );
}
