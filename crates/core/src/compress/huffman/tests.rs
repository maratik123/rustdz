use super::*;
use crate::decompress::huffman::{HuffmanDecoder, decode_stream, decode_stream_4};
use crate::error::Error;
use crate::test_util::hex_decode;
use crate::workspace::EntropyScratch;
use std::assert_matches;

// Pinned histogram from an 8192-byte deterministic block (repeated text),
// captured from the instrumented C reference (target/probe/ref.txt).
const PINNED_HISTOGRAM: [u32; 256] = [
    1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1575, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 157, 0, 607, 93, 36, 36, 36, 33, 26, 25, 25, 25,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 158, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 157, 158, 158, 157, 472, 158, 157, 315, 158, 158, 158, 157, 158, 158,
    631, 158, 158, 315, 158, 157, 316, 157, 158, 158, 157, 157, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

/// `(nbBits, value)` per symbol from the C reference for `PINNED_HISTOGRAM`.
const PINNED_CODES: [(usize, u8, u32); 40] = [
    (0, 9, 0),
    (32, 2, 3),
    (46, 6, 2),
    (48, 4, 8),
    (49, 6, 3),
    (50, 8, 1),
    (51, 8, 2),
    (52, 8, 3),
    (53, 8, 4),
    (54, 8, 5),
    (55, 8, 6),
    (56, 8, 7),
    (57, 9, 1),
    (84, 5, 12),
    (97, 6, 4),
    (98, 5, 13),
    (99, 6, 5),
    (100, 6, 6),
    (101, 4, 9),
    (102, 6, 7),
    (103, 6, 8),
    (104, 5, 14),
    (105, 6, 9),
    (106, 6, 10),
    (107, 6, 11),
    (108, 6, 12),
    (109, 6, 13),
    (110, 6, 14),
    (111, 4, 10),
    (112, 6, 15),
    (113, 6, 16),
    (114, 5, 15),
    (115, 6, 17),
    (116, 6, 18),
    (117, 4, 11),
    (118, 6, 19),
    (119, 6, 20),
    (120, 6, 21),
    (121, 6, 22),
    (122, 6, 23),
];

fn counts_from(symbols: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    for &s in symbols {
        counts[usize::from(s)] += 1;
    }
    counts
}

fn assert_roundtrip(symbols: &[u8]) {
    let counts = counts_from(symbols);
    let table = build_table(&counts, 11).unwrap();
    let decoder = HuffmanDecoder::new(&table.weights).unwrap();
    let mut src = Vec::new();
    encode_stream(&table, symbols, &mut src).unwrap();
    let mut out = Vec::new();
    decode_stream(&decoder, &src, symbols.len(), &mut out).unwrap();
    assert_eq!(out, symbols);
}

#[test]
fn empty_histogram_rejected() {
    let counts = [0u32; 256];
    assert_matches!(
        build_table(&counts, 11),
        Err(e) if matches!(e, Error::InvalidHuffmanTable)
            && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn single_symbol_rejected() {
    let mut counts = [0u32; 256];
    counts[7] = 10;
    assert_matches!(
        build_table(&counts, 11),
        Err(e) if matches!(e, Error::InvalidHuffmanTable)
            && e.to_string() == "invalid huffman table"
    );
}

#[test]
fn matches_c_reference_on_pinned_block() {
    let table = build_table(&PINNED_HISTOGRAM, 11).unwrap();
    assert_eq!(table.max_bits, 9);
    for &(sym, nb_bits, value) in &PINNED_CODES {
        assert_eq!(table.weights[sym], table.max_bits + 1 - nb_bits);
        assert_eq!(table.codes[sym], value);
    }
    // No other symbols present in the pinned histogram are tabled.
    let mut expected = [0u8; 256];
    let mut expected_codes = [0u32; 256];
    for &(sym, nb_bits, value) in &PINNED_CODES {
        expected[sym] = table.max_bits + 1 - nb_bits;
        expected_codes[sym] = value;
    }
    assert_eq!(table.weights, expected);
    assert_eq!(table.codes, expected_codes);
}

#[test]
fn weights_only_for_present_symbols() {
    let symbols = b"aabbccddddeeee";
    let counts = counts_from(symbols);
    let table = build_table(&counts, 11).unwrap();
    for (sym, &w) in table.weights.iter().enumerate() {
        if counts[sym] == 0 {
            assert_eq!(w, 0);
        } else {
            assert!(w >= 1);
        }
    }
}

#[test]
fn roundtrip_two_symbols() {
    assert_roundtrip(b"abababababababab");
}

#[test]
fn roundtrip_four_symbols() {
    assert_roundtrip(b"aabbccddddeeee");
}

#[test]
fn roundtrip_skewed_symbol_distribution() {
    let mut symbols = Vec::new();
    symbols.extend_from_slice(&[0u8; 50]);
    symbols.extend_from_slice(&[1u8; 5]);
    symbols.extend_from_slice(&[2u8; 3]);
    symbols.extend_from_slice(&[3u8; 1]);
    assert_roundtrip(&symbols);
}

#[test]
fn roundtrip_4stream_decodes() {
    let symbols = b"aabbccddeeeffggghhiiijjj";
    let counts = counts_from(symbols);
    let table = build_table(&counts, 11).unwrap();
    let decoder = HuffmanDecoder::new(&table.weights).unwrap();
    let mut scratch = EntropyScratch::default();
    encode_stream_4(&table, symbols, &mut scratch).unwrap();
    let mut out = Vec::new();
    decode_stream_4(&decoder, &scratch.huf_stream_buf, symbols.len(), &mut out).unwrap();
    assert_eq!(out, symbols);
}

#[test]
fn encode_stream_rejects_missing_symbol() {
    let mut counts = [0u32; 256];
    counts[1] = 2;
    counts[2] = 2;
    let table = build_table(&counts, 11).unwrap();
    let mut src = Vec::new();
    assert_matches!(
        encode_stream(&table, &[123], &mut src),
        Err(e) if matches!(e, Error::InvalidHuffmanCode)
            && e.to_string() == "invalid huffman code"
    );
}

fn parse_fixture() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let text = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/huffman/huffman-probe-w17-lit.txt"
    ));
    let mut litbytes = None;
    let mut header = None;
    let mut stream_1x = None;
    let mut stream_4x = None;
    for line in text.lines() {
        if let Some(hex) = line.strip_prefix("litbytes=") {
            litbytes = Some(hex_decode(hex));
        } else if let Some(hex) = line.strip_prefix("header=") {
            header = Some(hex_decode(hex));
        } else if let Some(hex) = line.strip_prefix("1x=") {
            stream_1x = Some(hex_decode(hex));
        } else if let Some(hex) = line.strip_prefix("4x=") {
            stream_4x = Some(hex_decode(hex));
        }
    }
    let litbytes = litbytes.unwrap();
    let header = header.unwrap();
    let stream_1x = stream_1x.unwrap();
    let stream_4x = stream_4x.unwrap();
    (litbytes, header, stream_1x, stream_4x)
}

