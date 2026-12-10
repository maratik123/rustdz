//! Sequences section encoding (Phase 3, subtask 3.1.3b).
//!
//! Mirrors the C reference `ZSTD_encodeSequences_body` / `ZSTD_buildCTable`
//! (`MEM_64bits`, no long-offset splits, no repeat mode — see docs/3.1.3b-fse-tans.md).

use crate::compress::fse::{
    BitCStream, CState, CTable, build_c_table, encode_symbol, flush_c_state, highbit32,
    init_c_state2, normalize_count, optimal_table_log, rle_c_table, write_ncount_body,
};
use crate::decompress::sequences::{
    LL_BITS, LL_DEFAULT_NORM, ML_BITS, ML_DEFAULT_NORM, OF_DEFAULT_NORM,
};
use crate::error::Error;

const ZSTD_REP_NUM: u32 = 3;
const MINMATCH: u32 = 3;
const LL_FSE_LOG: u32 = 9;
const ML_FSE_LOG: u32 = 9;
const OF_FSE_LOG: u32 = 8;
const LL_DEFAULT_LOG: u8 = 6;
const OF_DEFAULT_LOG: u8 = 5;
const ML_DEFAULT_LOG: u8 = 6;
const DEFAULTMAXOF: u32 = 28;
/// A sequence ready for encoding: the C-encoded `offBase` value (1..3 for
/// repcodes, >= 4 for plain offsets) plus the raw match length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CompressSeq {
    pub literals_length: u32,
    pub off_base: u32,
    pub match_length: u32,
}

impl CompressSeq {
    /// A plain-offset sequence (offBase = offset + 3), mirroring C
    /// `OFFSET_TO_OFFBASE`.
    pub(crate) fn plain(literals: u32, offset: u32, match_len: u32) -> Result<Self, Error> {
        if offset == 0 {
            return Err(Error::InvalidBlock);
        }
        let off_base = offset
            .checked_add(ZSTD_REP_NUM)
            .ok_or(Error::InvalidBlock)?;
        Ok(Self {
            literals_length: literals,
            off_base,
            match_length: match_len,
        })
    }
}

const ZSTD_USE_LOW_PROB_COUNT: usize = 2048;
const STREAM_ACCUMULATOR_MIN: u32 = 57;

/// LL (literals length) codes, mirroring C `LL_Code`.
const LL_CODE: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 16, 17, 17, 18, 18, 19, 19, 20, 20,
    20, 20, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 22, 23, 23, 23, 23, 23, 23, 23, 23, 24, 24,
    24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24,
];

/// ML (match length) codes, mirroring C `ML_Code`.
const ML_CODE: [u8; 128] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 32, 33, 33, 34, 34, 35, 35, 36, 36, 36, 36, 37, 37, 37, 37, 38, 38,
    38, 38, 38, 38, 38, 38, 39, 39, 39, 39, 39, 39, 39, 39, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40,
    40, 40, 40, 40, 40, 40, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 42, 42,
    42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42,
    42, 42, 42, 42, 42, 42,
];

/// Mirrors C `ZSTD_LLcode` (litLength > 63 → highbit32 + 19).
#[expect(
    clippy::cast_possible_truncation,
    reason = "code is at most 60 by construction"
)]
pub(crate) const fn llcode(lit_length: u32) -> u8 {
    if lit_length > 63 {
        (highbit32(lit_length) + 19) as u8
    } else {
        LL_CODE[lit_length as usize]
    }
}

/// Mirrors C `ZSTD_MLcode` (mlBase > 127 → highbit32 + 36).
#[expect(
    clippy::cast_possible_truncation,
    reason = "code is at most 61 by construction"
)]
pub(crate) const fn mlcode(ml_base: u32) -> u8 {
    if ml_base > 127 {
        (highbit32(ml_base) + 36) as u8
    } else {
        ML_CODE[ml_base as usize]
    }
}

/// Compressed offset code (`MEM_64bits`, no longOffsets): the FSE code IS the
/// bit count. Mirrors C `ZSTD_highbit32(offBase)`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "highbit32 output is at most 31"
)]
const fn ofcode(off_base: u32) -> u8 {
    highbit32(off_base) as u8
}

/// Symbol encoding types (mirror C `SymbolEncodingType_e`; repeat mode omitted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymbolEncodingType {
    Basic = 0,
    Rle = 1,
    Compressed = 2,
}

/// Per-symbol-type codes plus observed counts.
struct Counts {
    count: Vec<u32>,
    /// Highest observed code (mirrors `max` in `HIST_countFast_wksp`).
    max: usize,
    /// Count of the most frequent code (returns max count).
    most_frequent: u32,
}

