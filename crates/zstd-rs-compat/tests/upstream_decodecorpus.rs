//! Ported upstream `decodecorpus.c` adversarial frame-generation / decode
//! scenarios (group 4 of 4.4).
//!
//! `decodecorpus.c` generates random frames/blocks with internal Huffman
//! and FSE writers (`HUF_buildCTable`/`HUF_compress*`, `FSE_buildCTable`,
//! `ZSTD_storeSeq`/`ZSTD_seqToCodes`) and decodes them with
//! `ZSTD_decompress`, `ZSTD_decompressStream`, `ZSTD_decompress_usingDict`
//! and `ZSTD_decompressBlock_deprecated`. rustdz has no public Huffman/FSE
//! writer, no `storeSeq`/`seqToCodes`, no `decompressBlock`/`decompressBegin`
//! and no `ZDICT_finalizeDictionary`. Those exact generators are therefore
//! N-A; the frame-level behaviour they exercise is ported in spirit with
//! hand-built frames in this file:
//!
//! - `writeFrameHeader`: raw header builder (all FCS codes, single-segment,
//!   window exponent/mantissa, 4-byte dict ID, checksum flag).
//! - `writeLiteralsBlockSimple`: raw / RLE literals, all size formats.
//! - `writeHufHeader` / `writeLiteralsBlockCompressed`: direct-mode
//!   Huffman tree (weights 1/1, symbols 0/1), 1-stream and 4-stream, plus
//!   treeless (repeat) literals reusing the previous tree.
//! - `writeSequences`: RLE-mode sequences (shared codes, per-sequence
//!   extra bits), Basic-mode single sequence (states probed against the
//!   decoder), Repeat-mode sequences reusing the previous block's tables,
//!   nbSeq 1/2/3-byte encodings. Compressed (`NCount`) sequence tables
//!   need an FSE writer — N-A, covered only by rejection tests.
//! - `writeBlock` / `writeBlocks` / `writeChecksum`: raw / RLE /
//!   compressed blocks, empty blocks, multi-block frames, correct and
//!   corrupt checksums.
//! - `testDecodeSimple` / `testDecodeStreaming` / `testDecodeWithDict`:
//!   bulk and streaming decode of the hand-built frames, with and
//!   without a (raw / prepared) dictionary.
//! - `runBlockTest` / `testDecodeRawBlock` / `gt_block` in
//!   `testDecodeWithDict`: N-A — no public block-only decoder
//!   (`decompressBlock_deprecated` / `decompressBegin_usingDict` absent
//!   from `src/`). Bare block bytes are asserted to be rejected, not
//!   decoded.
//! - `genRandomDict` / `generateCorpusWithDict`: N-A — no
//!   `ZDICT_finalizeDictionary` equivalent; `dict::from_samples` takes
//!   different inputs and is already covered elsewhere. Prepared-dict
//!   frames use the hand-built `mdict` fixture from `fuzzer_frames`.
//! - `generateCompressedBlock` / `generateCorpus` (file output): the
//!   deterministic generator below mirrors the block-type / header /
//!   checksum choices and round-trips every generated frame; it does not
//!   fake the internal FSE/Huffman corpus generation.
//!
//! Valid hand-built frames must decode exactly; invalid ones must be
//! rejected without panicking.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/fuzzer_frames.rs"]
mod fuzzer_frames;

use std::assert_matches;
use std::io::{Read, Write};
use zstd::Error;
use zstd::bulk::{Compressor, Decompressor};
use zstd::dict::DecoderDictionary;
use zstd::format::checksum::write_checksum;

const MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
const DICT16: &[u8] = b"0123456789abcdef";

fn block_header(last: bool, kind: u8, size: u32) -> [u8; 3] {
    let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
    v.to_le_bytes()[..3].try_into().unwrap()
}

/// C `writeFrameHeader` spirit: checksum flag always set, dict ID always
/// 4 bytes when present, window byte from exponent/mantissa, FCS field
/// from the forced `fcs_code` (C picks a random code >= the minimum).
fn frame_header_raw(
    out: &mut Vec<u8>,
    window: u64,
    content_size: Option<u64>,
    fcs_code: u8,
    single_segment: bool,
    dict_id: Option<u32>,
    checksum_flag: bool,
) {
    out.extend_from_slice(&MAGIC);
    let dict_bits = if dict_id.is_some() { 3 } else { 0 };
    let fcs_bits = if content_size.is_some() { fcs_code } else { 0 };
    out.push(
        (fcs_bits << 6)
            | (u8::from(single_segment) << 5)
            | (u8::from(checksum_flag) << 2)
            | dict_bits,
    );
    if !single_segment {
        let exp = window.ilog2() - 10;
        let base = 1u64 << (exp + 10);
        let mantissa = u32::try_from((window - base) / (base >> 3)).unwrap();
        out.push(u8::try_from((exp << 3) | mantissa).unwrap());
    }
    if let Some(id) = dict_id {
        out.extend_from_slice(&id.to_le_bytes());
    }
    if let Some(size) = content_size {
        match fcs_code {
            0 => out.push(u8::try_from(size).unwrap()),
            1 => out.extend_from_slice(&u16::try_from(size - 256).unwrap().to_le_bytes()),
            2 => out.extend_from_slice(&u32::try_from(size).unwrap().to_le_bytes()),
            3 => out.extend_from_slice(&size.to_le_bytes()),
            _ => unreachable!("fcs_code is 0..=3 by construction"),
        }
    }
}

fn header_no_magic(out: &mut Vec<u8>, window: u64) {
    out.push(0x04);
    let exp = window.ilog2() - 10;
    let base = 1u64 << (exp + 10);
    let mantissa = u32::try_from((window - base) / (base >> 3)).unwrap();
    out.push(u8::try_from((exp << 3) | mantissa).unwrap());
}

