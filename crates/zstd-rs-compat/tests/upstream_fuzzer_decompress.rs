//! Ported upstream fuzzer.c decompress unit tests (sub-batch 2b of 4.4).
//!
//! Portable via the public bulk/stream API only. The frame-level
//! invariants of `test_decompressHuffmanTable`, `test_decompressSplitLitBuffer`,
//! `test_decompressZeroByteHistory`, `test_decompressStreamSplitHeader` and
//! `test_decompressDDictHeader` are exercised with hand-crafted frames.
//!
//! N-A (no public API in rustdz; evidence by grep of `src/`):
//! - `test_decompressContinueWithoutBegin`: no `nextSrcSizeToDecompress` /
//!   `decompressContinue` / `decompressBegin` (`stage_wrong` state).
//! - `test_decompressHuffmanTable` valid-table part: no `decompressBlock` and
//!   no public Huffman table writer; only the malformed-table frame is ported.
//! - `test_decompressSplitLitBuffer` block-API part: no `decompressBlock`.
//! - `test_decompressZeroByteHistory` bufferless/insert part: no
//!   `nextSrcSize`/`decompressContinue`/`insertBlock` and no internal
//!   `DCtx` history pointers; only the single-frame form is ported.
//! - `test_histCountWksp` / `test_histCountOverflow`: internal
//!   `HIST_count_wksp` only (`src/compress/histogram.rs` is `pub(crate)`);
//!   count semantics are already pinned by internal histogram tests.
//! - `test_decoderPointerBoundaries` internal part: `BIT_reloadDStream`,
//!   `HUF_readDTable*` and internal `DCtx` pointer invariants; only the
//!   zero-capacity empty-frame form is ported.
//! - `test_decompressDDictHeader` `DDict` streaming part: no multi-DDict
//!   `refDDict` / `loadDictionary_advanced` / `refPrefix_advanced`; only
//!   single-dict prepared/raw forms are ported.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/datagen.rs"]
mod datagen;
#[path = "common/fuzzer_frames.rs"]
mod fuzzer_frames;

use std::assert_matches;
use std::io::Write;
use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::dict::DecoderDictionary;

const MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

fn frame_with_block(last: bool, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&fuzzer_frames::block_header(
        last,
        kind,
        u32::try_from(payload.len()).unwrap_or(0),
    ));
    out.extend_from_slice(payload);
    out
}

fn frame_with_blocks(blocks: &[(&[u8], u8)]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&[0, 0]);
    for (i, (payload, kind)) in blocks.iter().enumerate() {
        let last = i + 1 == blocks.len();
        out.extend_from_slice(&fuzzer_frames::block_header(
            last,
            *kind,
            u32::try_from(payload.len()).unwrap_or(0),
        ));
        out.extend_from_slice(payload);
    }
    out
}

// ---- test_decompressHuffmanTable: malformed literals tables ----

fn malformed_huffman_block(c_literal_size: usize) -> Vec<u8> {
    // C: literals header `set_compressed (2) | 16 << 4 | cLiteralSize << 14`,
    // then `cLiteralSize` bytes of 'A', then a zero sequence count.
    let value = 2u32 | (16u32 << 4) | (u32::try_from(c_literal_size).unwrap_or(0) << 14);
    let mut block = Vec::new();
    block.extend_from_slice(&value.to_le_bytes()[..3]);
    block.extend_from_slice(&vec![b'A'; c_literal_size]);
    block.push(0);
    block
}

#[test]
fn decompress_malformed_huffman_literals_table_errors() {
    // Neither the 1-byte nor the 16-byte 'A' shortcut is a valid
    // compressed-literals Huffman table, with or without a dictionary.
    for c_literal_size in [1usize, 16] {
        let block = malformed_huffman_block(c_literal_size);
        let frame = frame_with_block(true, 2, &block);
        assert_matches!(
            Decompressor::default().decompress(&frame, 32),
            Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
            "cLiteralSize {c_literal_size}: malformed Huffman table must error"
        );
        let mut with_dict = Decompressor::with_dictionary(b"0123456789abcdef").unwrap();
        assert_matches!(
            with_dict.decompress(&frame, 32),
            Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
            "cLiteralSize {c_literal_size}: malformed Huffman table must error with a dict"
        );
        // Two-block form: a malformed first block must stop the frame
        // instead of reaching a following block.
        let two = frame_with_blocks(&[(&block, 2), (b"ABCD", 0)]);
        assert_matches!(
            Decompressor::default().decompress(&two, 32),
            Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
            "cLiteralSize {c_literal_size}: malformed first block must stop the frame"
        );
    }
    // A normal compressed frame still decodes after the errors above
    // (bulk decompression is stateless per call).
    let data = datagen::mixed_data(0.5, 4096);
    let frame = Compressor::new(3).unwrap().compress(&data).unwrap();
    let out = Decompressor::default()
        .decompress(&frame, data.len())
        .unwrap();
    assert_eq!(out, data);
}

// ---- test_decompressSplitLitBuffer: frame form ----

