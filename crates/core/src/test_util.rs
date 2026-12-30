//! Shared helpers for unit tests. Not public API; only compiled under `#[cfg(test)]`.

use crate::compress::sequences::CompressSeq;
use crate::compress::{DEFAULT_MAX_BLOCK_SIZE, FrameSettings};
use crate::decompress::fse::Cell;
use crate::dict::{DictState, EncoderDictionary};
use crate::format::checksum::{checksum, write_checksum};
use std::num::NonZeroU32;

use crate::cancel::NeverCancelled;
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::write_magic;
use std::borrow::Cow;

pub(crate) fn window_frame(window_size: u64) -> Vec<u8> {
    let header = FrameHeader {
        window_size,
        single_segment: false,
        checksum: false,
        content_size: None,
        dict_id: None,
    };
    let mut frame = Vec::new();
    write_magic(&mut frame);
    write_header(&header, &mut frame).unwrap();
    frame.extend_from_slice(&block_header(true, 0, 11));
    frame.extend_from_slice(b"hello world");
    frame
}

pub(crate) fn fuz_dict_bytes() -> Vec<u8> {
    let mut d = vec![
        0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0, 0x80, 0x10, 0xf0, 0x03, 0xf0, 0x03, 0xf0, 0x03, 4, 0,
        0, 0, 4, 0, 0, 0, 4, 0, 0, 0,
    ];
    d.extend_from_slice(&[0x41; 16]);
    d
}

pub(crate) fn frame_with_dict_id1(body: &[u8]) -> Vec<u8> {
    let mut f = vec![0x28, 0xb5, 0x2f, 0xfd, 0x03, 0x00, 1, 0, 0, 0];
    f.extend_from_slice(body);
    f
}

pub(crate) fn magicless_frame(data: &[u8]) -> Vec<u8> {
    let settings = FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: false,
        content_size: Some(data.len() as u64),
        dictionary: None,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        strategy: None,
        ..Default::default()
    };
    let frame = crate::compress::encode_frame_with_settings(
        data,
        false,
        3,
        None,
        &settings,
        NeverCancelled,
    )
    .unwrap();
    assert!(!frame.starts_with(&crate::format::magic::MAGIC));
    frame
}

pub(crate) type RowSequenceFn = for<'a> fn(
    crate::compress::strategy::row::RowSegmentInput<'a>,
    &mut Vec<u8>,
    &mut Vec<CompressSeq>,
) -> Result<(), crate::error::Error>;

pub(crate) struct RunRowSegmentInput<'a> {
    pub run_fn: RowSequenceFn,
    pub segment: (&'a [u8], usize, usize),
    pub state: (
        &'a crate::compress::params::CParams,
        &'a mut crate::common::RepStartType,
        &'a mut usize,
    ),
    pub salt: (&'a mut u64, &'a mut u32),
    pub outputs: (&'a mut Vec<u8>, &'a mut Vec<CompressSeq>),
}