fn count_codes(codes: &[u8], max_symbol_value: usize) -> Counts {
    let mut count = vec![0u32; max_symbol_value + 1];
    let mut max = 0usize;
    for &c in codes {
        let c = c as usize;
        if c <= max_symbol_value {
            count[c] += 1;
            if c > max {
                max = c;
            }
        }
    }
    let most_frequent = count.iter().copied().max().unwrap_or(0);
    Counts {
        count,
        max,
        most_frequent,
    }
}

/// Builds the `CTable` for one symbol type and its header bytes.
///
/// Returns (mode field, header bytes, `CTable`).
fn build_table_for(
    codes: &[u8],
    max_symbol_value: usize,
    default_norm: &[i16],
    default_log: u8,
    fse_log: u32,
    nb_seq: usize,
    default_allowed: bool,
) -> Result<(u8, Vec<u8>, CTable), Error> {
    let counts = count_codes(codes, max_symbol_value);
    let max = counts.max;
    let most_frequent = counts.most_frequent;

    // Encoding-type selection (no repeat mode, no lazy-cost comparison):
    // single-symbol distribution → basic (if default allowed and ≤ 2 symbols)
    // or RLE; otherwise compressed.
    let type_ = if most_frequent == u32::try_from(nb_seq).map_err(|_| Error::InvalidBlock)? {
        if default_allowed && nb_seq <= 2 {
            SymbolEncodingType::Basic
        } else {
            SymbolEncodingType::Rle
        }
    } else {
        SymbolEncodingType::Compressed
    };

    match type_ {
        SymbolEncodingType::Rle => {
            let table = rle_c_table(u8::try_from(max).map_err(|_| Error::InvalidHuffmanTable)?);
            Ok((1, vec![codes[0]], table))
        }
        SymbolEncodingType::Basic => {
            let table = build_c_table(default_norm, default_norm.len() - 1, default_log)?;
            Ok((0, Vec::new(), table))
        }
        SymbolEncodingType::Compressed => {
            let mut count = counts.count;
            let mut nb_seq_1 = nb_seq;
            let code_last = codes[nb_seq - 1] as usize;
            if count[code_last] > 1 {
                count[code_last] -= 1;
                nb_seq_1 -= 1;
            }
            if nb_seq_1 < 2 {
                return Err(Error::InvalidHuffmanTable);
            }
            let table_log = optimal_table_log(fse_log, nb_seq, max);
            let use_low_prob = nb_seq_1 >= ZSTD_USE_LOW_PROB_COUNT;
            let normalized = normalize_count(
                &count,
                max,
                u32::try_from(nb_seq_1).map_err(|_| Error::InvalidHuffmanTable)?,
                table_log,
                use_low_prob,
            )?;
            let ncount = write_ncount_body(&normalized, max, table_log)?;
            let table = build_c_table(&normalized, max, table_log)?;
            Ok((2, ncount, table))
        }
    }
}

/// An encoded sequences section (mode byte + per-type table headers + bitstream).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EncodedSequences {
    /// Number of sequences encoded.
    pub(crate) nb_seq: u32,
    /// The sequences-section mode byte (bits 6–7 literals, 4–5 offsets, 2–3 match).
    pub(crate) modes: u8,
    /// Header bytes followed by the encoded bitstream (passed to `decode_sequences`).
    pub(crate) src: Vec<u8>,
}

