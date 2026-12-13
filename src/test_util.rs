//! Shared helpers for unit tests. Not public API; only compiled under `#[cfg(test)]`.

use crate::compress::sequences::CompressSeq;
use crate::decompress::fse::Cell;
use crate::format::checksum::{checksum, write_checksum};
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::write_magic;

pub(crate) fn single_segment_header(content: &[u8], with_checksum: bool) -> Vec<u8> {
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

pub(crate) fn block_header(last: bool, kind: u8, size: u32) -> [u8; 3] {
    let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
    v.to_le_bytes()[..3].try_into().unwrap()
}

pub(crate) fn raw_frame(content: &[u8], with_checksum: bool) -> Vec<u8> {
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

pub(crate) fn rle_frame(byte: u8, count: u32) -> Vec<u8> {
    let content = vec![byte; count as usize];
    let mut out = single_segment_header(&content, false);
    out.extend_from_slice(&block_header(true, 1, count));
    out.push(byte);
    out
}

pub(crate) fn skippable_frame(content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
    out.extend_from_slice(&u32::try_from(content.len()).unwrap().to_le_bytes());
    out.extend_from_slice(content);
    out
}

pub(crate) fn compressed_frame(content: &[u8]) -> Vec<u8> {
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
    out.extend_from_slice(&block_header(
        true,
        2,
        u32::try_from(content.len() + 2).unwrap(),
    ));
    let v = u32::try_from(content.len()).unwrap() << 3;
    out.push(u8::try_from(v).unwrap());
    out.extend_from_slice(content);
    out.push(0);
    out
}

/// Decodes a hex string, ignoring whitespace (fixture-tolerant variant).
pub(crate) fn hex_decode(hex: &str) -> Vec<u8> {
    let hex = hex.split_whitespace().collect::<Vec<_>>().join("");
    let mut out = Vec::with_capacity(hex.len() / 2);
    let mut chars = hex.chars();
    while let (Some(hi), Some(lo)) = (chars.next(), chars.next()) {
        let hi = hi.to_digit(16).unwrap();
        let lo = lo.to_digit(16).unwrap();
        out.push(u8::try_from((hi << 4) | lo).unwrap());
    }
    out
}

/// Deterministic test data: repeating printable lines, truncated to `n`.
pub(crate) fn text_data(n: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut counter = 0usize;
    while buf.len() < n {
        buf.extend_from_slice(
            format!("line {counter:06}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
        );
        counter += 1;
    }
    buf.truncate(n);
    buf
}

/// Builds a direct-mode tree header for `weights` (RFC 8878 / C reference).
pub(crate) fn direct_tree(weights: &[u8]) -> Vec<u8> {
    let o_size = weights.len();
    let mut src = vec![u8::try_from(127 + o_size).unwrap()];
    for (n, &w) in weights.iter().enumerate() {
        if n % 2 == 0 {
            src.push(w << 4);
        } else {
            let last = src.len() - 1;
            src[last] |= w & 0x0F;
        }
    }
    src
}

/// Encodes `symbols` with the weights as a single (non-FSE) stream.
pub(crate) fn encode_stream(weights: &[u8], symbols: &[u8]) -> Vec<u8> {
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
    let mut bits: Vec<u8> = Vec::new();
    for &sym in symbols.iter().rev() {
        let w = weights[sym as usize];
        let nb_bits = max_bits + 1 - w;
        let code = codes[sym as usize];
        for i in 0..nb_bits {
            bits.push(u8::try_from((code >> i) & 1).unwrap());
        }
    }
    bits.push(1);
    let mut bytes = vec![0u8; bits.len().div_ceil(8)];
    for (i, &b) in bits.iter().enumerate() {
        bytes[i / 8] |= b << (i % 8);
    }
    bytes
}

/// Searches for a valid state chain producing `symbols`.
pub(crate) fn search(table: &[Cell], symbols: &[u8], states: &mut [usize], i: usize) -> bool {
    if i == symbols.len() {
        return true;
    }
    let candidates: Vec<usize> = table
        .iter()
        .enumerate()
        .filter(|(_, c)| c.symbol == symbols[i])
        .map(|(st, _)| st)
        .collect();
    for st in candidates {
        if i == 0 {
            states[i] = st;
            if search(table, symbols, states, i + 1) {
                return true;
            }
        } else {
            let cell = &table[states[i - 1]];
            let range = 1usize << cell.nb_bits;
            if st >= cell.new_state as usize && st < cell.new_state as usize + range {
                states[i] = st;
                if search(table, symbols, states, i + 1) {
                    return true;
                }
            }
        }
    }
    false
}

/// Parsed verification fixture for the C-reference matchfinder tests:
/// literal bytes, final pending run, expected sequences, and optional `nbSeq`.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct ParsedFixture {
    pub litbytes: String,
    pub lastlitbytes: String,
    pub expected_seqs: Vec<(u32, u32, u32)>,
    pub nb_seq: Option<u32>,
}

/// Parses a fixture's `litbytes=` / `lastlitbytes=` / `nbSeq=` / `seq lit=N off=N ml=M` lines.
pub(crate) fn parse_fixture(fixture: &str) -> ParsedFixture {
    let mut parsed = ParsedFixture::default();
    for line in fixture.lines() {
        let line = line.trim();
        if let Some(hex) = line.strip_prefix("litbytes=") {
            parsed.litbytes = hex.to_string();
        } else if let Some(hex) = line.strip_prefix("lastlitbytes=") {
            parsed.lastlitbytes = hex.to_string();
        } else if let Some(v) = line.strip_prefix("nbSeq=") {
            parsed.nb_seq = Some(v.parse().expect("nbSeq"));
        } else if let Some(rest) = line.strip_prefix("seq ") {
            let mut lit = 0u32;
            let mut off = 0u32;
            let mut ml = 0u32;
            for part in rest.split(' ') {
                if let Some(v) = part.strip_prefix("lit=") {
                    lit = v.parse().expect("lit");
                } else if let Some(v) = part.strip_prefix("off=") {
                    off = v.parse().expect("off");
                } else if let Some(v) = part.strip_prefix("ml=") {
                    ml = v.parse().expect("ml");
                }
            }
            parsed.expected_seqs.push((lit, off, ml));
        }
    }
    parsed
}

/// Asserts the sequences' count and per-sequence (litLength / offBase / matchLength).
pub(crate) fn assert_seqs_match(sequences: &[CompressSeq], expected: &[(u32, u32, u32)]) {
    assert_eq!(
        sequences.len(),
        expected.len(),
        "sequence count must match the C reference"
    );
    for (seq, &(lit, off, ml)) in sequences.iter().zip(expected.iter()) {
        assert_eq!(seq.literals_length, lit, "literals length");
        assert_eq!(seq.off_base, off, "offBase");
        assert_eq!(seq.match_length, ml, "match length");
    }
}

/// Asserts the stored literal bytes (concat of stored literals + final run).
pub(crate) fn assert_expected_literals(literals: &[u8], litbytes: &str, lastlitbytes: &str) {
    let mut expected_bytes = hex_decode(litbytes);
    expected_bytes.extend_from_slice(&hex_decode(lastlitbytes));
    assert_eq!(
        literals, expected_bytes,
        "literal bytes (stored + final run)"
    );
}

/// Asserts the stored literal bytes' total length equals the sum of the sequences' litLengths.
pub(crate) fn assert_stored_literals(sequences: &[CompressSeq], litbytes: &str) {
    let stored: usize = sequences.iter().map(|s| s.literals_length as usize).sum();
    assert_eq!(
        stored,
        hex_decode(litbytes).len(),
        "stored literals byte count"
    );
}