impl<'a> RunRowSegmentInput<'a> {
    pub(crate) fn new(
        run_fn: RowSequenceFn,
        segment: (&'a [u8], usize, usize),
        state: (
            &'a crate::compress::params::CParams,
            &'a mut crate::common::RepStartType,
            &'a mut usize,
        ),
        salt: (&'a mut u64, &'a mut u32),
        outputs: (&'a mut Vec<u8>, &'a mut Vec<CompressSeq>),
    ) -> Self {
        Self {
            run_fn,
            segment,
            state,
            salt,
            outputs,
        }
    }
}

pub(crate) fn run_row_segment(input: RunRowSegmentInput<'_>) -> Result<(), crate::error::Error> {
    let RunRowSegmentInput {
        run_fn,
        segment,
        state,
        salt,
        outputs,
    } = input;
    let (frame, start, prefix_len) = segment;
    let (params, rep, next_to_update) = state;
    let (hash_salt, hash_salt_entropy) = salt;
    let (literals, sequences) = outputs;
    let hash_table = Box::leak(Box::new(Vec::new()));
    let tag_table = Box::leak(Box::new(Vec::new()));
    let hash_cache = Box::leak(Box::new(
        [0u32; crate::compress::strategy::row::ROW_HASH_CACHE_SIZE],
    ));
    let dict_hash_table = Box::leak(Box::new(Vec::new()));
    let dict_tag_table = Box::leak(Box::new(Vec::new()));
    run_fn(
        crate::compress::strategy::row::RowSegmentInput {
            frame,
            start,
            end: frame.len(),
            prefix_len,
            rep,
            next_to_update,
            params,
            hash_table,
            tag_table,
            hash_cache,
            hash_salt,
            hash_salt_entropy,
            dict_params: None,
            dict_hash_table,
            dict_tag_table,
        },
        literals,
        sequences,
    )
}

pub(crate) fn block_sizes(frame: &[u8]) -> Vec<u32> {
    let (_, rest) = crate::format::header::parse::parse_header(&frame[4..]).unwrap();
    let mut sizes = Vec::new();
    let mut r = rest;
    loop {
        let (block, rest2) = crate::decompress::block::parse_block_header(r, 1 << 20).unwrap();
        sizes.push(block.size);
        let consumed = match block.kind {
            crate::decompress::block::BlockKind::Raw
            | crate::decompress::block::BlockKind::Compressed => block.size as usize,
            crate::decompress::block::BlockKind::Rle => 1,
        };
        r = &rest2[consumed..];
        if block.last_block {
            break;
        }
    }
    sizes
}

pub(crate) fn assert_first_salt_pool(states: &[(u64, u32)]) {
    for (salt, entropy) in states {
        assert_eq!(*salt, crate::compress::strategy::row::FIRST_HASH_SALT);
        assert_ne!(*entropy, 0);
    }
}

pub(crate) struct InitRowSegmentFreshInput<'a> {
    pub segment: (&'a [u8], usize, usize),
    pub state: (
        &'a crate::compress::params::CParams,
        &'a mut crate::common::RepStartType,
        &'a mut usize,
    ),
    pub salt: (&'a mut u64, &'a mut u32),
}

impl<'a> InitRowSegmentFreshInput<'a> {
    pub(crate) fn new(
        segment: (&'a [u8], usize, usize),
        state: (
            &'a crate::compress::params::CParams,
            &'a mut crate::common::RepStartType,
            &'a mut usize,
        ),
        salt: (&'a mut u64, &'a mut u32),
    ) -> Self {
        Self {
            segment,
            state,
            salt,
        }
    }
}

pub(crate) fn init_row_segment_fresh(
    input: InitRowSegmentFreshInput<'_>,
) -> crate::compress::strategy::row::RowInit<'_> {
    let InitRowSegmentFreshInput {
        segment,
        state,
        salt,
    } = input;
    let (frame, start, prefix_len) = segment;
    let (params, rep, next_to_update) = state;
    let (hash_salt, hash_salt_entropy) = salt;
    let hash_table = Box::leak(Box::new(Vec::new()));
    let tag_table = Box::leak(Box::new(Vec::new()));
    let hash_cache = Box::leak(Box::new(
        [0u32; crate::compress::strategy::row::ROW_HASH_CACHE_SIZE],
    ));
    let dict_hash_table = Box::leak(Box::new(Vec::new()));
    let dict_tag_table = Box::leak(Box::new(Vec::new()));
    crate::compress::strategy::row::init_row_segment(
        crate::compress::strategy::row::RowSegmentInput {
            frame,
            start,
            end: frame.len(),
            prefix_len,
            rep,
            next_to_update,
            params,
            hash_table,
            tag_table,
            hash_cache,
            hash_salt,
            hash_salt_entropy,
            dict_params: None,
            dict_hash_table,
            dict_tag_table,
        },
    )
    .unwrap()
}

pub(crate) fn assert_salt_pool_advances(after_first: &[(u64, u32)], after_second: &[(u64, u32)]) {
    assert_eq!(after_second.len(), after_first.len());
    for ((salt, entropy), (first_salt, first_entropy)) in after_second.iter().zip(after_first) {
        assert_eq!(*first_salt, crate::compress::strategy::row::FIRST_HASH_SALT);
        assert_eq!(
            *salt,
            crate::compress::strategy::row::advance_hash_salt(
                crate::compress::strategy::row::FIRST_HASH_SALT,
                *first_entropy,
            )
        );
        assert_ne!(*entropy, *first_entropy);
    }
}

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
/// Shared max-bit computation for the C-style Huffman encoder (test helpers).
pub(crate) fn max_bits_for_codes(weights: &[u8]) -> u8 {
    let mut sum = 0u32;
    for &w in weights {
        if w > 0 {
            sum += 1u32 << (w - 1);
        }
    }
    u8::try_from(if sum.is_power_of_two() {
        sum.trailing_zeros()
    } else {
        sum.ilog2() + 1
    })
    .unwrap()
}

/// Shared code assignment: assigns `u_start`-based codes in weight order.
pub(crate) fn assign_codes(weights: &[u8], max_bits: u8) -> Vec<u32> {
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
    codes
}

pub(crate) fn encode_stream(weights: &[u8], symbols: &[u8]) -> Vec<u8> {
    let max_bits = max_bits_for_codes(weights);
    let codes = assign_codes(weights, max_bits);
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

/// Shared 4-stream layout: 3 u16 lengths (first three segments) + 4 segments.
pub(crate) fn encode_4stream(weights: &[u8], segments: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    let encoded: Vec<Vec<u8>> = segments
        .iter()
        .map(|seg| encode_stream(weights, seg))
        .collect();
    let mut lengths = [0u16; 3];
    for (i, e) in encoded.iter().enumerate().take(3) {
        lengths[i] = u16::try_from(e.len()).unwrap();
    }
    out.extend_from_slice(&lengths[0].to_le_bytes());
    out.extend_from_slice(&lengths[1].to_le_bytes());
    out.extend_from_slice(&lengths[2].to_le_bytes());
    for e in &encoded {
        out.extend_from_slice(e);
    }
    out
}

/// Shared low-bit computation for the FSE test encoder: the delta between the
/// next state and the current cell's new state.
pub(crate) fn low_bits_for(table: &[Cell], states: &[usize]) -> Vec<u32> {
    let mut low_bits = vec![0u32; states.len()];
    for i in 0..states.len().saturating_sub(1) {
        let cell = &table[states[i]];
        let diff = i32::try_from(states[i + 1]).unwrap() - i32::from(cell.new_state);
        low_bits[i] = u32::try_from(diff).unwrap();
    }
    low_bits
}

/// Frame settings with a prepared dictionary (magic bytes, content size, dict id).
pub(crate) fn prepared_dict_settings<'a>(
    dict: &'a EncoderDictionary<'a>,
    data: &[u8],
) -> FrameSettings<'a> {
    FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: true,
        content_size: Some(data.len() as u64),
        dictionary: Some(DictState::Prepared(dict)),
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        strategy: None,
        ..Default::default()
    }
}