fn raw_literals(data: &[u8]) -> Vec<u8> {
    let size = data.len();
    let mut out = Vec::new();
    if size < 32 {
        out.push(u8::try_from(size << 3).unwrap());
    } else if size < 4096 {
        let v = (1u32 << 2) | (u32::try_from(size).unwrap() << 4);
        out.extend_from_slice(&v.to_le_bytes()[..2]);
    } else {
        let v = (3u32 << 2) | (u32::try_from(size).unwrap() << 4);
        out.extend_from_slice(&v.to_le_bytes()[..3]);
    }
    out.extend_from_slice(data);
    out
}

fn rle_literals(symbol: u8, size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    if size < 32 {
        out.push(1 | u8::try_from(size << 3).unwrap());
    } else if size < 4096 {
        let v = 1u32 | (1u32 << 2) | (u32::try_from(size).unwrap() << 4);
        out.extend_from_slice(&v.to_le_bytes()[..2]);
    } else {
        let v = 1u32 | (3u32 << 2) | (u32::try_from(size).unwrap() << 4);
        out.extend_from_slice(&v.to_le_bytes()[..3]);
    }
    out.push(symbol);
    out
}

fn compressed_literals_header(
    kind: u8,
    size_format: u8,
    regenerated: u32,
    compressed: u32,
) -> Vec<u8> {
    match size_format {
        0 | 1 => {
            let v = u32::from(kind)
                | (u32::from(size_format) << 2)
                | (regenerated << 4)
                | (compressed << 14);
            v.to_le_bytes()[..3].to_vec()
        }
        2 => {
            let v = u32::from(kind)
                | (u32::from(size_format) << 2)
                | (regenerated << 4)
                | (compressed << 18);
            v.to_le_bytes()[..4].to_vec()
        }
        3 => {
            let v = u32::from(kind)
                | (u32::from(size_format) << 2)
                | (regenerated << 4)
                | (compressed << 22);
            let mut out = v.to_le_bytes()[..4].to_vec();
            out.push(u8::try_from(compressed >> 10).unwrap());
            out
        }
        _ => unreachable!("size_format is 0..=3 by construction"),
    }
}

fn direct_tree(weights: &[u8]) -> Vec<u8> {
    let mut out = vec![u8::try_from(127 + weights.len()).unwrap()];
    for (n, &w) in weights.iter().enumerate() {
        if n % 2 == 0 {
            out.push(w << 4);
        } else {
            let last = out.len() - 1;
            out[last] |= w & 0x0F;
        }
    }
    out
}

fn assign_codes(weights: &[u8]) -> (u8, Vec<u32>) {
    let mut sum = 0u32;
    for &w in weights {
        if w > 0 {
            sum += 1u32 << (w - 1);
        }
    }
    let max_bits = u8::try_from(if sum.is_power_of_two() {
        sum.trailing_zeros()
    } else {
        sum.ilog2() + 1
    })
    .unwrap();
    let mut order: Vec<usize> = (0..weights.len()).filter(|&i| weights[i] > 0).collect();
    order.sort_by_key(|&i| weights[i]);
    let mut codes = vec![0u32; weights.len()];
    let mut u_start = 0usize;
    for &i in &order {
        let w = weights[i];
        let nb_bits = max_bits + 1 - w;
        let length = 1usize << (w - 1);
        codes[i] = u32::try_from(u_start).unwrap() >> (max_bits - nb_bits);
        u_start += length;
    }
    (max_bits, codes)
}

fn encode_huffman_stream(weights: &[u8], symbols: &[u8]) -> Vec<u8> {
    let (max_bits, codes) = assign_codes(weights);
    let mut bits: Vec<u8> = Vec::new();
    for &sym in symbols.iter().rev() {
        let nb_bits = max_bits + 1 - weights[sym as usize];
        for i in 0..nb_bits {
            bits.push(u8::try_from((codes[sym as usize] >> i) & 1).unwrap());
        }
    }
    bits.push(1);
    let mut out = vec![0u8; bits.len().div_ceil(8)];
    for (i, &b) in bits.iter().enumerate() {
        out[i / 8] |= b << (i % 8);
    }
    out
}

fn encode_huffman_4stream(weights: &[u8], data: &[u8]) -> Vec<u8> {
    let segment_size = data.len().div_ceil(4);
    let segments: Vec<&[u8]> = (0..4)
        .map(|i| {
            let start = (i * segment_size).min(data.len());
            let end = ((i + 1) * segment_size).min(data.len());
            &data[start..end]
        })
        .collect();
    let encoded: Vec<Vec<u8>> = segments
        .iter()
        .map(|s| encode_huffman_stream(weights, s))
        .collect();
    let mut out = Vec::new();
    for e in &encoded[..3] {
        out.extend_from_slice(&u16::try_from(e.len()).unwrap().to_le_bytes());
    }
    for e in &encoded {
        out.extend_from_slice(e);
    }
    out
}

fn compressed_literals_block_1stream(data: &[u8]) -> Vec<u8> {
    let tree = direct_tree(&[1, 1]);
    // The decoder appends an implied last weight (2) after parsing the tree,
    // so streams are encoded with the full [1, 1, 2] weights.
    let stream = encode_huffman_stream(&[1, 1, 2], data);
    let compressed = tree.len() + stream.len();
    let mut block = compressed_literals_header(
        2,
        0,
        u32::try_from(data.len()).unwrap(),
        u32::try_from(compressed).unwrap(),
    );
    block.extend_from_slice(&tree);
    block.extend_from_slice(&stream);
    block.push(0);
    block
}

fn compressed_literals_block_4stream(data: &[u8], size_format: u8) -> Vec<u8> {
    let tree = direct_tree(&[1, 1]);
    let stream = encode_huffman_4stream(&[1, 1, 2], data);
    let compressed = tree.len() + stream.len();
    let mut block = compressed_literals_header(
        2,
        size_format,
        u32::try_from(data.len()).unwrap(),
        u32::try_from(compressed).unwrap(),
    );
    block.extend_from_slice(&tree);
    block.extend_from_slice(&stream);
    block.push(0);
    block
}