#[test]
fn pinned_block_streams_match_c_reference() {
    let (symbols, _header, stream_1x, stream_4x) = parse_fixture();
    let counts = counts_from(&symbols);
    let table = build_table(&counts, 11).unwrap();
    let mut encoded_1x = Vec::new();
    encode_stream(&table, &symbols, &mut encoded_1x).unwrap();
    assert_eq!(encoded_1x, stream_1x);
    let mut scratch = EntropyScratch::default();
    encode_stream_4(&table, &symbols, &mut scratch).unwrap();
    assert_eq!(scratch.huf_stream_buf, stream_4x);
}

#[test]
fn cardinality_counts_present_symbols() {
    let count = [3u32, 0, 2, 0, 1];
    assert_eq!(cardinality(&count, 4), 3);
}

#[test]
fn min_table_log_is_highbit_plus_one() {
    assert_eq!(min_table_log(1), 1);
    assert_eq!(min_table_log(2), 2);
    assert_eq!(min_table_log(3), 2);
    assert_eq!(min_table_log(5), 3);
}

#[test]
fn estimate_compressed_size_positive_for_present_table() {
    let mut counts = [0u32; 256];
    counts[0] = 3;
    counts[1] = 2;
    counts[2] = 3;
    counts[3] = 2;
    counts[4] = 3;
    let table = build_table(&counts, 11).unwrap();
    assert!(estimate_compressed_size(&table, &counts, 4) > 0);
}

#[test]
fn validate_c_table_rejects_missing_symbol() {
    let mut counts = [0u32; 256];
    counts[0] = 12;
    counts[1] = 12;
    let table = build_table(&counts, 11).unwrap();
    assert!(validate_c_table(&table, &counts, 1));

    let mut missing = counts;
    missing[2] = 1; // symbol 2 present in counts but has no table weight
    assert!(!validate_c_table(&table, &missing, 2));
}

#[test]
fn pinned_block_header_matches_c_reference() {
    let (symbols, header, _s1x, _s4x) = parse_fixture();
    let counts = counts_from(&symbols);
    let table = build_table(&counts, 11).unwrap();
    let mut scratch = EntropyScratch::default();
    write_header(&table, 4096, &mut scratch).unwrap();
    assert_eq!(scratch.huf_header_buf, header);
}
#[test]
fn write_header_rejects_table_with_no_present_symbols() {
    let table = HuffmanTable::default();
    let mut scratch = EntropyScratch::default();
    let err = write_header(&table, 4096, &mut scratch).unwrap_err();
    assert!(matches!(err, Error::InvalidHuffmanTable));
}

#[test]
fn write_header_rejects_zero_max_dst_size() {
    let mut counts = [0u32; 256];
    counts[10] = 100;
    counts[11] = 100;
    let table = build_table(&counts, 11).unwrap();
    let mut scratch = EntropyScratch::default();
    let err = write_header(&table, 0, &mut scratch).unwrap_err();
    assert!(matches!(err, Error::InvalidHuffmanTable));
}