/// Frame settings with a raw borrowed dictionary.
pub(crate) fn raw_dict_settings<'a>(dict: &'a [u8], data: &[u8]) -> FrameSettings<'a> {
    FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: true,
        content_size: Some(data.len() as u64),
        dictionary: Some(DictState::Raw(Cow::Borrowed(dict))),
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        strategy: None,
        ..Default::default()
    }
}

/// Frame settings without a dictionary (magic bytes, content size, dict id flag on).
pub(crate) fn no_dict_settings(data: &[u8]) -> FrameSettings<'static> {
    FrameSettings {
        block_size_max: DEFAULT_MAX_BLOCK_SIZE,
        magicbytes: true,
        content_size: Some(data.len() as u64),
        dictionary: None,
        include_dictid: true,
        enable_ldm: None,
        target_cblock_size: None,
        strategy: None,
        ..Default::default()
    }
}

/// Minimal magic+header+raw-block frame (no FCS/checksum, no single-segment) for
/// upper-bound tests that need no declared content size.
pub(crate) fn raw_frame_no_fcs(raw_bytes: &[u8], last: bool) -> Vec<u8> {
    let mut data = vec![0x28, 0xB5, 0x2F, 0xFD];
    data.extend_from_slice(&[0x00, 0x00]); // non-single, window 1024, FCS unknown
    let v = u32::from(last) | (u32::try_from(raw_bytes.len()).unwrap() << 3);
    data.extend_from_slice(&v.to_le_bytes()[..3]);
    data.extend_from_slice(raw_bytes);
    data
}

/// Magic, header (non-single-segment, window 1024, no FCS/checksum), one compressed
/// block (last) holding raw literals + 0 sequences + slack.
pub(crate) fn synthetic_slack_frame(slack: &[u8]) -> Vec<u8> {
    let mut body = vec![0x20]; // raw literals, 5-bit size format, size = 4
    body.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
    body.push(0x00); // no sequences
    body.extend_from_slice(slack);
    let size = u32::try_from(body.len()).unwrap();
    let v = 1u32 | (2u32 << 1) | (size << 3);
    let mut data = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
    data.extend_from_slice(&v.to_le_bytes()[..3]);
    data.extend_from_slice(&body);
    data
}

/// Single-line repeating printable text (used by bulk roundtrip tests).
pub(crate) fn repeating_text_data(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| b"the quick brown fox jumps over the lazy dog. "[i % 45])
        .collect()
}