fn treeless_literals_block_1stream(data: &[u8]) -> Vec<u8> {
    let stream = encode_huffman_stream(&[1, 1, 2], data);
    let mut block = compressed_literals_header(
        3,
        0,
        u32::try_from(data.len()).unwrap(),
        u32::try_from(stream.len()).unwrap(),
    );
    block.extend_from_slice(&stream);
    block.push(0);
    block
}

const LL_BASE: &[u32] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];
const LL_BITS: &[u8] = &[
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];
const OF_BASE: &[u32] = &[
    0,
    1,
    1,
    5,
    13,
    29,
    61,
    125,
    253,
    509,
    1021,
    2045,
    4093,
    8189,
    16381,
    32765,
    65533,
    131_069,
    262_141,
    524_285,
    1_048_573,
    2_097_149,
    4_194_301,
    8_388_605,
    16_777_213,
    33_554_429,
    67_108_861,
    134_217_725,
    268_435_453,
    536_870_909,
    1_073_741_821,
    2_147_483_645,
];
const OF_BITS: &[u8] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31,
];
const ML_BASE: &[u32] = &[
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027,
    2051, 4099, 8195, 16387, 32771, 65539,
];
const ML_BITS: &[u8] = &[
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

/// Bitstream from reads in decoder read order, placed descending
/// (last read lowest, end mark highest).
fn bitstream_from_reads(reads: &[(u32, u32)]) -> Vec<u8> {
    let total: u32 = reads.iter().map(|r| r.1).sum();
    let mut container: u64 = 0;
    let mut cursor = total;
    for &(value, n) in reads {
        if n > 0 {
            container |= u64::from(value) << (cursor - n);
            cursor -= n;
        }
    }
    container |= 1u64 << total;
    let mut out = Vec::new();
    for i in 0..(total + 1).div_ceil(8) {
        out.push(u8::try_from((container >> (i * 8)) & 0xFF).unwrap());
    }
    out
}

fn write_nb_seq(out: &mut Vec<u8>, nb_seq: u32) {
    if nb_seq < 128 {
        out.push(u8::try_from(nb_seq).unwrap());
    } else if nb_seq < 0x7F00 {
        out.push(u8::try_from((nb_seq >> 8) + 0x80).unwrap());
        out.push(u8::try_from(nb_seq & 0xFF).unwrap());
    } else {
        out.push(0xFF);
        out.extend_from_slice(&u16::try_from(nb_seq - 0x7F00).unwrap().to_le_bytes());
    }
}

/// RLE-mode sequences: all sequences share `(ll_code, of_code, ml_code)`;
/// `values` are `(ll_len, of_len, ml_len)` per sequence. `of_code == 0`
/// is a repcode (no extra bits); `of_code >= 2` is a plain offset.
fn rle_sequences_bitstream(
    ll_code: u8,
    of_code: u8,
    ml_code: u8,
    values: &[(u32, u32, u32)],
) -> Vec<u8> {
    let mut reads: Vec<(u32, u32)> = Vec::new();
    for &(ll_len, of_len, ml_len) in values {
        if OF_BITS[of_code as usize] > 0 {
            reads.push((
                of_len - OF_BASE[of_code as usize],
                u32::from(OF_BITS[of_code as usize]),
            ));
        }
        if ML_BITS[ml_code as usize] > 0 {
            reads.push((
                ml_len - ML_BASE[ml_code as usize],
                u32::from(ML_BITS[ml_code as usize]),
            ));
        }
        if LL_BITS[ll_code as usize] > 0 {
            reads.push((
                ll_len - LL_BASE[ll_code as usize],
                u32::from(LL_BITS[ll_code as usize]),
            ));
        }
    }
    bitstream_from_reads(&reads)
}

fn rle_sequences_section(
    ll_code: u8,
    of_code: u8,
    ml_code: u8,
    values: &[(u32, u32, u32)],
) -> Vec<u8> {
    let mut out = Vec::new();
    write_nb_seq(&mut out, u32::try_from(values.len()).unwrap());
    out.push(0x54); // all RLE mode bits
    out.push(ll_code);
    out.push(of_code);
    out.push(ml_code);
    out.extend_from_slice(&rle_sequences_bitstream(ll_code, of_code, ml_code, values));
    out
}

fn repeat_sequences_section(
    ll_code: u8,
    of_code: u8,
    ml_code: u8,
    values: &[(u32, u32, u32)],
) -> Vec<u8> {
    let mut out = Vec::new();
    write_nb_seq(&mut out, u32::try_from(values.len()).unwrap());
    out.push(0xFC); // all Repeat mode bits
    out.extend_from_slice(&rle_sequences_bitstream(ll_code, of_code, ml_code, values));
    out
}

/// Basic-mode single sequence: LL code 2 (len 2), OF code 3 (offset 6),
/// ML code 1 (len 4). Initial states (ll 24, off 5, ml 1) probed
/// against the decoder.
fn basic_single_sequence_section() -> Vec<u8> {
    let reads = [(24u32, 6u32), (5, 5), (1, 6), (1, 3), (0, 0), (0, 0)];
    let mut out = Vec::new();
    out.push(1);
    out.push(0x00); // all Basic
    out.extend_from_slice(&bitstream_from_reads(&reads));
    out
}

fn compressed_block(literals: Vec<u8>, sequences: Vec<u8>) -> Vec<u8> {
    let mut block = literals;
    block.extend(sequences);
    block
}

/// Frame from `(last, kind, header_size, payload)` blocks. If
/// `checksum` is `Some`, the header sets the checksum flag and the
/// checksum of the given content is appended.
fn frame_from_blocks(
    window: u64,
    content_size: Option<u64>,
    fcs_code: u8,
    dict_id: Option<u32>,
    blocks: &[(bool, u8, u32, Vec<u8>)],
    content_for_checksum: Option<&[u8]>,
) -> Vec<u8> {
    let mut frame = Vec::new();
    let effective_window = match content_size {
        Some(size) if size > window => size.next_power_of_two(),
        _ => window,
    };
    frame_header_raw(
        &mut frame,
        effective_window,
        content_size,
        fcs_code,
        false,
        dict_id,
        content_for_checksum.is_some(),
    );
    for (last, kind, size, payload) in blocks {
        frame.extend_from_slice(&block_header(*last, *kind, *size));
        frame.extend_from_slice(payload);
    }
    if let Some(content) = content_for_checksum {
        write_checksum(zstd::format::checksum::checksum(content), &mut frame);
    }
    frame
}

fn decode_bulk(frame: &[u8], capacity: usize) -> Result<Vec<u8>, Error> {
    Decompressor::default().decompress(frame, capacity)
}

fn decode_bulk_dict(frame: &[u8], dict: &[u8], capacity: usize) -> Result<Vec<u8>, Error> {
    Decompressor::with_dictionary(dict)?.decompress(frame, capacity)
}

fn decode_stream_write(frame: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut dec = zstd::stream::write::Decoder::new(&mut out);
    dec.write_all(frame).map_err(Error::from)?;
    dec.flush().map_err(Error::from)?;
    Ok(out)
}

fn decode_stream_write_split(frame: &[u8], split: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut dec = zstd::stream::write::Decoder::new(&mut out);
    dec.write_all(&frame[..split.min(frame.len())])
        .map_err(Error::from)?;
    dec.write_all(&frame[split.min(frame.len())..])
        .map_err(Error::from)?;
    dec.flush().map_err(Error::from)?;
    Ok(out)
}

fn decode_stream_write_dict_split(
    frame: &[u8],
    dict: &[u8],
    split: usize,
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut dec = zstd::stream::write::Decoder::with_dictionary(&mut out, dict)?;
    dec.write_all(&frame[..split.min(frame.len())])
        .map_err(Error::from)?;
    dec.write_all(&frame[split.min(frame.len())..])
        .map_err(Error::from)?;
    dec.flush().map_err(Error::from)?;
    Ok(out)
}

fn decode_stream_read(frame: &[u8]) -> Result<Vec<u8>, Error> {
    let mut dec = zstd::stream::read::Decoder::new(frame);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).map_err(Error::from)?;
    Ok(out)
}