const SPLIT_LIT_SIZE: usize = 64 * 1024 + 112;
const SPLIT_LIT_IN_DST: usize = 112;

fn split_lit_block(seq1_ml_extra: u32) -> (Vec<u8>, Vec<u8>) {
    let seq1_ml = 65_539 + seq1_ml_extra;
    let mut block = Vec::new();
    let lit_header = (u32::try_from(SPLIT_LIT_SIZE).unwrap_or(0) << 4) | (3 << 2);
    block.extend_from_slice(&lit_header.to_le_bytes()[..3]);
    for i in 0..SPLIT_LIT_SIZE {
        block.push(if i < SPLIT_LIT_IN_DST {
            u8::try_from(i + 1).unwrap_or_default()
        } else {
            0xCC
        });
    }
    block.extend_from_slice(&[2, 0x50, 24, 0]);
    let bit_stream = (1u64 << 36) | (57u64 << 30) | (u64::from(seq1_ml_extra) << 14) | 1;
    block.extend_from_slice(&bit_stream.to_le_bytes()[..5]);

    let mut expected = Vec::new();
    expected.extend_from_slice(&block[3..3 + 48]);
    expected.extend_from_slice(&vec![48u8; usize::try_from(seq1_ml).unwrap_or(0)]);
    expected.extend_from_slice(&block[3 + 48..3 + 97]);
    expected.extend_from_slice(&[97u8; 3]);
    expected.extend_from_slice(&block[3 + 97..3 + SPLIT_LIT_SIZE]);
    (block, expected)
}

#[test]
fn decompress_split_lit_buffer_frame_rejects_over_block_size_max() {
    // Window log 17 => blockSizeMax = ZSTD_BLOCKSIZE_MAX (128 KiB). The
    // crafted block decodes to more than that, so the framed form must
    // be rejected, whatever the block-API verdict would be.
    for extra in [65_371u32, 65_460] {
        let (block, expected) = split_lit_block(extra);
        let decoded_size = SPLIT_LIT_SIZE + 65_539 + usize::try_from(extra).unwrap_or(0) + 3;
        assert!(decoded_size <= 128 * 1024 + SPLIT_LIT_SIZE + 64);
        assert_eq!(expected.len(), decoded_size);
        let mut frame = MAGIC.to_vec();
        frame.extend_from_slice(&[0x00, 0x38]);
        frame.extend_from_slice(&fuzzer_frames::block_header(
            true,
            2,
            u32::try_from(block.len()).unwrap_or(0),
        ));
        frame.extend_from_slice(&block);
        assert_matches!(
            Decompressor::default().decompress(&frame, 128 * 1024 + SPLIT_LIT_SIZE + 64),
            Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
            "extra {extra}: frame decoding past blockSizeMax must be rejected"
        );
    }
}

// ---- test_decompressZeroByteHistory: single-frame form ----

const MATCH_HEADER: [u8; 3] = [0x3d, 0, 0];
const MATCH_BLOCK: [u8; 7] = [0, 1, 0x54, 0, 0, 1, 1];
const DICTIONARY: &[u8] = b"0123456789abcdef";

fn zero_byte_frame(empty_block: &[u8]) -> Vec<u8> {
    // Header + complete empty (non-last) block encoding + match block:
    // a 4-byte match at repeat offset 4, resolved only against prior history.
    // The C `emptyBlocks` entries already include their 3-byte block header.
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(empty_block);
    out.extend_from_slice(&MATCH_HEADER);
    out.extend_from_slice(&MATCH_BLOCK);
    out
}

#[test]
fn decompress_zero_byte_block_preserves_dictionary_history() {
    let empty_blocks: [&[u8]; 3] = [
        &[0, 0, 0],          // empty raw block (header only)
        &[2, 0, 0, b'A'],    // empty RLE block (header + byte)
        &[0x14, 0, 0, 0, 0], // compressed block: no literals or sequences
    ];
    for empty in empty_blocks {
        let frame = zero_byte_frame(empty);
        let mut d = Decompressor::with_dictionary(DICTIONARY).unwrap();
        let out = d.decompress(&frame, 4).unwrap();
        assert_eq!(
            out, b"cdef",
            "empty block {empty:?}: dict history must survive"
        );
        assert_matches!(
            Decompressor::default().decompress(&frame, 4),
            Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
            "empty block {empty:?}: match with no history must error"
        );
    }
}

#[test]
fn decompress_zero_byte_block_preserves_decoded_prefix() {
    // First block decodes "wxyz" as raw literals; the match block then
    // copies 4 bytes at offset 4 from that decoded prefix.
    let literals_block: [u8; 6] = [0x20, b'w', b'x', b'y', b'z', 0];
    let mut frame = MAGIC.to_vec();
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(&fuzzer_frames::block_header(
        false,
        2,
        u32::try_from(literals_block.len()).unwrap_or(0),
    ));
    frame.extend_from_slice(&literals_block);
    frame.extend_from_slice(&MATCH_HEADER);
    frame.extend_from_slice(&MATCH_BLOCK);
    // Single frame: 4 literal bytes plus a 4-byte match from the prefix.
    let out = Decompressor::default().decompress(&frame, 8).unwrap();
    assert_eq!(out, b"wxyzwxyz");
}