/// Encodes a list of sequences (a single block, no repeats, `MEM_64bits`).
#[expect(
    clippy::too_many_lines,
    reason = "faithful port of C ZSTD_encodeSequences_body; keeping the port linear instead of splitting semantics"
)]
///
/// Sequences are encoded with the raw C `offBase` values from the caller
/// (plain offsets as `offset + 3`, repcodes as 1..3). Table selection is the
/// "simple heuristics" rule: single-symbol distribution → RLE (or basic when
/// default tables are allowed and `nb_seq` <= 2); otherwise compressed.
pub(crate) fn encode_sequences(seq: &[CompressSeq]) -> Result<EncodedSequences, Error> {
    let nb_seq = seq.len();
    if nb_seq == 0 {
        return Ok(EncodedSequences {
            nb_seq: 0,
            modes: 0,
            src: Vec::new(),
        });
    }

    for s in seq {
        if s.match_length < MINMATCH {
            return Err(Error::InvalidBlock);
        }
        if s.off_base == 0 {
            return Err(Error::InvalidBlock);
        }
        if highbit32(s.off_base) >= STREAM_ACCUMULATOR_MIN {
            return Err(Error::InvalidBlock);
        }
        let ml_v = s.match_length - MINMATCH;
        if ml_v > 0xFFFF {
            return Err(Error::InvalidBlock);
        }
        let ll_v = s.literals_length;
        if ll_v > 0xFFFF {
            return Err(Error::InvalidBlock);
        }
    }

    // Symbol codes.
    let mut ll_code = vec![0u8; nb_seq];
    let mut ml_code = vec![0u8; nb_seq];
    let mut of_code = vec![0u8; nb_seq];
    let mut ll_base = vec![0u32; nb_seq];
    let mut ml_base = vec![0u32; nb_seq];
    let mut off_base = vec![0u32; nb_seq];

    for (i, s) in seq.iter().enumerate() {
        ll_code[i] = llcode(s.literals_length);
        let ml_v = s.match_length - MINMATCH;
        ml_code[i] = mlcode(ml_v);
        of_code[i] = ofcode(s.off_base);
        ll_base[i] = s.literals_length;
        ml_base[i] = ml_v;
        off_base[i] = s.off_base;
    }

    let (ll_type, ll_header, ll_table) = build_table_for(
        &ll_code,
        35,
        LL_DEFAULT_NORM,
        LL_DEFAULT_LOG,
        LL_FSE_LOG,
        nb_seq,
        true,
    )?;
    // Offsets default tables are only allowed when the max code is within DefaultMaxOff.
    let mut off_max = 0u32;
    for &c in &of_code {
        let c = u32::from(c);
        if c > off_max {
            off_max = c;
        }
    }
    let (of_type, of_header, of_table) = build_table_for(
        &of_code,
        31,
        OF_DEFAULT_NORM,
        OF_DEFAULT_LOG,
        OF_FSE_LOG,
        nb_seq,
        off_max <= DEFAULTMAXOF,
    )?;
    let (ml_type, ml_header, ml_table) = build_table_for(
        &ml_code,
        52,
        ML_DEFAULT_NORM,
        ML_DEFAULT_LOG,
        ML_FSE_LOG,
        nb_seq,
        true,
    )?;

    let modes = (ll_type << 6) | (of_type << 4) | (ml_type << 2);

    let mut src = Vec::new();
    src.extend_from_slice(&ll_header);
    src.extend_from_slice(&of_header);
    src.extend_from_slice(&ml_header);

    let mut stream = BitCStream::new(4096)?;

    let mut ll_state = CState::default();
    let mut of_state = CState::default();
    let mut ml_state = CState::default();

    init_c_state2(&mut ml_state, &ml_table, u32::from(ml_code[nb_seq - 1]))?;
    init_c_state2(&mut of_state, &of_table, u32::from(of_code[nb_seq - 1]))?;
    init_c_state2(&mut ll_state, &ll_table, u32::from(ll_code[nb_seq - 1]))?;

    // Preamble: encode the last sequence's literal/match/offset bits.
    stream.add_bits(
        ll_base[nb_seq - 1],
        u32::from(LL_BITS[ll_code[nb_seq - 1] as usize]),
    );
    stream.add_bits(
        ml_base[nb_seq - 1],
        u32::from(ML_BITS[ml_code[nb_seq - 1] as usize]),
    );
    stream.add_bits(off_base[nb_seq - 1], u32::from(of_code[nb_seq - 1]));
    stream.flush_bits();

    // Loop: encode the remaining sequences in reverse order (n = nb_seq-2 .. 0).
    for n in (0..nb_seq.saturating_sub(1)).rev() {
        let ll_c = ll_code[n];
        let of_c = of_code[n];
        let ml_c = ml_code[n];
        let ll_bits = u32::from(LL_BITS[ll_c as usize]);
        let of_bits = u32::from(of_c);
        let ml_bits = u32::from(ML_BITS[ml_c as usize]);

        encode_symbol(&mut stream, &mut of_state, u32::from(of_c))?;
        encode_symbol(&mut stream, &mut ml_state, u32::from(ml_c))?;
        encode_symbol(&mut stream, &mut ll_state, u32::from(ll_c))?;
        if of_bits + ml_bits + ll_bits >= 64 - 7 - (LL_FSE_LOG + ML_FSE_LOG + OF_FSE_LOG) {
            stream.flush_bits();
        }
        stream.add_bits(ll_base[n], ll_bits);
        stream.add_bits(ml_base[n], ml_bits);
        if of_bits + ml_bits + ll_bits > 56 {
            stream.flush_bits();
        }
        stream.add_bits(off_base[n], of_bits);
        stream.flush_bits();
    }

    flush_c_state(&mut stream, &ml_state);
    flush_c_state(&mut stream, &of_state);
    flush_c_state(&mut stream, &ll_state);

    let stream_size = stream.close_stream()?;
    if stream_size == 0 {
        return Err(Error::Unsupported);
    }
    let _ = stream_size;

    src.extend_from_slice(stream.bytes());

    Ok(EncodedSequences {
        nb_seq: u32::try_from(nb_seq).map_err(|_| Error::InvalidBlock)?,
        modes,
        src,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decompress::literals::Sequence;
    use crate::decompress::sequences::decode_sequences;

    fn round_trip(seq: &[CompressSeq]) {
        let encoded = encode_sequences(seq).expect("encode should succeed");
        let (decoded, _, _) = decode_sequences(&encoded.src, encoded.nb_seq, encoded.modes, None)
            .expect("decode should succeed");
        let expected: Vec<Sequence> = seq
            .iter()
            .map(|s| Sequence {
                literals_length: s.literals_length,
                offset_value: s.off_base.saturating_sub(3),
                match_length: s.match_length,
            })
            .collect();
        assert_eq!(
            decoded, expected,
            "decode should reproduce the original sequences"
        );
    }

    fn make_seq(lit: u32, off: u32, ml: u32) -> CompressSeq {
        CompressSeq::plain(lit, off, ml).expect("plain seq")
    }

    #[test]
    fn empty_sequence_input() {
        let encoded = encode_sequences(&[]).expect("empty encode");
        assert_eq!(encoded.nb_seq, 0);
        assert_eq!(encoded.modes, 0);
        assert_eq!(encoded.src.len(), 0);
    }

    #[test]
    fn single_sequence_rle() {
        round_trip(&[make_seq(5, 2, 3)]);
    }

    #[test]
    fn single_sequence_basic_default() {
        round_trip(&[make_seq(5, 10, 100)]);
    }

    #[test]
    fn single_sequence_compressed() {
        round_trip(&[make_seq(5, 40, 1000)]);
    }

    #[test]
    fn two_sequences_basic_default() {
        // Two identical small sequences, defaults for all three types.
        round_trip(&[make_seq(3, 5, 10), make_seq(3, 5, 10)]);
    }

    #[test]
    fn mixed_sequences_round_trip() {
        // Distinct codes in each type: literals varied, offsets varied, match varied.
        let seq = vec![
            make_seq(2, 3, 3),
            make_seq(5, 7, 10),
            make_seq(10, 15, 40),
            make_seq(20, 30, 100),
            make_seq(1, 2, 4),
        ];
        round_trip(&seq);
    }

    #[test]
    fn offset_modes_are_basic_when_max_code_small() {
        // Offsets with code <= DefaultMaxOff and equal single code: basic.
        let seq = vec![make_seq(5, 5, 10), make_seq(10, 5, 20)];
        let encoded = encode_sequences(&seq).expect("encode");
        let of_mode = (encoded.modes >> 4) & 0x3;
        assert_eq!(
            of_mode, 0,
            "offsets with max code <= 28 and default allowed → basic"
        );
        round_trip(&seq);
    }

    #[test]
    fn offset_mode_is_compressed_when_max_code_large() {
        let seq = vec![make_seq(5, 1000, 10), make_seq(10, 2000, 20)];
        let encoded = encode_sequences(&seq).expect("encode");
        let of_mode = (encoded.modes >> 4) & 0x3;
        assert_ne!(of_mode, 0, "large offsets must not use basic mode");
        round_trip(&seq);
    }

    #[test]
    fn modes_byte_layout() {
        let seq = vec![make_seq(2, 5, 10), make_seq(20, 5, 100), make_seq(3, 5, 7)];
        let encoded = encode_sequences(&seq).expect("encode");
        let ll_mode = (encoded.modes >> 6) & 0x3;
        let of_mode = (encoded.modes >> 4) & 0x3;
        let ml_mode = (encoded.modes >> 2) & 0x3;
        assert_eq!(of_mode, 1, "single offset code → RLE");
        assert_ne!(ll_mode, 1, "two distinct literal codes → not RLE");
        assert_ne!(ml_mode, 1, "two distinct match codes → not RLE");
    }

    #[test]
    fn rle_mode_with_single_symbol_and_large_offset() {
        // Single offset code with default disallowed (code > DefaultMaxOff).
        let seq = vec![make_seq(7, 600_000_000, 15), make_seq(7, 600_000_000, 15)];
        let encoded = encode_sequences(&seq).expect("encode");
        let of_mode = (encoded.modes >> 4) & 0x3;
        assert_eq!(
            of_mode, 1,
            "single offset code with default disallowed → RLE"
        );
        round_trip(&seq);
    }

    #[test]
    fn invalid_sequence_rejected() {
        // match_length below minimum is rejected.
        let seq = vec![make_seq(5, 2, 2)];
        assert!(encode_sequences(&seq).is_err());
        // Zero offset is rejected.
        let seq = vec![CompressSeq {
            literals_length: 5,
            off_base: 0,
            match_length: 3,
        }];
        assert!(encode_sequences(&seq).is_err());
    }
}