#[test]
fn frame_header_fcs_codes_decode_exactly() {
    // Non-single-segment: FCS 0 means unknown size (no field), and FCS 1
    // for a size below 256 underflows, so the valid codes are 2/3 for
    // 42 and 1/2/3 for larger sizes (mirrors C's minFcsCode bump).
    for (size, codes) in [
        (42u64, vec![2u8, 3]),
        (300, vec![1u8, 2, 3]),
        (65_791, vec![1u8, 2, 3]),
    ] {
        let payload: Vec<u8> = (0..size)
            .map(|i| u8::try_from((i * 37) % 251).unwrap())
            .collect();
        for code in codes {
            let frame = frame_from_blocks(
                1024,
                Some(size),
                code,
                None,
                &[(true, 0, u32::try_from(size).unwrap(), payload.clone())],
                None,
            );
            assert_eq!(
                decode_bulk(&frame, usize::try_from(size).unwrap()).unwrap(),
                payload,
                "fcs_code {code} size {size}"
            );
            assert_eq!(
                decode_stream_read(&frame).unwrap(),
                payload,
                "fcs_code {code} stream"
            );
        }
    }
    let payload: Vec<u8> = (0..42).map(|i| u8::try_from(i * 3).unwrap()).collect();
    let frame = frame_from_blocks(1024, None, 0, None, &[(true, 0, 42, payload.clone())], None);
    assert_eq!(decode_bulk(&frame, 42).unwrap(), payload);
}

#[test]
fn frame_header_single_segment_and_window_descriptors() {
    for size in [0u64, 42, 300] {
        let payload: Vec<u8> = (0..size)
            .map(|i| u8::try_from(i * 5 % 256).unwrap())
            .collect();
        for code in [0u8, 3] {
            if size >= 256 && code == 0 {
                continue;
            }
            let mut frame = Vec::new();
            frame_header_raw(&mut frame, size, Some(size), code, true, None, false);
            frame.extend_from_slice(&block_header(true, 0, u32::try_from(size).unwrap()));
            frame.extend_from_slice(&payload);
            assert_eq!(
                decode_bulk(&frame, usize::try_from(size).unwrap()).unwrap(),
                payload,
                "single-segment size {size} fcs {code}"
            );
        }
    }
    let payload = b"0123456789";
    for exp in 0..=11u32 {
        for mantissa in [0u32, 3, 7] {
            let base = 1u64 << (exp + 10);
            let window = base + (base >> 3) * u64::from(mantissa);
            let frame = frame_from_blocks(
                window,
                None,
                0,
                None,
                &[(true, 0, 10, payload.to_vec())],
                None,
            );
            assert_eq!(
                decode_bulk(&frame, 10).unwrap(),
                payload,
                "window exp {exp} mantissa {mantissa}"
            );
        }
    }
    // Window log 30: the largest window accepted on 32-bit targets too
    // (log 31 is accepted only on 64-bit, per parse.rs).
    let frame = frame_from_blocks(
        1u64 << 30,
        None,
        0,
        None,
        &[(true, 0, 10, payload.to_vec())],
        None,
    );
    assert_eq!(decode_bulk(&frame, 10).unwrap(), payload);
    assert_matches!(
        decode_bulk(&MAGIC, 10),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header",
        "header-only must fail"
    );
}

#[test]
fn frame_header_no_magic_rejected() {
    let mut frame = Vec::new();
    header_no_magic(&mut frame, 1024);
    frame.extend_from_slice(&block_header(true, 0, 3));
    frame.extend_from_slice(b"abc");
    assert_matches!(
        decode_bulk(&frame, 3),
        Err(e) if matches!(e, Error::InvalidChecksum) && e.to_string() == "invalid checksum",
        "no-magic frame must be rejected"
    );
    assert_matches!(
        decode_stream_write(&frame),
        Err(e) if matches!(e, Error::Io(_)) && e.to_string() == "I/O error: invalid checksum",
        "no-magic stream must be rejected"
    );
}