// ---- test_decompressStreamSplitHeader: stream Decoder splits ----

fn stream_decode_split(frame: &[u8], split: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut dec = zstd::stream::write::Decoder::new(&mut out);
    dec.write_all(&frame[..split.min(frame.len())])
        .map_err(Error::from)?;
    dec.write_all(&frame[split.min(frame.len())..])
        .map_err(Error::from)?;
    dec.flush().map_err(Error::from)?;
    Ok(out)
}

#[test]
fn decompress_stream_split_header_matches_unsplit() {
    let embedded_frame: [u8; 17] = [
        0x28, 0xB5, 0x2F, 0xFD, 0xE3, 0x28, 0xB5, 0x2F, 0xFD, 0x20, 0x00, 0x01, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ];
    let embedded_legacy: [u8; 13] = [
        0x28, 0xB5, 0x2F, 0xFD, 0x08, 0x27, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x00, 0x00,
    ];
    let source: Vec<u8> = (0..257)
        .map(|i| u8::try_from(i * 23 % 256).unwrap_or_default())
        .collect();
    let compressed = Compressor::new(1).unwrap().compress(&source).unwrap();

    for (frame, expect_ok) in [
        (&embedded_frame[..], false),
        (&embedded_legacy[..], false),
        (&compressed[..], true),
    ] {
        let reference = stream_decode_split(frame, frame.len());
        let reference_ok = reference.is_ok();
        if expect_ok {
            assert_eq!(
                reference.unwrap(),
                source,
                "unsplit valid frame must decode"
            );
        } else {
            assert_matches!(
                reference,
                Err(e) if (matches!(e, Error::Io(_)) && e.to_string() == "I/O error: invalid block")
                    || (matches!(e, Error::Io(_)) && e.to_string() == "I/O error: invalid frame header"),
                "unsplit malformed frame must error"
            );
        }
        for split in 0..frame.len() {
            let result = stream_decode_split(frame, split);
            assert_eq!(
                result.is_ok(),
                reference_ok,
                "split {split}: verdict must match unsplit for frame len {}",
                frame.len()
            );
            if let Ok(out) = result {
                assert_eq!(out, source, "split {split}: output must match unsplit");
            }
        }
    }
}

// ---- test_decompressDDictHeader: single-dict forms ----

#[test]
fn decompress_ddict_header_match_into_header_rejected_for_prepared_dict() {
    // Formatted dictionary (id 1), content bytes 0x80..0x8F.
    let mut dict = fuzzer_frames::mdict_make_dict(1, 0);
    for i in 0..16 {
        dict[28 + i] = u8::try_from(0x80 + i).unwrap_or_default();
    }
    let prepared = DecoderDictionary::try_copy(&dict).unwrap();
    let mut d = Decompressor::with_prepared_dictionary(&prepared);
    for offset in [16u32, 17, 44] {
        let frame = fuzzer_frames::ddict_header_make_frame(1, offset);
        let result = d.decompress(&frame, 4);
        if offset == 16 {
            // C check: `dict + FUZ_DH_DICT - offset` — the first 4 content bytes.
            assert_eq!(result.unwrap(), vec![0x80, 0x81, 0x82, 0x83], "offset 16");
        } else {
            assert_matches!(
                result,
                Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
                "offset {offset}: match into the dictionary header must be rejected"
            );
        }
    }
}

#[test]
fn decompress_ddict_header_match_into_header_allowed_for_raw_dict() {
    // Raw-content dictionary: the whole 44 bytes are match history, so
    // header offsets decode, as in the C rawContent control.
    let mut dict = fuzzer_frames::mdict_make_dict(1, 0);
    for i in 0..16 {
        dict[28 + i] = u8::try_from(0x80 + i).unwrap_or_default();
    }
    let mut d = Decompressor::with_dictionary(&dict).unwrap();
    for offset in [16u32, 17, 44] {
        let frame = fuzzer_frames::ddict_header_make_frame(1, offset);
        let out = d.decompress(&frame, 4).unwrap();
        assert_eq!(
            out,
            dict[44 - usize::try_from(offset).unwrap_or(0)
                ..44 - usize::try_from(offset).unwrap_or(0) + 4],
            "offset {offset}: raw dict history includes the header"
        );
    }
}

// ---- test_decoderPointerBoundaries: zero-capacity empty frame ----

#[test]
fn decompress_empty_frame_with_zero_capacity() {
    let empty_frame: [u8; 10] = [0x28, 0xB5, 0x2F, 0xFD, 0, 0, 3, 0, 0, b'A'];
    let mut d = Decompressor::default();
    let out = d.decompress(&empty_frame, 0).unwrap();
    assert_eq!(out, []);
    // Stream decoder writing only the empty frame produces no output.
    let mut out_vec = Vec::new();
    let mut dec = zstd::stream::write::Decoder::new(&mut out_vec);
    dec.write_all(&empty_frame).unwrap();
    dec.flush().unwrap();
    assert_eq!(out_vec, []);
}