#[test]
fn write_header_raw_path_rejects_max_symbol_value_over_128() {
    // 131 symbols sharing the same weight: FSE path skipped (largest_count
    // == wt_size), so the raw 4-bit path runs and must reject the table.
    let mut table = HuffmanTable::default();
    for w in table.weights.iter_mut().take(131) {
        *w = 5;
    }
    let mut scratch = EntropyScratch::default();
    let err = write_header(&table, 4096, &mut scratch).unwrap_err();
    assert!(matches!(err, Error::InvalidHuffmanTable));
}

#[test]
fn write_header_raw_path_rejects_oversized_header() {
    // Equal smallest counts -> FSE path skipped; raw header needs 3 bytes
    // (div_ceil(3, 2) + 1) but max_dst_size is 2.
    let mut counts = [0u32; 256];
    counts[0] = 10;
    counts[1] = 10;
    counts[2] = 10;
    counts[3] = 10;
    let table = build_table(&counts, 11).unwrap();
    let mut scratch = EntropyScratch::default();
    let err = write_header(&table, 2, &mut scratch).unwrap_err();
    assert!(matches!(err, Error::InvalidHuffmanTable));
}

#[test]
fn write_header_encodes_happy_path() {
    let mut counts = [0u32; 256];
    counts[0] = 50;
    counts[1] = 30;
    counts[2] = 20;
    let table = build_table(&counts, 11).unwrap();
    let mut scratch = EntropyScratch::default();
    write_header(&table, 4096, &mut scratch).unwrap();
    let hdr = scratch.huf_header_buf.clone();
    assert_ne!(hdr, Vec::<u8>::new());
    let op0 = hdr[0];
    // Either the FSE path (op[0] = hSize, followed by hSize bytes) or the
    // raw path (op[0] = 128 + max_symbol_value - 1).
    if op0 >= 128 {
        let max_symbol_value = usize::from(op0) - 127;
        assert_eq!(max_symbol_value, 2);
    } else {
        let h_size = usize::from(op0);
        assert_eq!(hdr.len(), h_size + 1);
    }
}

fn empty_nodes() -> Vec<Node> {
    vec![Node::default(); TABLE_NODES]
}

#[test]
fn repay_cost_no_negative_cost_is_noop() {
    let mut nodes = empty_nodes();
    let mut rank_last = [NO_SYMBOL; HUF_TABLELOG_MAX as usize + 2];
    let ret = repay_cost(&mut nodes, &mut rank_last, 0, 10, 0).unwrap();
    assert_eq!(ret, 0);
}

#[test]
fn repay_cost_rank_one_present_returns_zero_after_decrement() {
    let mut nodes = empty_nodes();
    node_at_mut(&mut nodes, 3).nb_bits = 10;
    node_at_mut(&mut nodes, 4).nb_bits = 9;
    let mut rank_last = [NO_SYMBOL; HUF_TABLELOG_MAX as usize + 2];
    rank_last[1] = 3;
    let ret = repay_cost(&mut nodes, &mut rank_last, 3, 10, -1).unwrap();
    assert_eq!(ret, 0);
    assert_eq!(node_at(&nodes, 4).nb_bits, 8);
    assert_eq!(rank_last[1], 4);
}

#[test]
fn repay_cost_creates_rank_one_symbol() {
    // no rank-1 symbol: scan down to a node below target, create one
    let mut nodes = empty_nodes();
    node_at_mut(&mut nodes, 0).nb_bits = 9;
    node_at_mut(&mut nodes, 1).nb_bits = 10;
    node_at_mut(&mut nodes, 2).nb_bits = 10;
    node_at_mut(&mut nodes, 3).nb_bits = 10;
    let mut rank_last = [NO_SYMBOL; HUF_TABLELOG_MAX as usize + 2];
    // total_cost -2: first iteration creates a rank-1 symbol, second decrements
    let ret = repay_cost(&mut nodes, &mut rank_last, 3, 10, -2).unwrap();
    assert_eq!(ret, 0);
    assert_eq!(node_at(&nodes, 1).nb_bits, 9); // decremented from 10 to 9
    assert_eq!(node_at(&nodes, 2).nb_bits, 9); // decremented from 10 to 9
    assert_eq!(rank_last[1], 2);
}

#[test]
fn repay_cost_without_any_lower_symbol_errors() {
    let mut nodes = empty_nodes();
    node_at_mut(&mut nodes, 0).nb_bits = 10;
    node_at_mut(&mut nodes, 1).nb_bits = 10;
    let mut rank_last = [NO_SYMBOL; HUF_TABLELOG_MAX as usize + 2];
    assert_matches!(
        repay_cost(&mut nodes, &mut rank_last, 1, 10, -1),
        Err(e) if matches!(e, Error::InvalidHuffmanTable)
            && e.to_string() == "invalid huffman table"
    );
}