#[test]
fn frame_header_dict_id_with_raw_dict() {
    let frame = frame_from_blocks(
        1024,
        Some(3),
        2,
        Some(42),
        &[(true, 0, 3, b"abc".to_vec())],
        None,
    );
    assert_eq!(decode_bulk_dict(&frame, DICT16, 3).unwrap(), b"abc");
    assert_eq!(decode_bulk(&frame, 3).unwrap(), b"abc");
}

#[test]
fn literals_simple_raw_and_rle_all_size_formats() {
    for size in [0usize, 1, 31, 32, 100, 4095, 4096, 5000] {
        let data: Vec<u8> = (0..size).map(|i| u8::try_from(i % 251).unwrap()).collect();
        let block = compressed_block(raw_literals(&data), vec![0]);
        let frame = frame_from_blocks(
            8192,
            None,
            0,
            None,
            &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
            None,
        );
        assert_eq!(
            decode_bulk(&frame, size).unwrap(),
            data,
            "raw literals size {size}"
        );
    }
    for size in [0usize, 1, 31, 32, 4095, 4096, 5000] {
        let block = compressed_block(rle_literals(b'Z', size), vec![0]);
        let frame = frame_from_blocks(
            8192,
            None,
            0,
            None,
            &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
            None,
        );
        assert_eq!(
            decode_bulk(&frame, size).unwrap(),
            vec![b'Z'; size],
            "rle literals size {size}"
        );
    }
    let mut bad = compressed_block(raw_literals(b"hello"), vec![0]);
    bad.pop();
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(bad.len()).unwrap(), bad)],
        None,
    );
    assert_matches!(
        decode_bulk(&frame, 5),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "missing nbSeq must fail"
    );
    let mut bad2 = compressed_block(rle_literals(b'Z', 5), vec![0]);
    bad2.pop();
    bad2.pop();
    let frame2 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(bad2.len()).unwrap(), bad2)],
        None,
    );
    assert_matches!(
        decode_bulk(&frame2, 5),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "missing RLE symbol must fail"
    );
    let mut trailing = compressed_block(raw_literals(b"hi"), vec![0]);
    trailing.push(0xFF);
    let frame3 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(trailing.len()).unwrap(), trailing)],
        None,
    );
    assert_matches!(
        decode_bulk(&frame3, 2),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "trailing byte in block must fail"
    );
}

#[test]
fn literals_compressed_direct_huffman_1_and_4_stream() {
    let data: Vec<u8> = (0..32).map(|i| u8::try_from(i % 2).unwrap()).collect();
    let block = compressed_literals_block_1stream(&data);
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
        None,
    );
    assert_eq!(
        decode_bulk(&frame, 32).unwrap(),
        data,
        "1-stream direct tree"
    );
    let data20: Vec<u8> = (0..20).map(|i| u8::try_from(i % 2).unwrap()).collect();
    for sf in [1u8, 2] {
        let block = compressed_literals_block_4stream(&data20, sf);
        let frame = frame_from_blocks(
            1024,
            None,
            0,
            None,
            &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
            None,
        );
        assert_eq!(
            decode_bulk(&frame, 20).unwrap(),
            data20,
            "4-stream size_format {sf}"
        );
    }
    let tree = direct_tree(&[2, 2]);
    let mut bad = compressed_literals_header(2, 0, 4, u32::try_from(tree.len()).unwrap());
    bad.extend_from_slice(&tree);
    bad.push(0);
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(bad.len()).unwrap(), bad)],
        None,
    );
    assert_matches!(
        decode_bulk(&frame, 4),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "invalid Huffman tree must fail"
    );
    let mut truncated = compressed_literals_block_1stream(&data);
    truncated.pop();
    truncated.pop();
    let frame2 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(truncated.len()).unwrap(), truncated)],
        None,
    );
    assert_matches!(
        decode_bulk(&frame2, 32),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "truncated Huffman stream must fail"
    );
}

#[test]
fn literals_treeless_reuses_previous_tree() {
    let first: Vec<u8> = (0..16).map(|i| u8::try_from(i % 2).unwrap()).collect();
    let second: Vec<u8> = (0..16)
        .map(|i| u8::try_from((i + 1) % 2).unwrap())
        .collect();
    let b1 = compressed_literals_block_1stream(&first);
    let b2 = treeless_literals_block_1stream(&second);
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[
            (false, 2, u32::try_from(b1.len()).unwrap(), b1),
            (true, 2, u32::try_from(b2.len()).unwrap(), b2.clone()),
        ],
        None,
    );
    let mut expected = first;
    expected.extend_from_slice(&second);
    assert_eq!(
        decode_bulk(&frame, 32).unwrap(),
        expected,
        "treeless second block"
    );
    let frame2 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(b2.len()).unwrap(), b2)],
        None,
    );
    assert_matches!(
        decode_bulk(&frame2, 16),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "treeless first block must fail"
    );
}

#[test]
fn sequences_rle_single_and_multi() {
    let block = compressed_block(
        raw_literals(b"XY"),
        rle_sequences_section(2, 4, 2, &[(2, 16, 5)]),
    );
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
        None,
    );
    assert_eq!(decode_bulk_dict(&frame, DICT16, 7).unwrap(), b"XY23456");
    assert_matches!(
        decode_bulk(&frame, 7),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "dict offset without dict must fail"
    );
    let block2 = compressed_block(
        raw_literals(&[]),
        rle_sequences_section(0, 3, 0, &[(0, 5, 3), (0, 6, 3), (0, 7, 3)]),
    );
    let frame2 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block2.len()).unwrap(), block2)],
        None,
    );
    assert_eq!(
        decode_bulk_dict(&frame2, DICT16, 9).unwrap(),
        vec![b'b', b'c', b'd', b'd', b'e', b'f', b'f', b'b', b'c'],
        "multi RLE sequences"
    );
    let block3 = compressed_block(
        raw_literals(b"abcd"),
        rle_sequences_section(0, 3, 0, &[(0, 5, 3), (0, 6, 3)]),
    );
    let frame3 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block3.len()).unwrap(), block3)],
        None,
    );
    assert_eq!(
        decode_bulk_dict(&frame3, DICT16, 10).unwrap(),
        b"bcddefabcd"
    );
}

