//! Sequences section decoding.

use crate::common::{REP_START, RepStartType, repcode_value};
use crate::decompress::fse::{FseDecoder, parse_ncount_body};
use crate::decompress::huffman::{BitReader, StreamBitReader};
use crate::decompress::literals::Sequence;
use crate::error::Error;

/// LL (literals length) base values / additional-bit counts (RFC 8878 §3.1.1.3.2.1.1).
pub(crate) const LL_BASE: &[u32] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];
pub(crate) const LL_BITS: &[u8] = &[
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];
pub(crate) const LL_DEFAULT_NORM: &[i16] = &[
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];

/// OF (offset) base values (RFC 8878 §3.1.1.3.2.1.1).
pub(crate) const OF_BASE: &[u32] = &[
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
pub(crate) const OF_BITS: &[u8] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31,
];
pub(crate) const OF_DEFAULT_NORM: &[i16] = &[
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

/// ML (match length) base values (RFC 8878 §3.1.1.3.2.1.1).
pub(crate) const ML_BASE: &[u32] = &[
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027,
    2051, 4099, 8195, 16387, 32771, 65539,
];
pub(crate) const ML_BITS: &[u8] = &[
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];
pub(crate) const ML_DEFAULT_NORM: &[i16] = &[
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];

pub(crate) struct DecoderConfig {
    pub(crate) default_norm: &'static [i16],
    pub(crate) default_log: u8,
    pub(crate) max_symbol_value: u8,
    pub(crate) base: &'static [u32],
    pub(crate) bits: &'static [u8],
}

pub(crate) const LITERALS_CONFIG: DecoderConfig = DecoderConfig {
    default_norm: LL_DEFAULT_NORM,
    default_log: 6,
    max_symbol_value: 35,
    base: LL_BASE,
    bits: LL_BITS,
};
pub(crate) const OFFSETS_CONFIG: DecoderConfig = DecoderConfig {
    default_norm: OF_DEFAULT_NORM,
    default_log: 5,
    max_symbol_value: 31,
    base: OF_BASE,
    bits: OF_BITS,
};
pub(crate) const MATCH_CONFIG: DecoderConfig = DecoderConfig {
    default_norm: ML_DEFAULT_NORM,
    default_log: 6,
    max_symbol_value: 52,
    base: ML_BASE,
    bits: ML_BITS,
};

fn build_decoder(mode: u8, rest: &mut &[u8], config: &DecoderConfig) -> Result<FseDecoder, Error> {
    match mode {
        0 => {
            let max_symbol_value = u8::try_from(config.default_norm.len() - 1)
                .map_err(|_| Error::InvalidHuffmanTable)?;
            let n = config.default_norm.len();
            FseDecoder::new_with_base(
                config.default_log,
                max_symbol_value,
                config.default_norm,
                &config.base[..n],
                &config.bits[..n],
            )
        }
        1 => {
            if rest.is_empty() {
                return Err(Error::UnexpectedEof);
            }
            let symbol = rest[0];
            *rest = &rest[1..];
            let base_value = config
                .base
                .get(usize::from(symbol))
                .copied()
                .ok_or(Error::InvalidHuffmanTable)?;
            let nb_additional_bits = config
                .bits
                .get(usize::from(symbol))
                .copied()
                .ok_or(Error::InvalidHuffmanTable)?;
            Ok(FseDecoder::rle(symbol, base_value, nb_additional_bits))
        }
        2 => {
            let mut normalized_counter = Vec::new();
            let (table_log, max_symbol_value, consumed) =
                parse_ncount_body(rest, config.max_symbol_value, &mut normalized_counter)?;
            *rest = &rest[consumed..];
            let n = usize::from(max_symbol_value) + 1;
            if config.base.len() < n || config.bits.len() < n {
                return Err(Error::InvalidHuffmanTable);
            }
            FseDecoder::new_with_base(
                table_log,
                max_symbol_value,
                &normalized_counter[..n],
                &config.base[..n],
                &config.bits[..n],
            )
        }
        _ => Err(Error::InvalidHuffmanTable),
    }
}

/// Resolved FSE decoders for a sequences section, used for mode 3 (Repeat) table reuse.
///
/// Also carries the repeat-offset history (`prevOffset[0..2]`) for this block,
/// mirroring the C reference's `dctx->entropy.rep`.
#[derive(Debug, Clone)]
pub struct RepeatTables {
    pub(crate) literals: FseDecoder,
    pub(crate) offsets: FseDecoder,
    pub(crate) match_: FseDecoder,
    pub(crate) rep: RepStartType,
}

/// Builds the decoder for one symbol type: mode 3 (Repeat) reuses the previous
/// block's table (missing `prev` is a corrupt block); other modes parse the
/// table from `rest` via `build_decoder`.
fn build_decoder_with_repeat(
    mode: u8,
    rest: &mut &[u8],
    config: &DecoderConfig,
    prev: Option<&RepeatTables>,
    repeat: impl Fn(&RepeatTables) -> &FseDecoder,
) -> Result<FseDecoder, Error> {
    if mode == 3 {
        match prev {
            Some(p) => Ok(repeat(p).clone()),
            None => Err(Error::InvalidBlock),
        }
    } else {
        build_decoder(mode, rest, config)
    }
}

/// Builds the three FSE decoders (literals, offsets, match), consuming their
/// table descriptions from `rest`. Mode 3 (Repeat) reuses the previous block's
/// tables; missing `prev` is a corrupt block.
fn build_decoders(
    modes: u8,
    rest: &mut &[u8],
    prev: Option<&RepeatTables>,
) -> Result<(FseDecoder, FseDecoder, FseDecoder), Error> {
    let literals_decoder =
        build_decoder_with_repeat((modes >> 6) & 0x3, rest, &LITERALS_CONFIG, prev, |p| {
            &p.literals
        })?;
    let offsets_decoder =
        build_decoder_with_repeat((modes >> 4) & 0x3, rest, &OFFSETS_CONFIG, prev, |p| {
            &p.offsets
        })?;
    let match_decoder =
        build_decoder_with_repeat((modes >> 2) & 0x3, rest, &MATCH_CONFIG, prev, |p| &p.match_)?;
    Ok((literals_decoder, offsets_decoder, match_decoder))
}

/// Initial states: literals, offset, match (RFC 8878 §3.1.1.3.2.1.2).
fn initial_states(
    reader: &mut StreamBitReader<'_>,
    literals_decoder: &FseDecoder,
    offsets_decoder: &FseDecoder,
    match_decoder: &FseDecoder,
) -> Result<(u16, u16, u16), Error> {
    let mut read = |decoder: &FseDecoder| -> Result<u16, Error> {
        let value = reader
            .read_bits(decoder.table_log)
            .ok_or(Error::UnexpectedEof)?;
        let _ = reader.is_unfinished();
        u16::try_from(value).map_err(|_| Error::InvalidHuffmanCode)
    };
    Ok((
        read(literals_decoder)?,
        read(offsets_decoder)?,
        read(match_decoder)?,
    ))
}

/// One decoded sequence: resolves offset/lengths, advances states (unless last).
fn step(
    reader: &mut StreamBitReader<'_>,
    literals_decoder: &FseDecoder,
    offsets_decoder: &FseDecoder,
    match_decoder: &FseDecoder,
    states: (u16, u16, u16),
    prev_offset: &mut RepStartType,
    is_last_seq: bool,
) -> Result<(Sequence, (u16, u16, u16)), Error> {
    let (literals_state, offset_state, match_state) = states;
    let off_cell = offsets_decoder
        .table
        .get(offset_state as usize)
        .ok_or(Error::InvalidHuffmanCode)?;
    let ml_cell = match_decoder
        .table
        .get(match_state as usize)
        .ok_or(Error::InvalidHuffmanCode)?;
    let ll_cell = literals_decoder
        .table
        .get(literals_state as usize)
        .ok_or(Error::InvalidHuffmanCode)?;

    let ll_base = ll_cell.base_value;
    let ll_bits = ll_cell.nb_additional_bits;
    let ml_base = ml_cell.base_value;
    let ml_bits = ml_cell.nb_additional_bits;
    let of_base = off_cell.base_value;
    let of_bits = off_cell.nb_additional_bits;
    let total_bits = ll_bits + ml_bits + of_bits;

    let mut match_length = ml_base;
    let mut literals_length = ll_base;

    // Offset resolution (RFC 8878 §3.1.1.3.2.1.2, C ZSTD_decodeSequence).
    let offset_resolved = resolve_offset(of_bits, of_base, ll_base, reader, prev_offset)?;

    if ml_bits > 0 {
        match_length += reader.read_bits(ml_bits).ok_or(Error::UnexpectedEof)?;
    }

    // Reload before reading the literals-length bits when the bit budget is tight.
    if total_bits >= 31 {
        let _ = reader.is_unfinished();
    }

    if ll_bits > 0 {
        literals_length += reader.read_bits(ll_bits).ok_or(Error::UnexpectedEof)?;
    }

    let mut new_literals_state = literals_state;
    let mut new_offset_state = offset_state;
    let mut new_match_state = match_state;
    if !is_last_seq {
        new_literals_state = FseDecoder::update_state_from_cell(ll_cell, reader)?;
        new_match_state = FseDecoder::update_state_from_cell(ml_cell, reader)?;
        new_offset_state = FseDecoder::update_state_from_cell(off_cell, reader)?;
        let _ = reader.is_unfinished();
    }

    Ok((
        Sequence {
            literals_length,
            offset_value: offset_resolved,
            match_length,
        },
        (new_literals_state, new_offset_state, new_match_state),
    ))
}

// Offset resolution (RFC 8878 §3.1.1.3.2.1.2).
fn resolve_offset(
    of_bits: u8,
    of_base: u32,
    ll_base: u32,
    reader: &mut StreamBitReader<'_>,
    prev_offset: &mut RepStartType,
) -> Result<u32, Error> {
    if of_bits > 1 {
        let value = of_base + reader.read_bits(of_bits).ok_or(Error::UnexpectedEof)?;
        prev_offset[2] = prev_offset[1];
        prev_offset[1] = prev_offset[0];
        prev_offset[0] = value;
        return Ok(value);
    }
    let ll0 = u32::from(ll_base == 0);
    if of_bits == 0 {
        // `offset = prevOffset[ll0]; prevOffset[1] = prevOffset[!ll0]; prevOffset[0] = offset;`
        let value = prev_offset[usize::from(ll0 != 0)];
        prev_offset[1] = prev_offset[usize::from(ll0 == 0)];
        prev_offset[0] = value;
        return Ok(value);
    }
    // of_bits == 1
    let internal = of_base + ll0 + reader.read_bits(1).ok_or(Error::UnexpectedEof)?;
    let temp = repcode_value(prev_offset, internal);
    // `temp -= !temp`: an invalid offset signals corruption.
    let temp = temp.wrapping_sub(u32::from(temp == 0));
    if internal != 1 {
        prev_offset[2] = prev_offset[1];
    }
    prev_offset[1] = prev_offset[0];
    prev_offset[0] = temp;
    Ok(temp)
}

/// Decodes a sequences section, returning the decoded sequences, the rest of the
/// section, and the resolved decoders for the NEXT block (for mode-3 reuse).
///
/// `prev` supplies the resolved tables of the previous block when any of the
/// three symbol types use mode 3 (Repeat). If mode 3 is used but `prev` is
/// missing, returns `InvalidBlock`.
///
/// # Errors
/// Returns `InvalidBlock` for mode 3 without previous tables,
/// `InvalidHuffmanTable` for a corrupt table description, or
/// `UnexpectedEof`/`InvalidHuffmanCode` from the FSE decoder.
pub fn decode_sequences<'a>(
    src: &'a [u8],
    number: u32,
    modes: u8,
    prev: Option<&RepeatTables>,
    sequences_out: &mut Vec<Sequence>,
) -> Result<(RepeatTables, &'a [u8]), Error> {
    let mut rest = src;
    let rep: RepStartType = prev.map_or(REP_START, |p| p.rep);
    let (literals_decoder, offsets_decoder, match_decoder) =
        build_decoders(modes, &mut rest, prev)?;

    let mut reader = StreamBitReader::new(rest)?;

    let (mut literals_state, mut offset_state, mut match_state) = initial_states(
        &mut reader,
        &literals_decoder,
        &offsets_decoder,
        &match_decoder,
    )?;

    sequences_out.clear();
    sequences_out.reserve(number as usize);
    let mut prev_offset = rep;

    for i in 0..number {
        let is_last_seq = i + 1 == number;
        let (seq, new_states) = step(
            &mut reader,
            &literals_decoder,
            &offsets_decoder,
            &match_decoder,
            (literals_state, offset_state, match_state),
            &mut prev_offset,
            is_last_seq,
        )?;
        literals_state = new_states.0;
        offset_state = new_states.1;
        match_state = new_states.2;
        sequences_out.push(seq);
    }

    Ok((
        RepeatTables {
            literals: literals_decoder,
            offsets: offsets_decoder,
            match_: match_decoder,
            rep: prev_offset,
        },
        reader.remaining(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    /// Encodes an FSE table description (RFC 8878 §4.1.1) for tests.
    fn encode_table_description(table_log: u8, counters: &[i16]) -> Vec<u8> {
        let table_size = 1i64 << table_log;
        let mut bits: Vec<u32> = Vec::new();
        let mut push = |v: u32, n: u32| {
            for i in 0..n {
                bits.push((v >> i) & 1);
            }
        };
        push(u32::from(table_log - 5), 4);
        let mut remaining = table_size + 1;
        let mut threshold = table_size;
        let mut nb_bits = i64::from(table_log) + 1;
        let mut symbol = 0usize;
        let mut previous_is_0 = false;
        while symbol < counters.len() && remaining > 1 {
            if previous_is_0 {
                let start = symbol;
                while symbol < counters.len() && counters[symbol] == 0 {
                    symbol += 1;
                }
                if symbol == counters.len() {
                    break;
                }
                let mut zeros = symbol - start;
                while zeros >= 3 {
                    push(3, 2);
                    zeros -= 3;
                }
                push(u32::try_from(zeros).unwrap(), 2);
            }
            let count = i64::from(counters[symbol]);
            symbol += 1;
            let max = (2 * threshold - 1) - remaining;
            remaining -= count.abs();
            let mut c = count + 1;
            if c >= threshold {
                c += max;
            }
            let bits_used = nb_bits - i64::from(c < max);
            push(u32::try_from(c).unwrap(), u32::try_from(bits_used).unwrap());
            previous_is_0 = c == 1;
            while remaining < threshold {
                nb_bits -= 1;
                threshold >>= 1;
            }
        }
        let mut out = vec![0u8; bits.len().div_ceil(8)];
        for (i, &b) in bits.iter().enumerate() {
            if b == 1 {
                out[i / 8] |= 1 << (i % 8);
            }
        }
        out
    }

    #[test]
    fn parses_simple_table_description() {
        let src = encode_table_description(5, &[1, 1, 30]);
        let mut counters = Vec::new();
        let (table_log, max_symbol_value, _) = parse_ncount_body(&src, 52, &mut counters).unwrap();
        assert_eq!(table_log, 5);
        assert_eq!(max_symbol_value, 2);
        assert_eq!(
            counters.iter().take(3).copied().collect::<Vec<_>>(),
            vec![1, 1, 30]
        );
    }

    #[test]
    fn parses_table_with_zero_repeats() {
        let src = encode_table_description(5, &[1, 0, 0, 31]);
        let mut counters = Vec::new();
        let (table_log, max_symbol_value, _) = parse_ncount_body(&src, 52, &mut counters).unwrap();
        assert_eq!(table_log, 5);
        assert_eq!(max_symbol_value, 3);
        assert_eq!(
            counters.iter().take(4).copied().collect::<Vec<_>>(),
            vec![1, 0, 0, 31]
        );
    }

    #[test]
    fn rejects_truncated_description() {
        let src = encode_table_description(5, &[1, 1, 30]);
        assert_matches!(
            parse_ncount_body(&src[..2], 52, &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn rejects_table_log_too_large() {
        let src = vec![8];
        assert_matches!(
            parse_ncount_body(&src, 52, &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn rejects_sum_mismatch() {
        let src = encode_table_description(5, &[1, 1, 31]);
        assert_matches!(
            parse_ncount_body(&src, 52, &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn decode_sequences_rejects_unsupported_modes() {
        let src = encode_table_description(5, &[1, 1, 30]);
        // literals=3 (Repeat) without previous tables -> InvalidBlock
        assert_matches!(
            decode_sequences(&src, 3, 0xC0, None, &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
        // offsets=3 (Repeat) without previous tables -> InvalidBlock
        assert_matches!(
            decode_sequences(
                &src,
                3,
                (2u8 << 6) | (3u8 << 4) | (2u8 << 2),
                None,
                &mut Vec::new()
            ),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn decode_sequences_truncated_section_errors() {
        let src = encode_table_description(5, &[1, 1, 30]);
        // only 1 byte of table description -> truncated
        assert_matches!(
            decode_sequences(&src[..1], 3, 0xA8, None, &mut Vec::new()),
            Err(_)
        );
    }

    #[test]
    fn decode_sequences_rle_mode() {
        // literals=RLE (1), offsets=RLE (1), match=RLE (1)
        // symbols: literals=0 (0 bytes), offset=0 (repeat code 1), match=0 (3 bytes)
        // Bitstream: no initial states (RLE), no extras (codes 0), end mark only.
        let src = vec![0x00u8, 0x00u8, 0x00u8, 0x01u8];
        let mut sequences = Vec::new();
        let (_tables, rest) = decode_sequences(&src, 1, 0x54, None, &mut sequences).unwrap();
        assert_eq!(
            sequences,
            [Sequence {
                literals_length: 0,
                offset_value: 4,
                match_length: 3,
            }]
        );
        assert_eq!(rest, []);
    }

    #[test]
    fn decode_sequences_predefined_mode_single_sequence() {
        // mode 0 (predefined) for all three symbol types, number=1.
        let literals_decoder = FseDecoder::new_with_base(
            6,
            35,
            LITERALS_CONFIG.default_norm,
            LITERALS_CONFIG.base,
            LITERALS_CONFIG.bits,
        )
        .unwrap();
        let offsets_decoder = FseDecoder::new_with_base(
            5,
            28,
            OFFSETS_CONFIG.default_norm,
            &OFFSETS_CONFIG.base[..29],
            &OFFSETS_CONFIG.bits[..29],
        )
        .unwrap();
        let match_decoder = FseDecoder::new_with_base(
            6,
            52,
            MATCH_CONFIG.default_norm,
            MATCH_CONFIG.base,
            MATCH_CONFIG.bits,
        )
        .unwrap();
        let lit_state = literals_decoder
            .table
            .iter()
            .position(|c| c.symbol == 0)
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

        // Bitstream layout (low address -> high):
        // literals extra (0 bits), match extra (0 bits), offset extra (0 bits),
        // match state (6 bits), offset state (5 bits), literals state (6 bits),
        // end mark (1 bit).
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

        let mut sequences = Vec::new();
        let (_tables, rest) = decode_sequences(&bytes, 1, 0x00, None, &mut sequences).unwrap();
        assert_eq!(
            sequences,
            [Sequence {
                literals_length: 0,
                offset_value: 4,
                match_length: 3,
            }]
        );
        assert_eq!(rest, []);
    }
}
