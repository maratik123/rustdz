//! Block building: raw/RLE/compressed selection (Phase 3, subtask 3.1.4).
//!
//! A single block caps at 128 KiB regenerated size. Selection rule: raw
//! (default), RLE (all bytes identical), or compressed (any other data when
//! it beats the raw encoding).

use super::sequences::CompressSeq;
use crate::error::Error;

use super::btlazy2::btlazy2_sequences;
use super::btopt_sequences::{btopt_sequences, btultra2_sequences};
use super::double_fast::double_fast_sequences;
use super::fast::fast_sequences;
use super::greedy::greedy_sequences;
use super::hash_table::{HashTable, hash_ptr};
use super::huffman::{HuffmanTable, build_table, encode_stream, encode_stream_4};
use super::lazy::lazy_sequences;
use super::lazy2::lazy2_sequences;
use super::match_finding::longest_match;
use super::params::{CParams, Strategy};
use super::sequences::encode_sequences;

/// Maximum regenerated size of a single block (C reference: 128 KiB).
const MAX_BLOCK_SIZE: usize = 131_072;

fn block_header_bytes(last: bool, kind: u8, size: u32) -> Vec<u8> {
    let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
    v.to_le_bytes()[..3].to_vec()
}

/// Encodes a raw block (3-byte header + raw bytes).
pub(crate) fn encode_raw_block(data: &[u8], last_block: bool) -> Vec<u8> {
    let size = u32::try_from(data.len()).unwrap_or(0);
    let mut out = block_header_bytes(last_block, 0, size);
    out.extend_from_slice(data);
    out
}

/// Encodes an RLE block (3-byte header + 1 body byte).
pub(crate) fn encode_rle_block(byte: u8, count: u32, last_block: bool) -> Vec<u8> {
    let mut out = block_header_bytes(last_block, 1, count);
    out.push(byte);
    out
}

fn encode_huffman_tree_header(table: &HuffmanTable) -> Result<Vec<u8>, Error> {
    // Direct mode: writes weights for symbols 0..o_size-1; the highest non-zero
    // symbol is implied at index o_size (C: op[0] = 128 + maxSymbolValue - 1).
    let Some(o_size) = table.weights().iter().rposition(|&w| w > 0) else {
        return Err(Error::InvalidHuffmanTable);
    };
    if o_size > 128 {
        return Err(Error::InvalidHuffmanTable);
    }
    let mut out = vec![u8::try_from(127 + o_size).map_err(|_| Error::InvalidHuffmanTable)?];
    let weights = table.weights();
    for chunk in weights[..o_size].chunks(2) {
        let w0 = chunk[0] << 4;
        let w1 = chunk.get(1).copied().unwrap_or(0) & 0x0F;
        out.push(w0 | w1);
    }
    Ok(out)
}

/// Literals section header: 2 bits kind (2 = compressed), 2 bits size format,
/// then regenerated/compressed sizes (bit order LSB-first, matching the parser).
fn literals_header_bytes(regenerated: u32, compressed: u32) -> Result<Vec<u8>, Error> {
    let (size_format, r_bits, c_bits) = if regenerated < 1024 && compressed < 1024 {
        (0u32, 10u32, 10u32)
    } else if regenerated < 16_384 && compressed < 16_384 {
        (2u32, 14u32, 14u32)
    } else if regenerated < 262_144 && compressed < 262_144 {
        (3u32, 18u32, 18u32)
    } else {
        return Err(Error::InvalidBlock);
    };
    let total_bits = 4 + r_bits + c_bits;
    let n_bytes = (total_bits as usize).div_ceil(8);
    let wide = 2u64
        | (u64::from(size_format) << 2)
        | (u64::from(regenerated) << 4)
        | (u64::from(compressed) << (4 + r_bits));
    let bytes = wide.to_le_bytes();
    Ok(bytes[..n_bytes].to_vec())
}

fn sequences_header_bytes(nb_seq: u32, modes: u8) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    if nb_seq < 128 {
        out.push(u8::try_from(nb_seq).map_err(|_| Error::InvalidBlock)?);
    } else if nb_seq < 0x7F00 {
        let byte = u8::try_from(128 + (nb_seq >> 8)).map_err(|_| Error::InvalidBlock)?;
        out.push(byte);
        out.push(u8::try_from(nb_seq & 0xFF).map_err(|_| Error::InvalidBlock)?);
    } else {
        out.push(0xFF);
        let v = nb_seq - 0x7F00;
        out.push(u8::try_from(v & 0xFF).map_err(|_| Error::InvalidBlock)?);
        out.push(u8::try_from(v >> 8).map_err(|_| Error::InvalidBlock)?);
    }
    out.push(modes);
    Ok(out)
}