#[test]
fn sequences_nb_seq_two_and_three_byte_encodings() {
    for nb in [128u32, 129] {
        let values = vec![(0, 0, 3); nb as usize];
        let block = compressed_block(raw_literals(&[]), rle_sequences_section(0, 0, 0, &values));
        let frame = frame_from_blocks(
            1024,
            None,
            0,
            None,
            &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
            None,
        );
        let out = decode_bulk_dict(&frame, DICT16, nb as usize * 3).unwrap();
        assert_eq!(out.len(), nb as usize * 3);
        assert_eq!(&out[..3], b"cde");
        assert!(
            out[3..].iter().all(|&b| b == b'e'),
            "nbSeq {nb}: repcode tail must be 'e'"
        );
    }
    let nb = 0x7F00u32;
    let values = vec![(0, 0, 3); nb as usize];
    let block = compressed_block(raw_literals(&[]), rle_sequences_section(0, 0, 0, &values));
    // Known content size so the helper bumps the window above the 96K output.
    let frame = frame_from_blocks(
        1024,
        Some(u64::try_from(nb as usize * 3).unwrap()),
        2,
        None,
        &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
        None,
    );
    let out = decode_bulk_dict(&frame, DICT16, nb as usize * 3).unwrap();
    assert_eq!(out.len(), nb as usize * 3);
    assert_eq!(&out[..3], b"cde");
    assert!(out[3..].iter().all(|&b| b == b'e'));
    let mut block0 = raw_literals(b"AB");
    write_nb_seq(&mut block0, 0);
    let frame0 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block0.len()).unwrap(), block0)],
        None,
    );
    assert_eq!(decode_bulk(&frame0, 2).unwrap(), b"AB");
}

#[test]
fn sequences_basic_single_and_repeat_after_basic() {
    let block = compressed_block(raw_literals(b"XY"), basic_single_sequence_section());
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block.len()).unwrap(), block.clone())],
        None,
    );
    assert_eq!(decode_bulk_dict(&frame, DICT16, 6).unwrap(), b"XYcdef");
    let mut repeat_block = raw_literals(b"XY");
    repeat_block.push(1);
    repeat_block.push(0xFC);
    repeat_block.extend_from_slice(&basic_single_sequence_section()[2..]);
    let frame2 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[
            (false, 2, u32::try_from(block.len()).unwrap(), block),
            (
                true,
                2,
                u32::try_from(repeat_block.len()).unwrap(),
                repeat_block,
            ),
        ],
        None,
    );
    assert_eq!(
        decode_bulk_dict(&frame2, DICT16, 12).unwrap(),
        b"XYcdefXYcdef",
        "repeat after Basic"
    );
}

#[test]
fn sequences_repeat_after_rle_and_repeat_without_history() {
    let first = compressed_block(
        raw_literals(b"XY"),
        rle_sequences_section(2, 4, 2, &[(2, 16, 5)]),
    );
    let second = compressed_block(
        raw_literals(b"XY"),
        repeat_sequences_section(2, 4, 2, &[(2, 16, 5)]),
    );
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[
            (false, 2, u32::try_from(first.len()).unwrap(), first),
            (
                true,
                2,
                u32::try_from(second.len()).unwrap(),
                second.clone(),
            ),
        ],
        None,
    );
    // Second block's offset 16 is relative to the new position, so it
    // copies dict bytes shifted by the first block's output ("9abcd"),
    // not the same bytes as the first block.
    assert_eq!(
        decode_bulk_dict(&frame, DICT16, 14).unwrap(),
        b"XY23456XY9abcd"
    );
    let frame2 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(second.len()).unwrap(), second)],
        None,
    );
    assert_matches!(
        decode_bulk_dict(&frame2, DICT16, 7),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "repeat without history must fail"
    );
}

#[test]
fn sequences_invalid_tables_and_offsets_rejected() {
    let mut bad = compressed_block(raw_literals(b"XY"), vec![1, 0x55, 2, 4, 2, 0x13]);
    bad[5] = 0x55;
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(bad.len()).unwrap(), bad)],
        None,
    );
    assert_matches!(
        decode_bulk_dict(&frame, DICT16, 7),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "reserved seqHead bits must fail"
    );
    for (ll, of, ml) in [(36u8, 4u8, 2u8), (2, 32, 2), (2, 4, 53)] {
        let seq = vec![1, 0x54, ll, of, ml, 0x13];
        let block = compressed_block(raw_literals(b"XY"), seq);
        let frame = frame_from_blocks(
            1024,
            None,
            0,
            None,
            &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
            None,
        );
        assert_matches!(
            decode_bulk_dict(&frame, DICT16, 7),
            Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
            "RLE symbol ({ll},{of},{ml}) out of range must fail"
        );
    }
    let block = compressed_block(
        raw_literals(b"XY"),
        rle_sequences_section(2, 4, 1, &[(2, 20, 4)]),
    );
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
        None,
    );
    assert_matches!(
        decode_bulk_dict(&frame, DICT16, 6),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "offset beyond window must fail"
    );
    let block2 = compressed_block(raw_literals(b"XY"), vec![1, 0xA8, 0x00]);
    let frame2 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block2.len()).unwrap(), block2)],
        None,
    );
    assert_matches!(
        decode_bulk_dict(&frame2, DICT16, 6),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "truncated Compressed table must fail"
    );
    let block3 = compressed_block(
        raw_literals(b"XY"),
        rle_sequences_section(2, 4, 2, &[(2, 16, 5)]),
    );
    let mut b3 = block3;
    let last = b3.len() - 1;
    b3[last] = 0;
    let frame3 = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(b3.len()).unwrap(), b3)],
        None,
    );
    assert_matches!(
        decode_bulk_dict(&frame3, DICT16, 7),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "bitstream without end mark must fail"
    );
}