/// Non-single-segment header fixture.
pub(crate) fn header_non_single(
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

/// Runs the frame-decompressor on a frame with no dictionary/window/magic
/// options, returning the decompressed bytes (assertions left to the caller).
pub(crate) fn decompress_golden(frame: &[u8], expected_dict_id: Option<NonZeroU32>) -> Vec<u8> {
    use crate::cancel::NeverCancelled;
    use crate::decompress::frame::{DecompressInput, decompress_frame_with_dict};
    use crate::workspace::DecompressWorkspace;
    let mut out = Vec::new();
    decompress_frame_with_dict(
        DecompressInput {
            data: frame,
            out: &mut out,
            expected_dict_id,
            dict: None,
            max_window_size: None,
            magicbytes: None,
            max_block_size: 0,
            cancel: NeverCancelled,
        },
        &mut DecompressWorkspace::new(),
    )
    .unwrap();
    out
}

/// Column-matchfinder used by greedy/lazy/lazy2/btlazy2 tests.
#[derive(Clone, Copy)]
pub(crate) enum ColumnStrategy {
    Greedy,
    Lazy,
    Lazy2,
    BtLazy2,
}

impl ColumnStrategy {
    fn message(self) -> &'static str {
        match self {
            Self::Greedy => "greedy should succeed",
            Self::Lazy => "lazy should succeed",
            Self::Lazy2 => "lazy2 should succeed",
            Self::BtLazy2 => "btlazy2 should succeed",
        }
    }

    fn strategy(self) -> crate::parameters::Strategy {
        match self {
            Self::Greedy => crate::parameters::Strategy::Greedy,
            Self::Lazy => crate::parameters::Strategy::Lazy,
            Self::Lazy2 => crate::parameters::Strategy::Lazy2,
            Self::BtLazy2 => crate::parameters::Strategy::BtLazy2,
        }
    }
}

/// Column-matchfinder invocation signature shared by greedy/lazy/lazy2/btlazy2.
pub(crate) type ColumnSequenceFn = for<'a> fn(
    crate::compress::strategy::ColumnSegmentInput<'a>,
    &mut Vec<u8>,
    &mut Vec<CompressSeq>,
) -> Result<(), crate::error::Error>;

fn match_strategy(strategy: ColumnStrategy) -> ColumnSequenceFn {
    match strategy {
        ColumnStrategy::Greedy => crate::compress::strategy::greedy::greedy_sequences,
        ColumnStrategy::Lazy => crate::compress::strategy::lazy::lazy_sequences,
        ColumnStrategy::Lazy2 => crate::compress::strategy::lazy2::lazy2_sequences,
        ColumnStrategy::BtLazy2 => crate::compress::strategy::btlazy2::btlazy2_sequences,
    }
}

/// Calls one of the column-table matchfinders over `frame[start..end]` with
/// fresh tables and the standard test params (w17/c15/h16/s2/minMatch5),
/// asserting success with the strategy's message. Returns literals,
/// sequences, and the filled tables.
pub(crate) fn run_column_segment(
    strategy: ColumnStrategy,
    frame: &[u8],
    start: usize,
    end: usize,
    prefix_len: usize,
    rep: &mut crate::common::RepStartType,
    next_to_update: &mut usize,
) -> (Vec<u8>, Vec<CompressSeq>, Vec<u32>, Vec<u32>) {
    let params = crate::compress::params::CParams::new(
        17,
        15,
        16,
        2,
        crate::compress::params::MinMatch::MinMatch5,
        0,
        strategy.strategy(),
    );
    let run_fn = match_strategy(strategy);
    let msg = strategy.message();
    let mut hash_table = Vec::new();
    let mut chain_table = Vec::new();
    let mut dict_hash_table = Vec::new();
    let mut dict_chain_table = Vec::new();
    let mut literals = Vec::new();
    let mut sequences = Vec::new();
    run_fn(
        crate::compress::strategy::ColumnSegmentInput {
            frame,
            start,
            end,
            prefix_len,
            rep,
            next_to_update,
            params: &params,
            hash_table: &mut hash_table,
            chain_table: &mut chain_table,
            dict_params: None,
            dict_hash_table: &mut dict_hash_table,
            dict_chain_table: &mut dict_chain_table,
            dict_copy: false,
        },
        &mut literals,
        &mut sequences,
    )
    .expect(msg);
    (literals, sequences, hash_table, chain_table)
}

/// Asserts the final pending literal run plus match bytes cover exactly `expected`.
pub(crate) fn assert_literal_coverage(literals: &[u8], sequences: &[CompressSeq], expected: usize) {
    let match_bytes: usize = sequences.iter().map(|s| s.match_length as usize).sum();
    assert_eq!(
        literals.len() + match_bytes,
        expected,
        "literals + matches must cover the segment"
    );
}