/// Splits `data` into literal runs and sequences using longest-match finding.
fn build_sequences(data: &[u8], params: CParams) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    if params.strategy == Strategy::Fast {
        return fast_sequences(data, &params);
    }
    if params.strategy == Strategy::DFast {
        return double_fast_sequences(data, &params);
    }
    if params.strategy == Strategy::Greedy {
        return greedy_sequences(data, &params);
    }
    if params.strategy == Strategy::Lazy {
        return lazy_sequences(data, &params);
    }
    if params.strategy == Strategy::Lazy2 {
        return lazy2_sequences(data, &params);
    }
    if params.strategy == Strategy::BtLazy2 {
        return btlazy2_sequences(data, &params);
    }
    if params.strategy == Strategy::BtOpt {
        return btopt_sequences(data, &params, 0);
    }
    if params.strategy == Strategy::BtUltra {
        return btopt_sequences(data, &params, 2);
    }
    if params.strategy == Strategy::BtUltra2 {
        return btultra2_sequences(data, &params);
    }
    let window_size = 1usize << params.window_log;
    let mut table = HashTable::new(params.hash_log);
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    let mut pending_start = 0usize;
    let mut pos = 0usize;
    while pos < data.len() {
        let hash = hash_ptr(&data[pos..], params.hash_log, params.min_match);
        let min_match = usize::try_from(params.min_match).map_err(|_| Error::InvalidBlock)?;
        let match_found = longest_match(
            data,
            &table,
            pos,
            window_size,
            min_match,
            params.hash_log,
            params.min_match,
        );
        table.insert(hash, u32::try_from(pos).map_err(|_| Error::InvalidBlock)?);
        if let Some(m) = match_found {
            literals.extend_from_slice(&data[pending_start..pos]);
            sequences.push(CompressSeq::plain(
                u32::try_from(pos - pending_start).map_err(|_| Error::InvalidBlock)?,
                m.offset,
                m.length,
            )?);
            pos += m.length as usize;
            pending_start = pos;
        } else {
            pos += 1;
        }
    }
    if pending_start < data.len() {
        literals.extend_from_slice(&data[pending_start..]);
    }
    Ok((literals, sequences))
}

fn histogram(symbols: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    for &s in symbols {
        counts[usize::from(s)] += 1;
    }
    counts
}

/// Encodes a compressed block. Errors when the literals histogram cannot be
/// tabled (e.g. a single symbol), which the caller falls back to raw.
fn encode_compressed(data: &[u8], last_block: bool, params: CParams) -> Result<Vec<u8>, Error> {
    if data.is_empty() {
        return Err(Error::InvalidBlock);
    }
    let (literals, sequences) = build_sequences(data, params)?;
    let counts = histogram(&literals);
    let table = build_table(&counts, 11)?;
    let tree_header = encode_huffman_tree_header(&table)?;
    let stream = if literals.len() > 128 {
        encode_stream_4(&table, &literals)?
    } else {
        encode_stream(&table, &literals)?
    };
    let compressed_len = tree_header.len() + stream.len();
    let lit_header = literals_header_bytes(
        u32::try_from(literals.len()).map_err(|_| Error::InvalidBlock)?,
        u32::try_from(compressed_len).map_err(|_| Error::InvalidBlock)?,
    )?;
    let encoded_seq = encode_sequences(&sequences)?;
    let mut body = lit_header;
    body.extend_from_slice(&tree_header);
    body.extend_from_slice(&stream);
    if encoded_seq.nb_seq == 0 {
        body.push(0);
    } else {
        body.extend_from_slice(&sequences_header_bytes(
            encoded_seq.nb_seq,
            encoded_seq.modes,
        )?);
        body.extend_from_slice(&encoded_seq.src);
    }
    if body.len() > MAX_BLOCK_SIZE {
        return Err(Error::InvalidBlock);
    }
    let size = u32::try_from(body.len()).map_err(|_| Error::InvalidBlock)?;
    let mut block = block_header_bytes(last_block, 2, size);
    block.extend_from_slice(&body);
    Ok(block)
}

/// Encodes one block: raw/RLE/compressed selection.
fn encode_block(data: &[u8], last_block: bool, params: CParams) -> Result<Vec<u8>, Error> {
    if !data.is_empty() && data.iter().all(|&b| b == data[0]) {
        return Ok(encode_rle_block(
            data[0],
            u32::try_from(data.len()).map_err(|_| Error::InvalidBlock)?,
            last_block,
        ));
    }
    // Compressed attempt; fall back to raw when it is not smaller.
    match encode_compressed(data, last_block, params) {
        Ok(block) => {
            let raw_len = data.len() + 3;
            if block.len() < raw_len {
                Ok(block)
            } else {
                Ok(encode_raw_block(data, last_block))
            }
        }
        Err(_) => Ok(encode_raw_block(data, last_block)),
    }
}

/// Splits `data` into <= 128 KiB blocks and encodes each one. The last block is marked.
pub(crate) fn build_blocks(data: &[u8], params: CParams) -> Result<Vec<Vec<u8>>, Error> {
    let mut blocks = Vec::new();
    let mut rest = data;
    while rest.len() > MAX_BLOCK_SIZE {
        blocks.push(encode_block(&rest[..MAX_BLOCK_SIZE], false, params)?);
        rest = &rest[MAX_BLOCK_SIZE..];
    }
    blocks.push(encode_block(rest, true, params)?);
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_block_roundtrip() {
        let data = b"abcdef";
        let block = encode_raw_block(data, true);
        assert_eq!(block.len(), 3 + 6);
        assert_eq!(block[3], b'a');
    }

    #[test]
    fn rle_block_roundtrip() {
        let block = encode_rle_block(0xAA, 5, true);
        assert_eq!(block.len(), 4);
        assert_eq!(block[3], 0xAA);
    }

    #[test]
    fn build_sequences_finds_known_match() {
        let data = b"ABCDEFGHABCDEFGHABCDEFGH";
        let (literals, seq) = build_sequences(
            data,
            CParams {
                window_log: 20,
                chain_log: 16,
                hash_log: 8,
                search_log: 2,
                min_match: 3,
                target_length: 0,
                strategy: Strategy::BtUltra2,
            },
        )
        .unwrap();
        assert_eq!(literals, b"ABCDEFGH");
        assert_eq!(seq.len(), 1);
        assert_eq!(seq[0].literals_length, 8);
        assert_eq!(seq[0].match_length, 16);
    }
}