#[test]
fn blocks_raw_rle_empty_and_multi_block_frame() {
    let frame = frame_from_blocks(
        1024,
        Some(15),
        2,
        None,
        // RLE block header size is the regenerated length (5); payload is 1 byte.
        &[
            (false, 0, 5, b"hello".to_vec()),
            (false, 1, 5, vec![b'A']),
            (true, 0, 5, b"world".to_vec()),
        ],
        Some(b"helloAAAAAworld"),
    );
    assert_eq!(decode_bulk(&frame, 15).unwrap(), b"helloAAAAAworld");
    assert_eq!(decode_stream_write(&frame).unwrap(), b"helloAAAAAworld");
    let mut manual2 = Vec::new();
    frame_header_raw(&mut manual2, 1024, None, 0, false, None, false);
    manual2.extend_from_slice(&block_header(false, 0, 0));
    manual2.extend_from_slice(&block_header(false, 2, 2));
    manual2.extend_from_slice(&[0, 0]);
    manual2.extend_from_slice(&block_header(true, 0, 3));
    manual2.extend_from_slice(b"xyz");
    assert_eq!(
        decode_bulk(&manual2, 3).unwrap(),
        b"xyz",
        "empty blocks must not disturb output"
    );
    let mut no_last = Vec::new();
    frame_header_raw(&mut no_last, 1024, None, 0, false, None, false);
    no_last.extend_from_slice(&block_header(false, 0, 3));
    no_last.extend_from_slice(b"abc");
    assert_matches!(
        decode_bulk(&no_last, 3),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "missing last block must fail"
    );
    let mut bad_kind = Vec::new();
    frame_header_raw(&mut bad_kind, 1024, None, 0, false, None, false);
    bad_kind.extend_from_slice(&block_header(true, 3, 1));
    bad_kind.push(b'A');
    assert_matches!(
        decode_bulk(&bad_kind, 1),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "reserved block kind must fail"
    );
    let mut mismatch = Vec::new();
    frame_header_raw(&mut mismatch, 1024, Some(10), 2, false, None, false);
    mismatch.extend_from_slice(&block_header(true, 0, 5));
    mismatch.extend_from_slice(b"hello");
    assert_matches!(
        decode_bulk(&mismatch, 10),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header",
        "content-size mismatch must fail"
    );
}

#[test]
fn checksum_correct_wrong_and_truncated() {
    let good = frame_from_blocks(
        1024,
        Some(5),
        2,
        None,
        &[(true, 0, 5, b"hello".to_vec())],
        Some(b"hello"),
    );
    assert_eq!(decode_bulk(&good, 5).unwrap(), b"hello");
    let mut bad = good.clone();
    let last = bad.len() - 1;
    bad[last] ^= 0xFF;
    assert_matches!(
        decode_bulk(&bad, 5),
        Err(e) if matches!(e, Error::ChecksumMismatch) && e.to_string() == "checksum mismatch",
        "wrong checksum must fail"
    );
    let truncated = good[..good.len() - 2].to_vec();
    assert_matches!(
        decode_bulk(&truncated, 5),
        Err(e) if matches!(e, Error::InvalidChecksum) && e.to_string() == "invalid checksum",
        "truncated checksum must fail"
    );
    let mut no_checksum = Vec::new();
    frame_header_raw(&mut no_checksum, 1024, Some(5), 2, false, None, true);
    no_checksum.extend_from_slice(&block_header(true, 0, 5));
    no_checksum.extend_from_slice(b"hello");
    assert_matches!(
        decode_bulk(&no_checksum, 5),
        Err(e) if matches!(e, Error::InvalidChecksum) && e.to_string() == "invalid checksum",
        "missing checksum must fail"
    );
}

#[test]
fn run_frame_test_simple_streaming_with_dict() {
    // Raw "ab" + RLE 'C' x3 + compressed block: literals "XY", then a
    // sequence LL 2 / OF code 3 (offset 5) / ML 3. Decoded prefix is
    // "abCCCXY", so offset 5 copies "CCC" byte-by-byte.
    let seq_block = compressed_block(
        raw_literals(b"XY"),
        rle_sequences_section(2, 3, 0, &[(2, 5, 3)]),
    );
    let expected = b"abCCCXYCCC";
    // "abCCC" (5) + literals "XY" (2) + match "CCC" (3) = 10 bytes.
    let frame = frame_from_blocks(
        1024,
        Some(10),
        2,
        None,
        &[
            (false, 0, 2, b"ab".to_vec()),
            (false, 1, 3, vec![b'C']),
            (true, 2, u32::try_from(seq_block.len()).unwrap(), seq_block),
        ],
        Some(expected),
    );
    assert_eq!(decode_bulk(&frame, 10).unwrap(), expected, "simple");
    for split in [0usize, 1, 5, frame.len() / 2, frame.len() - 1] {
        assert_eq!(
            decode_stream_write_split(&frame, split).unwrap(),
            expected,
            "streaming split {split}"
        );
    }
    assert_eq!(decode_stream_read(&frame).unwrap(), expected, "read stream");
    // Dictionary variant: same shape, match reaches into the dict.
    let dict_block = compressed_block(
        raw_literals(b"XY"),
        rle_sequences_section(2, 4, 2, &[(2, 16, 5)]),
    );
    let dict_frame = frame_from_blocks(
        1024,
        Some(7),
        2,
        Some(7),
        &[(
            true,
            2,
            u32::try_from(dict_block.len()).unwrap(),
            dict_block,
        )],
        None,
    );
    assert_eq!(
        decode_bulk_dict(&dict_frame, DICT16, 7).unwrap(),
        b"XY23456",
        "simple with dict"
    );
    for split in [0usize, 1, 4, dict_frame.len() / 2] {
        assert_eq!(
            decode_stream_write_dict_split(&dict_frame, DICT16, split).unwrap(),
            b"XY23456",
            "streaming with dict split {split}"
        );
    }
}

#[test]
fn prepared_dict_hand_built_frame() {
    let dict = fuzzer_frames::mdict_make_dict(1, b'A');
    let prepared = DecoderDictionary::try_copy(&dict).unwrap();
    let block = compressed_block(
        raw_literals(b"XY"),
        rle_sequences_section(2, 4, 1, &[(2, 16, 4)]),
    );
    let frame = frame_from_blocks(
        1024,
        Some(6),
        2,
        Some(1),
        &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
        None,
    );
    let mut d = Decompressor::with_prepared_dictionary(&prepared);
    assert_eq!(d.decompress(&frame, 6).unwrap(), b"XYAAAA");
    // Offset 19 from position 2 reaches one byte before the 16-byte dict
    // content (into the dict header); offsets <= 18 stay inside the content.
    let block2 = compressed_block(
        raw_literals(b"XY"),
        rle_sequences_section(2, 4, 1, &[(2, 19, 4)]),
    );
    let frame2 = frame_from_blocks(
        1024,
        Some(6),
        2,
        Some(1),
        &[(true, 2, u32::try_from(block2.len()).unwrap(), block2)],
        None,
    );
    assert_matches!(
        d.decompress(&frame2, 6),
        Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block",
        "match into prepared dict header must fail"
    );
}

#[test]
fn bare_compressed_block_without_header_is_rejected() {
    let block = compressed_block(raw_literals(b"hello"), vec![0]);
    assert_matches!(
        decode_bulk(&block, 5),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header",
        "bare block must be rejected"
    );
    assert_matches!(
        decode_stream_write(&block),
        Err(e) if matches!(e, Error::Io(_)) && e.to_string() == "I/O error: invalid frame header",
        "bare block stream must be rejected"
    );
    let mut with_block_header = block_header(true, 2, u32::try_from(block.len()).unwrap()).to_vec();
    with_block_header.extend_from_slice(&block);
    assert_matches!(
        decode_bulk(&with_block_header, 5),
        Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
    );
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7A97_4B70);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_449D_4344_43B7);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49D5_436F_55E0);
        z ^ (z >> 31)
    }
    fn byte(&mut self) -> u8 {
        u8::try_from(self.next() & 0xFF).unwrap()
    }
}

#[test]
fn deterministic_corpus_frames_round_trip() {
    let mut rng = SplitMix64(0xC0FF_EE11);
    for trial in 0..20 {
        // Each block is (header_size, kind, payload, expected_output).
        let mut blocks: Vec<(u32, u8, Vec<u8>, Vec<u8>)> = Vec::new();
        let nb_blocks = usize::try_from(rng.next() % 3 + 1).unwrap();
        for _ in 0..nb_blocks {
            match rng.next() % 3 {
                0 => {
                    let len = usize::try_from(rng.next() % 40).unwrap();
                    let data: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
                    blocks.push((u32::try_from(len).unwrap(), 0, data.clone(), data));
                }
                1 => {
                    let len = usize::try_from(rng.next() % 20 + 1).unwrap();
                    let sym = rng.byte();
                    // RLE block header size is the regenerated length; payload is 1 byte.
                    blocks.push((u32::try_from(len).unwrap(), 1, vec![sym], vec![sym; len]));
                }
                _ => {
                    let len = usize::try_from(rng.next() % 24 + 8).unwrap();
                    let data: Vec<u8> = (0..len)
                        .map(|_| u8::try_from(rng.next() % 2).unwrap())
                        .collect();
                    let block = compressed_literals_block_1stream(&data);
                    blocks.push((u32::try_from(block.len()).unwrap(), 2, block, data));
                }
            }
        }
        let expected: Vec<u8> = blocks.iter().flat_map(|b| b.3.iter().copied()).collect();
        let exp = rng.next() % 12;
        let base = 1u64 << (exp + 10);
        let window = base + (base >> 3) * (rng.next() % 8);
        let content = u64::try_from(expected.len()).unwrap();
        let fcs = if content < 256 {
            // Non-single-segment: FCS 0 is unknown and FCS 1 underflows,
            // so use 2 or 3.
            u8::try_from(rng.next() % 2 + 2).unwrap()
        } else {
            u8::try_from(rng.next() % 3 + 1).unwrap()
        };
        let frame_blocks: Vec<(bool, u8, u32, Vec<u8>)> = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (i + 1 == blocks.len(), b.1, b.0, b.2.clone()))
            .collect();
        let frame = frame_from_blocks(
            window,
            Some(content),
            fcs,
            None,
            &frame_blocks,
            Some(&expected),
        );
        assert_eq!(
            decode_bulk(&frame, expected.len()).unwrap(),
            expected,
            "corpus trial {trial}"
        );
        assert_eq!(
            decode_stream_write(&frame).unwrap(),
            expected,
            "corpus trial {trial} stream"
        );
    }
    let mut x = 0x5EEDu64;
    let mut data = Vec::new();
    while data.len() < 300 {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        data.push(u8::try_from((x >> 33) % 256).unwrap());
    }
    let frame = Compressor::new(3).unwrap().compress(&data).unwrap();
    assert_eq!(decode_bulk(&frame, data.len()).unwrap(), data);
}

#[test]
fn stream_split_every_position_matches_unsplit() {
    let block = compressed_block(
        raw_literals(b"abcde"),
        rle_sequences_section(5, 3, 0, &[(5, 5, 3)]),
    );
    let frame = frame_from_blocks(
        1024,
        None,
        0,
        None,
        &[(true, 2, u32::try_from(block.len()).unwrap(), block)],
        None,
    );
    let reference = decode_stream_write(&frame).unwrap();
    for split in 0..frame.len() {
        assert_eq!(
            decode_stream_write_split(&frame, split).unwrap(),
            reference,
            "split {split}"
        );
    }
    let truncated = &frame[..frame.len() - 1];
    assert_matches!(
        decode_stream_write(truncated),
        Err(e) if matches!(e, Error::Io(_)) && e.to_string() == "I/O error: invalid block",
        "truncated frame must fail unsplit"
    );
    for split in 0..truncated.len() {
        assert_matches!(
            decode_stream_write_split(truncated, split),
            Err(e) if matches!(e, Error::Io(_)) && e.to_string() == "I/O error: invalid block",
            "truncated split {split} must fail"
        );
    }
}
